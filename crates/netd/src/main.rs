use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
};

use anyhow::{Context, bail};
use caps::{CapSet, Capability};
use serde::{Deserialize, Serialize};
use signal_hook::{
    consts::signal::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum NetdRequest {
    SetupStage(StageNetworkRequest),
    TeardownStage { tap_name: String },
    CleanupAll,
    Health,
}

#[derive(Debug, Deserialize)]
struct StageNetworkRequest {
    slot: i32,
    tap_name: String,
    host_cidr: String,
    guest_ip: String,
    vpn_remote_host: Option<String>,
    vpn_remote_port: Option<String>,
    vpn_remote_proto: Option<String>,
}

#[derive(Debug, Serialize)]
struct NetdResponse {
    ok: bool,
    message: String,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "aegis_netd=info,warn".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let socket_path = PathBuf::from(
        env::var("AEGIS_NETD_SOCKET").unwrap_or_else(|_| "/tmp/aegis-netd.sock".to_string()),
    );
    prepare_child_capabilities()?;
    if env::args().any(|arg| arg == "--cleanup-all") {
        cleanup_all()?;
        return Ok(());
    }
    install_signal_cleanup(socket_path.clone())?;
    if let Err(error) = cleanup_all() {
        tracing::warn!(?error, "startup cleanup failed");
    }
    if let Some(parent) = socket_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = fs::remove_file(&socket_path);

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind {}", socket_path.display()))?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o666))?;
    tracing::info!(socket = %socket_path.display(), "aegis-netd listening");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(error) = handle_client(stream) {
                        tracing::warn!(?error, "netd request failed");
                    }
                });
            }
            Err(error) => tracing::warn!(?error, "netd accept failed"),
        }
    }

    Ok(())
}

fn install_signal_cleanup(socket_path: PathBuf) -> anyhow::Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            tracing::info!(
                signal,
                "aegis-netd shutting down; cleaning stage networking"
            );
            if let Err(error) = cleanup_all() {
                tracing::warn!(?error, "shutdown cleanup failed");
            }
            let _ = fs::remove_file(&socket_path);
            std::process::exit(0);
        }
    });
    Ok(())
}

fn prepare_child_capabilities() -> anyhow::Result<()> {
    let required = [
        Capability::CAP_NET_ADMIN,
        Capability::CAP_NET_RAW,
        Capability::CAP_SETPCAP,
    ];

    let current =
        caps::read(None, CapSet::Permitted).context("failed to read permitted capabilities")?;
    let missing: Vec<_> = required
        .iter()
        .copied()
        .filter(|cap| !current.contains(cap))
        .collect();
    if !missing.is_empty() {
        bail!(
            "aegis-netd is missing required capabilities; run scripts/install-netd-helper.sh again"
        );
    }

    let mut inheritable =
        caps::read(None, CapSet::Inheritable).context("failed to read inheritable capabilities")?;
    for cap in required {
        inheritable.insert(cap);
    }
    caps::set(None, CapSet::Inheritable, &inheritable)
        .context("failed to update inheritable capabilities")?;

    for cap in [Capability::CAP_NET_ADMIN, Capability::CAP_NET_RAW] {
        if !caps::has_cap(None, CapSet::Ambient, cap)
            .context("failed to read ambient capabilities")?
        {
            caps::raise(None, CapSet::Ambient, cap)
                .context("failed to raise ambient capability")?;
        }
    }

    Ok(())
}

fn handle_client(stream: std::os::unix::net::UnixStream) -> anyhow::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request: NetdRequest = serde_json::from_str(&line)?;
    tracing::info!(?request, "netd request received");

    let _guard = netd_request_lock().lock().unwrap_or_else(|error| {
        tracing::warn!("netd request lock was poisoned; continuing with recovered lock");
        error.into_inner()
    });
    let response = match handle_request(request) {
        Ok(message) => {
            tracing::info!(message = %message, "netd request completed");
            NetdResponse { ok: true, message }
        }
        Err(error) => NetdResponse {
            ok: false,
            message: error.to_string(),
        },
    };

    let mut writer = stream;
    serde_json::to_writer(&mut writer, &response)?;
    writer.write_all(b"\n")?;
    Ok(())
}

fn netd_request_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn handle_request(request: NetdRequest) -> anyhow::Result<String> {
    match request {
        NetdRequest::SetupStage(stage) => {
            validate_name(&stage.tap_name)?;
            setup_stage(&stage)?;
            Ok(format!("stage network ready for slot {}", stage.slot))
        }
        NetdRequest::TeardownStage { tap_name } => {
            validate_name(&tap_name)?;
            teardown_tap(&tap_name)?;
            Ok(format!("removed {tap_name}"))
        }
        NetdRequest::CleanupAll => {
            cleanup_all()?;
            Ok("removed all aegis stage TAP devices".to_string())
        }
        NetdRequest::Health => Ok("ok".to_string()),
    }
}

fn setup_stage(stage: &StageNetworkRequest) -> anyhow::Result<()> {
    tracing::info!(
        slot = stage.slot,
        tap_name = %stage.tap_name,
        host_cidr = %stage.host_cidr,
        guest_ip = %stage.guest_ip,
        vpn_remote_host = ?stage.vpn_remote_host,
        vpn_remote_port = ?stage.vpn_remote_port,
        vpn_remote_proto = ?stage.vpn_remote_proto,
        "setting up stage network"
    );
    ensure_tap(&stage.tap_name)?;
    run("ip", &["addr", "flush", "dev", &stage.tap_name])?;
    run(
        "ip",
        &["addr", "add", &stage.host_cidr, "dev", &stage.tap_name],
    )?;
    run("ip", &["link", "set", &stage.tap_name, "up"])?;
    ensure_ipv4_forwarding()?;
    install_stage_nat(stage)?;
    install_stage_firewall(stage)?;
    install_host_rpfilter_allow(stage)?;
    tracing::info!(slot = stage.slot, tap_name = %stage.tap_name, "stage network ready");
    Ok(())
}

fn ensure_tap(tap_name: &str) -> anyhow::Result<()> {
    if Command::new("ip")
        .args(["link", "show", tap_name])
        .stderr(Stdio::null())
        .status()
        .context("failed to inspect TAP")?
        .success()
    {
        return Ok(());
    }

    let owner = env::var("AEGIS_NETD_TAP_USER").unwrap_or_else(|_| {
        env::var("SUDO_USER")
            .or_else(|_| env::var("USER"))
            .unwrap_or_else(|_| "root".to_string())
    });
    tracing::info!(tap_name, owner, "creating TAP");
    run(
        "ip",
        &[
            "tuntap", "add", "dev", tap_name, "mode", "tap", "user", &owner,
        ],
    )
}

fn install_stage_firewall(stage: &StageNetworkRequest) -> anyhow::Result<()> {
    if Command::new("nft")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        tracing::warn!("nft not available; skipping stage firewall scaffolding");
        return Ok(());
    }

    let table = "aegis";
    let chain = format!("stage_{}", stage.slot);
    tracing::info!(slot = stage.slot, chain, "installing stage firewall");
    if !nft_exists(["list", "table", "inet", table])? {
        run("nft", &["add", "table", "inet", table])?;
    }
    delete_stage_chain_if_present(&stage.slot.to_string())?;
    run(
        "nft",
        &[
            "add", "chain", "inet", table, &chain, "{", "type", "filter", "hook", "forward",
            "priority", "0", ";", "policy", "accept", ";", "}",
        ],
    )?;

    run(
        "nft",
        &[
            "add",
            "rule",
            "inet",
            table,
            &chain,
            "ip",
            "saddr",
            &stage.guest_ip,
            "ct",
            "state",
            "established,related",
            "accept",
        ],
    )?;

    if let (Some(host), Some(port), Some(proto)) = (
        stage.vpn_remote_host.as_deref(),
        stage.vpn_remote_port.as_deref(),
        stage.vpn_remote_proto.as_deref(),
    ) {
        if host.parse::<std::net::IpAddr>().is_ok()
            && (proto == "udp" || proto == "tcp" || proto == "tcp-client")
            && port.chars().all(|ch| ch.is_ascii_digit())
        {
            let nft_proto = if proto == "udp" { "udp" } else { "tcp" };
            run(
                "nft",
                &[
                    "add",
                    "rule",
                    "inet",
                    table,
                    &chain,
                    "ip",
                    "saddr",
                    &stage.guest_ip,
                    "ip",
                    "daddr",
                    host,
                    nft_proto,
                    "dport",
                    port,
                    "accept",
                ],
            )?;
            run(
                "nft",
                &[
                    "add",
                    "rule",
                    "inet",
                    table,
                    &chain,
                    "ip",
                    "saddr",
                    &stage.guest_ip,
                    "counter",
                    "drop",
                ],
            )?;
            return Ok(());
        }
    }

    // The Orchestrator normally resolves hostname remotes before calling netd.
    // Keep a non-dropping fallback for manual/dev requests that do not provide
    // an IP endpoint.
    run(
        "nft",
        &[
            "add",
            "rule",
            "inet",
            table,
            &chain,
            "ip",
            "saddr",
            &stage.guest_ip,
            "counter",
        ],
    )?;
    Ok(())
}

fn ensure_ipv4_forwarding() -> anyhow::Result<()> {
    let path = "/proc/sys/net/ipv4/ip_forward";
    let current = fs::read_to_string(path).unwrap_or_default();
    if current.trim() == "1" {
        return Ok(());
    }

    fs::write(path, "1\n").context("failed to enable net.ipv4.ip_forward")?;
    tracing::info!("enabled net.ipv4.ip_forward for stage networking");
    Ok(())
}

fn install_stage_nat(stage: &StageNetworkRequest) -> anyhow::Result<()> {
    if Command::new("nft")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        tracing::warn!("nft not available; skipping stage NAT");
        return Ok(());
    }

    let table = "aegis_nat";
    let chain = format!("stage_{}", stage.slot);
    tracing::info!(slot = stage.slot, chain, "installing stage NAT");
    if !nft_exists(["list", "table", "ip", table])? {
        run("nft", &["add", "table", "ip", table])?;
    }
    delete_stage_nat_chain_if_present(&stage.slot.to_string())?;
    run(
        "nft",
        &[
            "add",
            "chain",
            "ip",
            table,
            &chain,
            "{",
            "type",
            "nat",
            "hook",
            "postrouting",
            "priority",
            "100",
            ";",
            "policy",
            "accept",
            ";",
            "}",
        ],
    )?;
    let quoted_tap_name = format!("\"{}\"", stage.tap_name);
    run(
        "nft",
        &[
            "add",
            "rule",
            "ip",
            table,
            &chain,
            "ip",
            "saddr",
            &stage.guest_ip,
            "oifname",
            "!=",
            &quoted_tap_name,
            "masquerade",
        ],
    )?;
    Ok(())
}

fn install_host_rpfilter_allow(stage: &StageNetworkRequest) -> anyhow::Result<()> {
    if !nft_exists(["list", "chain", "inet", "nixos-fw", "rpfilter-allow"])? {
        tracing::info!("NixOS rpfilter-allow chain absent; skipping host rpfilter allowance");
        return Ok(());
    }

    let comment = stage_rpfilter_comment(stage.slot);
    delete_nft_rules_with_comment("inet", "nixos-fw", "rpfilter-allow", &comment)?;
    let quoted_tap_name = format!("\"{}\"", stage.tap_name);
    let quoted_comment = format!("\"{comment}\"");
    run(
        "nft",
        &[
            "add",
            "rule",
            "inet",
            "nixos-fw",
            "rpfilter-allow",
            "iifname",
            &quoted_tap_name,
            "accept",
            "comment",
            &quoted_comment,
        ],
    )?;
    tracing::info!(
        slot = stage.slot,
        tap_name = %stage.tap_name,
        "installed NixOS rpfilter allowance for stage TAP"
    );
    Ok(())
}

fn teardown_tap(tap_name: &str) -> anyhow::Result<()> {
    if let Some(slot) = tap_name.strip_prefix("ag") {
        if slot.chars().all(|ch| ch.is_ascii_digit()) {
            delete_stage_chain_if_present(slot)?;
            delete_stage_nat_chain_if_present(slot)?;
            delete_stage_rpfilter_allow_if_present(slot)?;
        }
    }
    if Command::new("ip")
        .args(["link", "show", tap_name])
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        delete_tap(tap_name)?;
    } else {
        tracing::info!(tap_name, "TAP already absent");
    }
    Ok(())
}

fn delete_tap(tap_name: &str) -> anyhow::Result<()> {
    let output = Command::new("ip")
        .args(["link", "delete", tap_name])
        .output()
        .context("failed to delete TAP")?;
    if output.status.success() {
        tracing::info!(tap_name, "deleted TAP");
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Cannot find device") || stderr.contains("does not exist") {
        tracing::info!(tap_name, "TAP disappeared before delete completed");
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    tracing::warn!(
        tap_name,
        status = %output.status,
        stdout = %stdout.trim(),
        stderr = %stderr.trim(),
        "failed to delete TAP"
    );
    bail!(
        "ip link delete {tap_name} failed with {}; stderr={}",
        output.status,
        stderr.trim()
    );
}

fn cleanup_all() -> anyhow::Result<()> {
    tracing::info!("cleaning all Aegis TAP devices");
    let output = Command::new("ip")
        .args(["-o", "link", "show"])
        .output()
        .context("failed to list links")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(name) = line
            .split(": ")
            .nth(1)
            .and_then(|part| part.split('@').next())
        {
            if name.starts_with("ag") && name[2..].chars().all(|ch| ch.is_ascii_digit()) {
                if let Err(error) = teardown_tap(name) {
                    tracing::warn!(?error, tap_name = name, "failed to clean TAP");
                }
            }
        }
    }
    let _ = Command::new("nft")
        .args(["delete", "table", "inet", "aegis"])
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("nft")
        .args(["delete", "table", "ip", "aegis_nat"])
        .stderr(Stdio::null())
        .status();
    delete_all_stage_rpfilter_allow_rules()?;
    Ok(())
}

fn delete_stage_chain_if_present(slot: &str) -> anyhow::Result<()> {
    let chain = format!("stage_{slot}");
    if nft_exists(["list", "chain", "inet", "aegis", &chain])? {
        run("nft", &["flush", "chain", "inet", "aegis", &chain])?;
        run("nft", &["delete", "chain", "inet", "aegis", &chain])?;
        tracing::info!(chain, "deleted nft chain");
    } else {
        tracing::info!(chain, "nft chain already absent");
    }
    Ok(())
}

fn delete_stage_nat_chain_if_present(slot: &str) -> anyhow::Result<()> {
    let chain = format!("stage_{slot}");
    if nft_exists(["list", "chain", "ip", "aegis_nat", &chain])? {
        run("nft", &["flush", "chain", "ip", "aegis_nat", &chain])?;
        run("nft", &["delete", "chain", "ip", "aegis_nat", &chain])?;
        tracing::info!(chain, "deleted nft NAT chain");
    } else {
        tracing::info!(chain, "nft NAT chain already absent");
    }
    Ok(())
}

fn delete_stage_rpfilter_allow_if_present(slot: &str) -> anyhow::Result<()> {
    if !nft_exists(["list", "chain", "inet", "nixos-fw", "rpfilter-allow"])? {
        return Ok(());
    }
    delete_nft_rules_with_comment(
        "inet",
        "nixos-fw",
        "rpfilter-allow",
        &format!("aegis-stage-{slot}-rpfilter"),
    )
}

fn delete_all_stage_rpfilter_allow_rules() -> anyhow::Result<()> {
    if !nft_exists(["list", "chain", "inet", "nixos-fw", "rpfilter-allow"])? {
        return Ok(());
    }
    delete_nft_rules_matching("inet", "nixos-fw", "rpfilter-allow", "aegis-stage-")
}

fn stage_rpfilter_comment(slot: i32) -> String {
    format!("aegis-stage-{slot}-rpfilter")
}

fn delete_nft_rules_with_comment(
    family: &str,
    table: &str,
    chain: &str,
    comment: &str,
) -> anyhow::Result<()> {
    delete_nft_rules_matching(family, table, chain, comment)
}

fn delete_nft_rules_matching(
    family: &str,
    table: &str,
    chain: &str,
    marker: &str,
) -> anyhow::Result<()> {
    let output = Command::new("nft")
        .args(["-a", "list", "chain", family, table, chain])
        .output()
        .context("failed to list nft chain with handles")?;
    if !output.status.success() {
        tracing::info!(
            family,
            table,
            chain,
            status = %output.status,
            "nft chain unavailable while deleting marked rules"
        );
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for handle in stdout
        .lines()
        .filter(|line| line.contains(marker))
        .filter_map(nft_rule_handle)
    {
        run(
            "nft",
            &["delete", "rule", family, table, chain, "handle", &handle],
        )?;
        tracing::info!(
            family,
            table,
            chain,
            handle,
            marker,
            "deleted marked nft rule"
        );
    }
    Ok(())
}

fn nft_rule_handle(line: &str) -> Option<String> {
    line.split("# handle ")
        .nth(1)
        .and_then(|handle| handle.split_whitespace().next())
        .map(str::to_string)
}

fn nft_exists<const N: usize>(args: [&str; N]) -> anyhow::Result<bool> {
    let output = Command::new("nft")
        .args(args)
        .output()
        .context("failed to inspect nft state")?;
    Ok(output.status.success())
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    if name.len() > 15
        || name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        bail!("invalid interface name: {name}");
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new(program).args(args).output()?;
    if output.status.success() {
        tracing::info!(program, args = ?args, "command succeeded");
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            program,
            args = ?args,
            status = %output.status,
            stdout = %stdout.trim(),
            stderr = %stderr.trim(),
            "command failed"
        );
        bail!(
            "{program} {} failed with {}; stderr={}",
            args.join(" "),
            output.status,
            stderr.trim()
        );
    }
    Ok(())
}
