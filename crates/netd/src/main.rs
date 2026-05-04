use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::PathBuf,
    process::Command,
    thread,
};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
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

fn handle_client(stream: std::os::unix::net::UnixStream) -> anyhow::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request: NetdRequest = serde_json::from_str(&line)?;

    let response = match handle_request(request) {
        Ok(message) => NetdResponse { ok: true, message },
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
    ensure_tap(&stage.tap_name)?;
    run("ip", &["addr", "flush", "dev", &stage.tap_name])?;
    run(
        "ip",
        &["addr", "add", &stage.host_cidr, "dev", &stage.tap_name],
    )?;
    run("ip", &["link", "set", &stage.tap_name, "up"])?;
    install_stage_firewall(stage)?;
    Ok(())
}

fn ensure_tap(tap_name: &str) -> anyhow::Result<()> {
    if Command::new("ip")
        .args(["link", "show", tap_name])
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
    run(
        "ip",
        &[
            "tuntap", "add", "dev", tap_name, "mode", "tap", "user", &owner,
        ],
    )
}

fn install_stage_firewall(stage: &StageNetworkRequest) -> anyhow::Result<()> {
    if Command::new("nft").arg("--version").status().is_err() {
        tracing::warn!("nft not available; skipping stage firewall scaffolding");
        return Ok(());
    }

    let table = "aegis";
    let chain = format!("stage_{}", stage.slot);
    let _ = Command::new("nft")
        .args(["add", "table", "inet", table])
        .status();
    let _ = Command::new("nft")
        .args(["delete", "chain", "inet", table, &chain])
        .status();
    let _ = Command::new("nft")
        .args([
            "add", "chain", "inet", table, &chain, "{", "type", "filter", "hook", "forward",
            "priority", "0", ";", "policy", "accept", ";", "}",
        ])
        .status();

    let _ = Command::new("nft")
        .args([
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
        ])
        .status();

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
            let _ = Command::new("nft")
                .args([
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
                ])
                .status();
            let _ = Command::new("nft")
                .args([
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
                ])
                .status();
            return Ok(());
        }
    }

    // Hostname OpenVPN remotes need a resolver-backed allowlist update before we
    // can safely drop other guest forwarding traffic without blocking VPN connect.
    let _ = Command::new("nft")
        .args([
            "add",
            "rule",
            "inet",
            table,
            &chain,
            "ip",
            "saddr",
            &stage.guest_ip,
            "counter",
        ])
        .status();
    Ok(())
}

fn teardown_tap(tap_name: &str) -> anyhow::Result<()> {
    if let Some(slot) = tap_name.strip_prefix("ag") {
        if slot.chars().all(|ch| ch.is_ascii_digit()) {
            let chain = format!("stage_{slot}");
            let _ = Command::new("nft")
                .args(["delete", "chain", "inet", "aegis", &chain])
                .status();
        }
    }
    if Command::new("ip")
        .args(["link", "show", tap_name])
        .status()?
        .success()
    {
        run("ip", &["link", "delete", tap_name])?;
    }
    Ok(())
}

fn cleanup_all() -> anyhow::Result<()> {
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
                let _ = teardown_tap(name);
            }
        }
    }
    Ok(())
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
    let status = Command::new(program).args(args).status()?;
    if !status.success() {
        bail!("{program} {} failed with {status}", args.join(" "));
    }
    Ok(())
}
