use std::{
    collections::HashMap, env, fs, net::SocketAddr, path::PathBuf, process::Stdio, sync::Arc,
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::{Mutex, RwLock},
};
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
    interactive: Arc<RwLock<HashMap<Uuid, Arc<Mutex<InteractiveRuntime>>>>>,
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
struct InteractiveCreateRequest {
    command: String,
    purpose: Option<String>,
    timeout_seconds: Option<u64>,
    idle_timeout_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct InteractiveInputRequest {
    data: String,
}

#[derive(Debug, Deserialize)]
struct InteractiveOutputQuery {
    cursor: Option<u64>,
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

#[derive(Debug, Clone, Serialize)]
struct InteractiveSessionResponse {
    id: Uuid,
    command: String,
    purpose: String,
    status: String,
    started_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
struct InteractiveFrame {
    cursor: u64,
    stream: String,
    data: String,
    time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct InteractiveOutputResponse {
    cursor: u64,
    status: String,
    frames: Vec<InteractiveFrame>,
}

struct InteractiveRuntime {
    id: Uuid,
    command: String,
    purpose: String,
    status: String,
    started_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    timeout_seconds: u64,
    idle_timeout_seconds: u64,
    next_cursor: u64,
    frames: Vec<InteractiveFrame>,
    stdin: Option<ChildStdin>,
    child: Child,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

const MAX_INTERACTIVE_TIMEOUT_SECONDS: u64 = 3600;
const MAX_INTERACTIVE_IDLE_SECONDS: u64 = 900;
const MAX_INTERACTIVE_FRAMES: usize = 2000;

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
        interactive: Arc::new(RwLock::new(HashMap::new())),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/tunnel/openvpn/connect", post(connect_openvpn))
        .route("/tunnel/disconnect", post(disconnect_tunnel))
        .route("/mcp/tools", get(list_tools))
        .route("/mcp/shell", post(shell))
        .route(
            "/mcp/interactive/sessions",
            get(list_interactive_sessions).post(create_interactive_session),
        )
        .route(
            "/mcp/interactive/sessions/{session_id}",
            get(get_interactive_session).delete(stop_interactive_session),
        )
        .route(
            "/mcp/interactive/sessions/{session_id}/input",
            post(interactive_input),
        )
        .route(
            "/mcp/interactive/sessions/{session_id}/output",
            get(interactive_output),
        )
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
            name: "interactive",
            description: "Run a bounded PTY-backed interactive command inside the stage VM",
            requires_policy_check: true,
        },
        ToolDescriptor {
            name: "health",
            description: "Report stage and tunnel health",
            requires_policy_check: false,
        },
    ])
}

async fn list_interactive_sessions(
    State(state): State<ShimState>,
) -> Result<Json<Vec<InteractiveSessionResponse>>, (StatusCode, Json<ErrorResponse>)> {
    let sessions = state.interactive.read().await;
    let runtimes = sessions.values().cloned().collect::<Vec<_>>();
    drop(sessions);

    let mut responses = Vec::with_capacity(runtimes.len());
    for runtime in runtimes {
        let mut runtime = runtime.lock().await;
        refresh_interactive_status(&mut runtime);
        responses.push(interactive_response(&runtime));
    }

    Ok(Json(responses))
}

async fn get_interactive_session(
    State(state): State<ShimState>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<InteractiveSessionResponse>, (StatusCode, Json<ErrorResponse>)> {
    let runtime = interactive_runtime(&state, session_id).await?;
    let mut runtime = runtime.lock().await;
    refresh_interactive_status(&mut runtime);

    Ok(Json(interactive_response(&runtime)))
}

async fn create_interactive_session(
    State(state): State<ShimState>,
    Json(payload): Json<InteractiveCreateRequest>,
) -> Result<Json<InteractiveSessionResponse>, (StatusCode, Json<ErrorResponse>)> {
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

    let command = payload.command.trim().to_string();
    if command.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "interactive command cannot be empty".to_string(),
            }),
        ));
    }
    if is_blocked_command(&command) || is_blocked_interactive_command(&command) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "interactive command blocked by shim policy".to_string(),
            }),
        ));
    }

    let timeout_seconds = payload
        .timeout_seconds
        .unwrap_or(900)
        .clamp(5, MAX_INTERACTIVE_TIMEOUT_SECONDS);
    let idle_timeout_seconds = payload
        .idle_timeout_seconds
        .unwrap_or(180)
        .clamp(5, MAX_INTERACTIVE_IDLE_SECONDS);
    let purpose = payload
        .purpose
        .as_deref()
        .unwrap_or("Interactive operator command")
        .trim()
        .to_string();
    let id = Uuid::new_v4();
    let now = Utc::now();
    let mut child = spawn_interactive_command(&command).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: format!("failed to start interactive command: {error}"),
            }),
        )
    })?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let runtime = Arc::new(Mutex::new(InteractiveRuntime {
        id,
        command: command.clone(),
        purpose,
        status: "running".to_string(),
        started_at: now,
        updated_at: now,
        last_activity_at: now,
        timeout_seconds,
        idle_timeout_seconds,
        next_cursor: 1,
        frames: Vec::new(),
        stdin,
        child,
    }));

    {
        let mut sessions = state.interactive.write().await;
        sessions.insert(id, runtime.clone());
    }

    if let Some(stdout) = stdout {
        tokio::spawn(read_interactive_stream(runtime.clone(), "pty", stdout));
    }
    if let Some(stderr) = stderr {
        tokio::spawn(read_interactive_stream(runtime.clone(), "stderr", stderr));
    }
    tokio::spawn(watch_interactive_timeout(runtime.clone()));

    tracing::info!(
        %id,
        command,
        timeout_seconds,
        idle_timeout_seconds,
        "interactive command started"
    );
    let runtime = runtime.lock().await;
    Ok(Json(interactive_response(&runtime)))
}

async fn interactive_input(
    State(state): State<ShimState>,
    Path(session_id): Path<Uuid>,
    Json(payload): Json<InteractiveInputRequest>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    if payload.data.is_empty() {
        return Ok(StatusCode::NO_CONTENT);
    }

    let runtime = interactive_runtime(&state, session_id).await?;
    let mut runtime = runtime.lock().await;
    refresh_interactive_status(&mut runtime);
    if runtime.status != "running" {
        return Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: format!("interactive session is {}", runtime.status),
            }),
        ));
    }

    if let Some(stdin) = &mut runtime.stdin {
        stdin
            .write_all(payload.data.as_bytes())
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!("failed to write interactive input: {error}"),
                    }),
                )
            })?;
        runtime.last_activity_at = Utc::now();
        runtime.updated_at = runtime.last_activity_at;
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: "interactive stdin is closed".to_string(),
            }),
        ))
    }
}

async fn interactive_output(
    State(state): State<ShimState>,
    Path(session_id): Path<Uuid>,
    Query(query): Query<InteractiveOutputQuery>,
) -> Result<Json<InteractiveOutputResponse>, (StatusCode, Json<ErrorResponse>)> {
    let runtime = interactive_runtime(&state, session_id).await?;
    let mut runtime = runtime.lock().await;
    refresh_interactive_status(&mut runtime);
    let cursor = query.cursor.unwrap_or(0);
    let frames = runtime
        .frames
        .iter()
        .filter(|frame| frame.cursor > cursor)
        .cloned()
        .collect::<Vec<_>>();
    let latest_cursor = runtime
        .frames
        .last()
        .map(|frame| frame.cursor)
        .unwrap_or(cursor);

    Ok(Json(InteractiveOutputResponse {
        cursor: latest_cursor,
        status: runtime.status.clone(),
        frames,
    }))
}

async fn stop_interactive_session(
    State(state): State<ShimState>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<InteractiveSessionResponse>, (StatusCode, Json<ErrorResponse>)> {
    let runtime = interactive_runtime(&state, session_id).await?;
    let mut runtime = runtime.lock().await;
    stop_interactive_runtime(&mut runtime, "stopped").await;

    Ok(Json(interactive_response(&runtime)))
}

async fn interactive_runtime(
    state: &ShimState,
    session_id: Uuid,
) -> Result<Arc<Mutex<InteractiveRuntime>>, (StatusCode, Json<ErrorResponse>)> {
    state
        .interactive
        .read()
        .await
        .get(&session_id)
        .cloned()
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse {
                    error: "interactive session not found".to_string(),
                }),
            )
        })
}

fn interactive_response(runtime: &InteractiveRuntime) -> InteractiveSessionResponse {
    InteractiveSessionResponse {
        id: runtime.id,
        command: runtime.command.clone(),
        purpose: runtime.purpose.clone(),
        status: runtime.status.clone(),
        started_at: runtime.started_at,
        updated_at: runtime.updated_at,
    }
}

fn spawn_interactive_command(command: &str) -> std::io::Result<Child> {
    let mut script = Command::new("script");
    script
        .args(["-qfec", command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match script.spawn() {
        Ok(child) => Ok(child),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("script command was not found; falling back to non-PTY shell pipes");
            let mut shell = Command::new("sh");
            shell
                .args(["-lc", command])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            shell.spawn()
        }
        Err(error) => Err(error),
    }
}

async fn read_interactive_stream<R>(
    runtime: Arc<Mutex<InteractiveRuntime>>,
    stream: &'static str,
    mut reader: R,
) where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0u8; 4096];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                let mut runtime = runtime.lock().await;
                push_interactive_frame(
                    &mut runtime,
                    "stderr",
                    &format!("failed to read interactive {stream}: {error}\n"),
                );
                break;
            }
        };
        let data = String::from_utf8_lossy(&buffer[..read]).to_string();
        let mut runtime = runtime.lock().await;
        push_interactive_frame(&mut runtime, stream, &data);
    }
}

async fn watch_interactive_timeout(runtime: Arc<Mutex<InteractiveRuntime>>) {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut runtime = runtime.lock().await;
        refresh_interactive_status(&mut runtime);
        if runtime.status != "running" {
            return;
        }

        let now = Utc::now();
        let runtime_age = (now - runtime.started_at).num_seconds().max(0) as u64;
        let idle_age = (now - runtime.last_activity_at).num_seconds().max(0) as u64;
        if runtime_age >= runtime.timeout_seconds {
            let timeout_seconds = runtime.timeout_seconds;
            push_interactive_frame(
                &mut runtime,
                "stderr",
                &format!("\ninteractive command timed out after {timeout_seconds}s\n"),
            );
            stop_interactive_runtime(&mut runtime, "timed_out").await;
            return;
        }
        if idle_age >= runtime.idle_timeout_seconds {
            let idle_timeout_seconds = runtime.idle_timeout_seconds;
            push_interactive_frame(
                &mut runtime,
                "stderr",
                &format!("\ninteractive command idle timeout after {idle_timeout_seconds}s\n"),
            );
            stop_interactive_runtime(&mut runtime, "idle_timeout").await;
            return;
        }
    }
}

fn refresh_interactive_status(runtime: &mut InteractiveRuntime) {
    if runtime.status != "running" {
        return;
    }
    match runtime.child.try_wait() {
        Ok(Some(status)) => {
            runtime.status = if status.success() {
                "exited".to_string()
            } else {
                "failed".to_string()
            };
            runtime.updated_at = Utc::now();
            push_interactive_frame(
                runtime,
                "stderr",
                &format!("\ninteractive process exited with {status}\n"),
            );
        }
        Ok(None) => {}
        Err(error) => {
            runtime.status = "failed".to_string();
            runtime.updated_at = Utc::now();
            push_interactive_frame(
                runtime,
                "stderr",
                &format!("\nfailed to inspect interactive process: {error}\n"),
            );
        }
    }
}

async fn stop_interactive_runtime(runtime: &mut InteractiveRuntime, status: &str) {
    if runtime.status == "running" {
        if let Err(error) = runtime.child.start_kill() {
            push_interactive_frame(
                runtime,
                "stderr",
                &format!("\nfailed to stop interactive process: {error}\n"),
            );
        }
    }
    runtime.status = status.to_string();
    runtime.updated_at = Utc::now();
    runtime.stdin = None;
}

fn push_interactive_frame(runtime: &mut InteractiveRuntime, stream: &str, data: &str) {
    if data.is_empty() {
        return;
    }
    let now = Utc::now();
    let frame = InteractiveFrame {
        cursor: runtime.next_cursor,
        stream: stream.to_string(),
        data: data.to_string(),
        time: now,
    };
    runtime.next_cursor += 1;
    runtime.frames.push(frame);
    runtime.updated_at = now;
    runtime.last_activity_at = now;
    if runtime.frames.len() > MAX_INTERACTIVE_FRAMES {
        let extra = runtime.frames.len() - MAX_INTERACTIVE_FRAMES;
        runtime.frames.drain(0..extra);
    }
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

fn is_blocked_interactive_command(command: &str) -> bool {
    let normalized = command.to_ascii_lowercase();
    [
        "nc -l",
        "netcat -l",
        "ncat -l",
        "socat",
        "multi/handler",
        "reverse_tcp",
        "bind_tcp",
        "python -m http.server",
        "php -s ",
        "php -S ",
    ]
    .iter()
    .any(|needle| normalized.contains(&needle.to_ascii_lowercase()))
}
