use std::{env, fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::RwLock;
use tower_http::trace::TraceLayer;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};
use uuid::Uuid;

#[derive(Clone)]
struct ShimState {
    stage_id: Uuid,
    shell_enabled: bool,
    openvpn_enabled: bool,
    openvpn_connect_timeout: Duration,
    tunnel_dir: PathBuf,
    openvpn_pid_path: PathBuf,
    openvpn_log_path: PathBuf,
    started_at: DateTime<Utc>,
    tunnel: Arc<RwLock<TunnelState>>,
}

#[derive(Clone)]
struct TunnelState {
    status: TunnelStatus,
    display_name: Option<String>,
    connected_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
enum TunnelStatus {
    Disconnected,
    ProfileReady,
    Connected,
    Failed,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    service: &'static str,
    stage_id: Uuid,
    status: &'static str,
    vpn_status: TunnelStatus,
    vpn_profile: Option<String>,
    vpn_last_error: Option<String>,
    started_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct ToolDescriptor {
    name: &'static str,
    description: &'static str,
    requires_policy_check: bool,
}

#[derive(Debug, Deserialize)]
struct ShellRequest {
    command: String,
    timeout_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ConnectTunnelRequest {
    display_name: String,
    openvpn_profile: String,
}

#[derive(Debug, Serialize)]
struct TunnelResponse {
    status: TunnelStatus,
    display_name: Option<String>,
    connected_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ShellResponse {
    accepted: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aegis_shim=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let state = ShimState {
        stage_id: env::var("AEGIS_STAGE_ID")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(Uuid::new_v4),
        shell_enabled: env::var("AEGIS_ENABLE_SHELL").is_ok_and(|value| value == "1"),
        openvpn_enabled: env::var("AEGIS_ENABLE_OPENVPN").is_ok_and(|value| value == "1"),
        openvpn_connect_timeout: Duration::from_secs(
            env::var("AEGIS_OPENVPN_CONNECT_TIMEOUT_SECONDS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(45),
        ),
        tunnel_dir: env::var("AEGIS_TUNNEL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".appdata/shim/tunnels")),
        openvpn_pid_path: env::var("AEGIS_OPENVPN_PID")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".appdata/shim/openvpn.pid")),
        openvpn_log_path: env::var("AEGIS_OPENVPN_LOG")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".appdata/logs/openvpn-aegis.log")),
        started_at: Utc::now(),
        tunnel: Arc::new(RwLock::new(TunnelState {
            status: TunnelStatus::Disconnected,
            display_name: None,
            connected_at: None,
            last_error: None,
        })),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/tunnel/openvpn/connect", post(connect_openvpn))
        .route("/tunnel/disconnect", post(disconnect_tunnel))
        .route("/mcp/tools", get(list_tools))
        .route("/mcp/shell", post(shell))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let host = env::var("AEGIS_SHIM_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port = env::var("AEGIS_SHIM_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(19090);
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    tracing::info!(%addr, "starting Aegis shim");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

async fn health(State(state): State<ShimState>) -> Json<HealthResponse> {
    let tunnel = state.tunnel.read().await;
    Json(HealthResponse {
        service: "aegis-shim",
        stage_id: state.stage_id,
        status: "ok",
        vpn_status: tunnel.status.clone(),
        vpn_profile: tunnel.display_name.clone(),
        vpn_last_error: tunnel.last_error.clone(),
        started_at: state.started_at,
    })
}

async fn connect_openvpn(
    State(state): State<ShimState>,
    Json(payload): Json<ConnectTunnelRequest>,
) -> impl IntoResponse {
    if !payload.openvpn_profile.contains("client") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "profile does not look like an OpenVPN client config".to_string(),
            }),
        ));
    }

    let profile_path = state.tunnel_dir.join("aegis.conf");
    if let Err(error) =
        install_tunnel_profile(&state.tunnel_dir, &profile_path, &payload.openvpn_profile)
    {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: format!("failed to install OpenVPN profile: {error}"),
            }),
        ));
    }

    let mut tunnel = state.tunnel.write().await;
    tunnel.status = TunnelStatus::ProfileReady;
    tunnel.display_name = Some(payload.display_name);
    tunnel.connected_at = None;
    tunnel.last_error = None;

    if state.openvpn_enabled {
        match start_openvpn(
            &profile_path,
            &state.openvpn_pid_path,
            &state.openvpn_log_path,
            state.openvpn_connect_timeout,
        )
        .await
        {
            Ok(()) => {
                tunnel.status = TunnelStatus::Connected;
                tunnel.connected_at = Some(Utc::now());
            }
            Err(error) => {
                tracing::warn!(?error, "OpenVPN connect failed");
                tunnel.status = TunnelStatus::Failed;
                tunnel.last_error = Some(error.to_string());
            }
        }
    }

    Ok(Json(TunnelResponse {
        status: tunnel.status.clone(),
        display_name: tunnel.display_name.clone(),
        connected_at: tunnel.connected_at,
        last_error: tunnel.last_error.clone(),
    }))
}

async fn disconnect_tunnel(State(state): State<ShimState>) -> Json<TunnelResponse> {
    if state.openvpn_enabled {
        let _ = stop_openvpn(&state.openvpn_pid_path).await;
    }

    let mut tunnel = state.tunnel.write().await;
    tunnel.status = TunnelStatus::Disconnected;
    tunnel.connected_at = None;
    tunnel.last_error = None;

    Json(TunnelResponse {
        status: tunnel.status.clone(),
        display_name: tunnel.display_name.clone(),
        connected_at: tunnel.connected_at,
        last_error: tunnel.last_error.clone(),
    })
}

fn install_tunnel_profile(
    tunnel_dir: &PathBuf,
    profile_path: &PathBuf,
    openvpn_profile: &str,
) -> std::io::Result<()> {
    fs::create_dir_all(tunnel_dir)?;
    fs::write(profile_path, openvpn_profile)?;

    #[cfg(unix)]
    fs::set_permissions(profile_path, fs::Permissions::from_mode(0o600))?;

    Ok(())
}

async fn start_openvpn(
    profile_path: &PathBuf,
    pid_path: &PathBuf,
    log_path: &PathBuf,
    connect_timeout: Duration,
) -> anyhow::Result<()> {
    if let Some(parent) = pid_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    tracing::info!(
        profile_path = %profile_path.display(),
        pid_path = %pid_path.display(),
        log_path = %log_path.display(),
        connect_timeout_seconds = connect_timeout.as_secs(),
        "starting OpenVPN"
    );
    preflight_tun_device().await?;
    let status = Command::new("openvpn")
        .arg("--config")
        .arg(profile_path)
        .arg("--verb")
        .arg("4")
        .arg("--daemon")
        .arg("--writepid")
        .arg(pid_path)
        .arg("--log")
        .arg(log_path)
        .status()
        .await?;

    if !status.success() {
        anyhow::bail!("openvpn exited with {status}");
    }

    if let Err(error) = wait_for_openvpn_ready(log_path, pid_path, connect_timeout).await {
        let _ = stop_openvpn(pid_path).await;
        let _ = Command::new("sync").status().await;
        anyhow::bail!("{error}");
    }

    Ok(())
}

async fn preflight_tun_device() -> anyhow::Result<()> {
    let tun_path = PathBuf::from("/dev/net/tun");
    if !tun_path.exists() {
        anyhow::bail!("/dev/net/tun is missing; guest kernel/rootfs cannot start OpenVPN");
    }

    let preflight_ifname = "agtun0";
    let _ = Command::new("ip")
        .args(["link", "delete", preflight_ifname])
        .status()
        .await;
    let output = Command::new("ip")
        .args(["tuntap", "add", "dev", preflight_ifname, "mode", "tun"])
        .output()
        .await?;
    let _ = Command::new("ip")
        .args(["link", "delete", preflight_ifname])
        .status()
        .await;

    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "guest TUN preflight failed with {}; stdout={}; stderr={}",
            output.status,
            stdout.trim(),
            stderr.trim()
        );
    }

    tracing::info!("guest TUN preflight succeeded");
    Ok(())
}

async fn wait_for_openvpn_ready(
    log_path: &PathBuf,
    pid_path: &PathBuf,
    timeout: Duration,
) -> anyhow::Result<()> {
    let started = tokio::time::Instant::now();
    let mut last_log = String::new();

    loop {
        if let Ok(log) = fs::read_to_string(log_path) {
            last_log = log;
            if last_log.contains("Initialization Sequence Completed") {
                tracing::info!(log_path = %log_path.display(), "OpenVPN reported ready");
                return Ok(());
            }
            if let Some(reason) = openvpn_failure_reason(&last_log) {
                anyhow::bail!(
                    "OpenVPN failed: {reason}. Recent log: {}",
                    recent_log_lines(&last_log, 20)
                );
            }
        }

        if !openvpn_pid_is_running(pid_path).await {
            anyhow::bail!(
                "OpenVPN process exited before reporting ready. Recent log: {}",
                recent_log_lines(&last_log, 12)
            );
        }

        if started.elapsed() >= timeout {
            anyhow::bail!(
                "OpenVPN did not report readiness within {}s. Recent log: {}",
                timeout.as_secs(),
                recent_log_lines(&last_log, 12)
            );
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn openvpn_failure_reason(log: &str) -> Option<String> {
    let markers = [
        "AUTH_FAILED",
        "Cannot open TUN/TAP dev",
        "Exiting due to fatal error",
        "Options error",
        "TLS Error",
        "RESOLVE: Cannot resolve host address",
        "Network is unreachable",
    ];
    log.lines()
        .rev()
        .find(|line| markers.iter().any(|marker| line.contains(marker)))
        .map(|line| line.trim().to_string())
}

async fn openvpn_pid_is_running(pid_path: &PathBuf) -> bool {
    let Ok(pid) = fs::read_to_string(pid_path) else {
        return true;
    };
    let pid = pid.trim();
    if pid.is_empty() {
        return true;
    }

    Command::new("kill")
        .arg("-0")
        .arg(pid)
        .status()
        .await
        .is_ok_and(|status| status.success())
}

fn recent_log_lines(log: &str, max_lines: usize) -> String {
    let mut lines = log
        .lines()
        .rev()
        .take(max_lines)
        .map(str::trim)
        .collect::<Vec<_>>();
    lines.reverse();
    let summary = lines.join(" | ");
    if summary.is_empty() {
        "log is empty".to_string()
    } else {
        summary
    }
}

async fn stop_openvpn(pid_path: &PathBuf) -> anyhow::Result<()> {
    let pid = fs::read_to_string(pid_path)?.trim().to_string();
    if pid.is_empty() {
        anyhow::bail!("empty OpenVPN pid file");
    }

    let status = Command::new("kill").arg(pid).status().await?;
    if !status.success() {
        anyhow::bail!("kill exited with {status}");
    }

    let _ = fs::remove_file(pid_path);
    Ok(())
}

async fn list_tools() -> Json<Vec<ToolDescriptor>> {
    Json(vec![
        ToolDescriptor {
            name: "shell",
            description: "Execute a policy-checked command inside the stage VM",
            requires_policy_check: true,
        },
        ToolDescriptor {
            name: "health",
            description: "Report stage and tunnel health",
            requires_policy_check: false,
        },
    ])
}

async fn shell(
    State(state): State<ShimState>,
    Json(payload): Json<ShellRequest>,
) -> impl IntoResponse {
    if !state.shell_enabled {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error:
                    "shell execution is disabled; set AEGIS_ENABLE_SHELL=1 for local development"
                        .to_string(),
            }),
        ));
    }

    if is_blocked_command(&payload.command) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "command blocked by shim policy".to_string(),
            }),
        ));
    }

    let timeout = Duration::from_secs(payload.timeout_seconds.unwrap_or(30).min(120));
    let mut command = if cfg!(target_os = "windows") {
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-Command", &payload.command]);
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-lc", &payload.command]);
        command
    };
    command.kill_on_drop(true);

    tracing::info!(
        command = %payload.command,
        timeout_seconds = timeout.as_secs(),
        "executing shell command"
    );
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| {
            tracing::warn!(
                command = %payload.command,
                timeout_seconds = timeout.as_secs(),
                "shell command timed out"
            );
            (
                StatusCode::REQUEST_TIMEOUT,
                Json(ErrorResponse {
                    error: format!("command timed out after {}s", timeout.as_secs()),
                }),
            )
        })?
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("failed to execute command: {error}"),
                }),
            )
        })?;
    tracing::info!(
        command = %payload.command,
        exit_code = ?output.status.code(),
        stdout_bytes = output.stdout.len(),
        stderr_bytes = output.stderr.len(),
        "shell command completed"
    );

    Ok(Json(ShellResponse {
        accepted: true,
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }))
}

fn is_blocked_command(command: &str) -> bool {
    let normalized = command.to_ascii_lowercase();
    [
        "rm -rf",
        "format ",
        "shutdown",
        "reboot",
        "mkfs",
        "dd if=",
        "reg delete",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}
