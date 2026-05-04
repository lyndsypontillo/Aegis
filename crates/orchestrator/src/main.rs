use std::{
    collections::{HashMap, HashSet},
    env,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    num::NonZeroU64,
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use aegis_orchestrator::auth::{new_token, token_hash, verify_password};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use firecracker::sdk::{
    VmBuilder,
    types::{
        BootSource, Drive, DriveCacheType, DriveIoEngine, MachineConfiguration, NetworkInterface,
    },
};
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::{Child, Command},
    sync::mpsc,
    time::{MissedTickBehavior, sleep},
};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};
use uuid::Uuid;

#[derive(Clone)]
struct AppState {
    db: PgPool,
    config: AppConfig,
    http: Client,
}

#[derive(Clone)]
struct AppConfig {
    model_path: PathBuf,
    llm_provider: LlmProvider,
    llm_base_url: String,
    llm_model: String,
    llm_api_key: Option<String>,
    llm_command: Option<String>,
    llm_temperature: f32,
    llm_max_tokens: u32,
    shim_url: String,
    stage_provider: StageProvider,
    firecracker_bin: PathBuf,
    stage_kernel: PathBuf,
    stage_rootfs: PathBuf,
    stage_work_dir: PathBuf,
    netd_socket: PathBuf,
    max_stage_slots: i32,
    session_timeout_minutes: i64,
    delete_session_disk_on_pause: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StageProvider {
    Mock,
    Firecracker,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LlmProvider {
    Mock,
    Command,
    OpenAiCompatible,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct User {
    id: Uuid,
    email: String,
    role: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct AuthUser {
    id: Uuid,
    email: String,
    role: String,
    created_at: DateTime<Utc>,
    password_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct SessionRow {
    id: Uuid,
    owner_id: Uuid,
    name: String,
    target_ip: Option<String>,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
struct Session {
    id: Uuid,
    owner_id: Uuid,
    name: String,
    target_ip: Option<String>,
    status: String,
    tunnel: Option<ConnectionTunnel>,
    stage: Option<Stage>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct Stage {
    id: Uuid,
    status: String,
    shim_url: Option<String>,
    last_health_at: Option<DateTime<Utc>>,
    stage_pid: Option<i64>,
    stage_slot: Option<i32>,
    tap_name: Option<String>,
    host_ip: Option<String>,
    guest_ip: Option<String>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct ConnectionTunnel {
    id: Uuid,
    kind: String,
    display_name: String,
    status: String,
    uploaded_at: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct TunnelMaterial {
    display_name: String,
    openvpn_profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct SessionEvent {
    id: Uuid,
    session_id: Uuid,
    kind: String,
    message: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct ConversationMessage {
    id: Uuid,
    session_id: Uuid,
    role: String,
    content: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct InteractiveSession {
    id: Uuid,
    session_id: Uuid,
    shim_session_id: Uuid,
    command: String,
    purpose: String,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    closed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
struct InteractiveTranscriptChunk {
    id: Uuid,
    interactive_session_id: Uuid,
    cursor: i64,
    stream: String,
    data: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(Debug, Serialize)]
struct LoginResponse {
    token: String,
    user: User,
}

#[derive(Debug, Deserialize)]
struct CreateSessionRequest {
    name: String,
    target_ip: String,
}

#[derive(Debug, Deserialize)]
struct UploadTunnelRequest {
    display_name: String,
    openvpn_profile: String,
}

#[derive(Debug, Deserialize)]
struct AdminUpsertUserRequest {
    email: String,
    role: String,
    password: String,
}

#[derive(Debug, Serialize)]
struct ShimConnectTunnelRequest {
    display_name: String,
    openvpn_profile: String,
}

#[derive(Debug, Deserialize)]
struct ShimTunnelResponse {
    status: String,
    last_error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ShimInteractiveCreateRequest {
    command: String,
    purpose: Option<String>,
    timeout_seconds: Option<u64>,
    idle_timeout_seconds: Option<u64>,
}

#[derive(Debug, Serialize)]
struct ShimInteractiveInputRequest {
    data: String,
}

#[derive(Debug, Deserialize)]
struct ShimInteractiveSessionResponse {
    id: Uuid,
    command: String,
    purpose: String,
    status: String,
    started_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ShimInteractiveFrame {
    cursor: u64,
    stream: String,
    data: String,
    time: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct ShimInteractiveOutputResponse {
    cursor: u64,
    status: String,
    frames: Vec<ShimInteractiveFrame>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AgentCommandRequest {
    command: String,
    timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgentCommandResponse {
    accepted: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Deserialize)]
struct AgentMessageRequest {
    message: String,
}

#[derive(Debug, Deserialize)]
struct InteractiveStartRequest {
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
struct InteractiveTranscriptQuery {
    after_cursor: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
struct AgentTurnResponse {
    answer: String,
    commands: Vec<AgentCommandExecution>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgentPlannedCommand {
    command: String,
    purpose: String,
}

#[derive(Debug, Clone, Serialize)]
struct AgentCommandExecution {
    command: String,
    purpose: String,
    skipped: bool,
    skip_reason: Option<String>,
    result: Option<AgentCommandResponse>,
}

#[derive(Debug, Deserialize)]
struct LlmPlan {
    answer: String,
    commands: Vec<AgentPlannedCommand>,
}

#[derive(Debug, Deserialize)]
struct LlmAnswer {
    answer: String,
}

#[derive(Debug, Serialize)]
struct OpenAiChatRequest {
    model: String,
    messages: Vec<OpenAiChatMessage>,
    temperature: f32,
    max_tokens: u32,
}

#[derive(Debug, Serialize)]
struct OpenAiChatMessage {
    role: &'static str,
    content: String,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    finish_reason: Option<String>,
    message: OpenAiResponseMessage,
}

#[derive(Debug, Deserialize)]
struct OpenAiResponseMessage {
    content: String,
}

#[derive(Debug, Serialize)]
struct CommandLlmRequest {
    model_path: String,
    model: String,
    system: String,
    user: String,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    service: &'static str,
    status: &'static str,
    version: &'static str,
    database: &'static str,
    model: ModelHealth,
}

#[derive(Debug, Serialize)]
struct ModelHealth {
    path: String,
    present: bool,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Debug, Deserialize)]
struct WsAuth {
    token: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionWsClientMessage {
    AgentMessage {
        request_id: String,
        message: String,
    },
    InteractiveStart {
        request_id: String,
        command: String,
        purpose: Option<String>,
    },
    InteractiveAttach {
        request_id: String,
        terminal_id: Uuid,
    },
    InteractiveInput {
        request_id: String,
        terminal_id: Uuid,
        data: String,
    },
    InteractiveStop {
        request_id: String,
        terminal_id: Uuid,
    },
}

#[derive(Debug, Serialize)]
struct SessionRealtimeSnapshot {
    kind: &'static str,
    session: Session,
    events: Vec<SessionEvent>,
    messages: Vec<ConversationMessage>,
    interactive_sessions: Vec<InteractiveSession>,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionAgentStarted {
    kind: &'static str,
    request_id: String,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionAgentResult {
    kind: &'static str,
    request_id: String,
    result: AgentTurnResponse,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
struct AgentProgressCommand {
    command: String,
    purpose: String,
    status: &'static str,
    skip_reason: Option<String>,
    result: Option<AgentCommandResponse>,
}

#[derive(Debug, Serialize)]
struct SessionAgentProgress {
    kind: &'static str,
    request_id: String,
    phase: &'static str,
    message: String,
    command: Option<AgentProgressCommand>,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionAgentError {
    kind: &'static str,
    request_id: String,
    error: String,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionInteractiveStarted {
    kind: &'static str,
    request_id: String,
    terminal: InteractiveSession,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionInteractiveOutput {
    kind: &'static str,
    terminal_id: Uuid,
    cursor: i64,
    stream: String,
    data: String,
    time: DateTime<Utc>,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionInteractiveStopped {
    kind: &'static str,
    request_id: String,
    terminal_id: Uuid,
    status: String,
    server_time: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionInteractiveError {
    kind: &'static str,
    request_id: String,
    error: String,
    server_time: DateTime<Utc>,
}

enum SessionWsUpdate {
    Progress(SessionAgentProgress),
    Finished {
        request_id: String,
        result: Result<AgentTurnResponse, String>,
    },
    InteractiveOutput(SessionInteractiveOutput),
    InteractiveStopped(SessionInteractiveStopped),
    InteractiveError(SessionInteractiveError),
}

#[derive(Debug, FromRow)]
struct StageRuntimeRow {
    session_id: Uuid,
    session_status: String,
    stage_status: Option<String>,
    stage_pid: Option<i64>,
    tap_name: Option<String>,
}

#[derive(Debug, FromRow)]
struct InteractiveMemoryRow {
    command: String,
    status: String,
    cursor: i64,
    stream: String,
    data: String,
    created_at: DateTime<Utc>,
}

type ApiError = (StatusCode, Json<ErrorResponse>);

const MAX_AGENT_PLAN_COMMANDS: usize = 3;
const AGENT_MEMORY_EVENT_LIMIT: usize = 4000;
const AGENT_MEMORY_STREAM_LIMIT: usize = 1200;
const AGENT_FINAL_OBSERVATION_LIMIT: usize = 8000;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aegis_orchestrator=info,tower_http=info,sqlx=warn".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let database_url = env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://aegis:aegis@127.0.0.1:5433/aegis".to_string());
    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect(&database_url)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;

    let stage_provider = StageProvider::from_env();
    let config = AppConfig {
        model_path: env::var("AEGIS_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("models/DeepHat-V1-7B")),
        llm_provider: LlmProvider::from_env(),
        llm_base_url: env::var("AEGIS_LLM_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8000/v1".to_string()),
        llm_model: env::var("AEGIS_LLM_MODEL").unwrap_or_else(|_| "DeepHat-V1-7B".to_string()),
        llm_api_key: env::var("AEGIS_LLM_API_KEY").ok(),
        llm_command: env::var("AEGIS_LLM_COMMAND").ok(),
        llm_temperature: env::var("AEGIS_LLM_TEMPERATURE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.0),
        llm_max_tokens: env::var("AEGIS_LLM_MAX_TOKENS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(768),
        shim_url: env::var("AEGIS_SHIM_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:19090".to_string()),
        stage_provider,
        firecracker_bin: env::var("AEGIS_FIRECRACKER_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("firecracker")),
        stage_kernel: env::var("AEGIS_STAGE_KERNEL")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("stage/kernels/vmlinux")),
        stage_rootfs: env::var("AEGIS_STAGE_ROOTFS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("stage/rootfs/kali-aegis.ext4")),
        stage_work_dir: env::var("AEGIS_STAGE_WORK_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".stage-work/firecracker")),
        netd_socket: env::var("AEGIS_NETD_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp/aegis-netd.sock")),
        max_stage_slots: env::var("AEGIS_MAX_STAGE_SLOTS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1024),
        session_timeout_minutes: env::var("AEGIS_SESSION_TIMEOUT_MINUTES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(60),
        delete_session_disk_on_pause: env::var("AEGIS_DELETE_SESSION_DISK_ON_PAUSE")
            .ok()
            .map(|value| parse_bool_flag(&value))
            .unwrap_or(true),
    };

    let http = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(180))
        .build()?;

    let state = AppState { db, config, http };
    reconcile_stale_stage_sessions(&state).await?;
    tokio::spawn(session_timeout_worker(state.clone()));

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/login", post(login))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/{session_id}", get(get_session))
        .route("/api/sessions/{session_id}/start", post(start_session))
        .route("/api/sessions/{session_id}/resume", post(resume_session))
        .route("/api/sessions/{session_id}/stop", post(stop_session))
        .route("/api/sessions/{session_id}/ws", get(session_ws))
        .route(
            "/api/sessions/{session_id}/agent/commands",
            post(run_agent_command),
        )
        .route(
            "/api/sessions/{session_id}/agent/messages",
            post(run_agent_turn),
        )
        .route(
            "/api/sessions/{session_id}/messages",
            get(list_conversation_messages),
        )
        .route(
            "/api/sessions/{session_id}/interactive",
            get(list_interactive_sessions).post(start_interactive_session),
        )
        .route(
            "/api/sessions/{session_id}/interactive/{terminal_id}/input",
            post(send_interactive_input),
        )
        .route(
            "/api/sessions/{session_id}/interactive/{terminal_id}/stop",
            post(stop_interactive_session),
        )
        .route(
            "/api/sessions/{session_id}/interactive/{terminal_id}/transcript",
            get(list_interactive_transcript),
        )
        .route(
            "/api/sessions/{session_id}/tunnel/openvpn",
            post(upload_openvpn),
        )
        .route("/api/sessions/{session_id}/events", get(list_events))
        .route("/api/admin/sessions", get(admin_list_sessions))
        .route("/api/admin/stages", get(admin_list_stages))
        .route(
            "/api/admin/users",
            get(admin_list_users).post(admin_upsert_user),
        )
        .route(
            "/api/admin/stages/{stage_id}/terminate",
            post(admin_terminate_stage),
        )
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], 8080));
    tracing::info!(%addr, "starting Aegis orchestrator");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

impl StageProvider {
    fn from_env() -> Self {
        match env::var("AEGIS_STAGE_PROVIDER")
            .unwrap_or_else(|_| "mock".to_string())
            .as_str()
        {
            "firecracker" => Self::Firecracker,
            _ => Self::Mock,
        }
    }
}

impl LlmProvider {
    fn from_env() -> Self {
        match env::var("AEGIS_LLM_PROVIDER")
            .unwrap_or_else(|_| "mock".to_string())
            .as_str()
        {
            "command" => Self::Command,
            "openai" | "openai-compatible" => Self::OpenAiCompatible,
            _ => Self::Mock,
        }
    }
}

fn parse_bool_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "y" | "on"
    )
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let database = if sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.db)
        .await
        .is_ok()
    {
        "ok"
    } else {
        "unavailable"
    };

    Json(HealthResponse {
        service: "aegis-orchestrator",
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        database,
        model: ModelHealth {
            path: state.config.model_path.display().to_string(),
            present: state.config.model_path.exists(),
        },
    })
}

async fn login(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let auth_user = sqlx::query_as::<_, AuthUser>(
        r#"
        SELECT id, email, role, created_at, password_hash
        FROM users
        WHERE lower(email) = lower($1)
        "#,
    )
    .bind(&payload.email)
    .fetch_optional(&state.db)
    .await
    .map_err(internal_error)?
    .ok_or_else(|| unauthorized("invalid email or password"))?;

    let password_hash = auth_user
        .password_hash
        .as_deref()
        .ok_or_else(|| unauthorized("invalid email or password"))?;
    if !verify_password(&payload.password, password_hash) {
        return Err(unauthorized("invalid email or password"));
    }

    let token = new_token();
    let expires_at = Utc::now() + ChronoDuration::days(7);
    sqlx::query(
        r#"
        INSERT INTO auth_tokens (token_hash, user_id, expires_at, created_at)
        VALUES ($1, $2, $3, $4)
        "#,
    )
    .bind(token_hash(&token))
    .bind(auth_user.id)
    .bind(expires_at)
    .bind(Utc::now())
    .execute(&state.db)
    .await
    .map_err(internal_error)?;

    let user = User {
        id: auth_user.id,
        email: auth_user.email,
        role: auth_user.role,
        created_at: auth_user.created_at,
    };

    Ok(Json(LoginResponse { token, user }))
}

async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Session>>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    Ok(Json(load_sessions_for_user(&state.db, &user).await?))
}

async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    let user = current_user(&state.db, &headers).await?;

    let now = Utc::now();
    let session_id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO sessions (id, owner_id, name, target_ip, status, created_at, updated_at)
        VALUES ($1, $2, $3, $4, 'created', $5, $5)
        "#,
    )
    .bind(session_id)
    .bind(user.id)
    .bind(payload.name.trim())
    .bind(validate_target_ip(&payload.target_ip)?)
    .bind(now)
    .execute(&state.db)
    .await
    .map_err(internal_error)?;
    push_event(&state.db, session_id, "session", "Session created").await?;

    Ok((
        StatusCode::CREATED,
        Json(load_session(&state.db, session_id).await?),
    ))
}

async fn get_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Session>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    Ok(Json(load_session(&state.db, session_id).await?))
}

async fn upload_openvpn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    Json(payload): Json<UploadTunnelRequest>,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    if !payload.openvpn_profile.contains("client") {
        return Err(bad_request(
            "profile does not look like an OpenVPN client config",
        ));
    }

    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;

    sqlx::query(
        r#"
        INSERT INTO connection_tunnels (id, session_id, kind, display_name, status, uploaded_at, openvpn_profile)
        VALUES ($1, $2, 'open_vpn', $3, 'uploaded', $4, $5)
        ON CONFLICT (session_id) DO UPDATE
        SET display_name = EXCLUDED.display_name,
            status = 'uploaded',
            uploaded_at = EXCLUDED.uploaded_at,
            openvpn_profile = EXCLUDED.openvpn_profile
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(session_id)
    .bind(payload.display_name)
    .bind(Utc::now())
    .bind(payload.openvpn_profile)
    .execute(&state.db)
    .await
    .map_err(internal_error)?;
    sqlx::query("UPDATE sessions SET updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(&state.db, session_id, "tunnel", "OpenVPN profile uploaded").await?;

    Ok((
        StatusCode::CREATED,
        Json(load_session(&state.db, session_id).await?),
    ))
}

async fn start_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    tracing::info!(%session_id, user_id = %user.id, "session start requested");
    queue_session_start(state, session_id).await
}

async fn queue_session_start(
    state: AppState,
    session_id: Uuid,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    let session = load_session(&state.db, session_id).await?;
    if session.status == "active" && session_has_live_stage(&session, &state.config) {
        return Ok((StatusCode::ACCEPTED, Json(session)));
    }
    if session.status == "active" {
        push_event(
            &state.db,
            session_id,
            "session",
            "Existing Stage VM is unavailable; respawning a fresh VM",
        )
        .await?;
    }
    if session.status == "starting" {
        return Ok((StatusCode::ACCEPTED, Json(session)));
    }
    if session.status == "terminated" {
        return Err(bad_request("terminated sessions cannot be resumed"));
    }

    load_tunnel_material(&state.db, session_id).await?;

    sqlx::query("UPDATE sessions SET status = 'starting', updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(&state.db, session_id, "stage", "Stage provisioning queued").await?;

    let task_state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = provision_session(task_state.clone(), session_id).await {
            let reason = api_error_message(&error).to_string();
            tracing::warn!(
                %session_id,
                error = %reason,
                "background stage provisioning failed"
            );
            if let Err(mark_error) =
                mark_session_start_failed(&task_state.db, session_id, &reason).await
            {
                tracing::warn!(
                    %session_id,
                    error = api_error_message(&mark_error),
                    "failed to mark session start failure"
                );
            }
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(load_session(&state.db, session_id).await?),
    ))
}

fn session_has_live_stage(session: &Session, config: &AppConfig) -> bool {
    if config.stage_provider != StageProvider::Firecracker {
        return session.stage.is_some();
    }

    let Some(stage) = &session.stage else {
        return false;
    };
    if matches!(stage.status.as_str(), "destroyed" | "failed") {
        return false;
    }
    stage
        .stage_pid
        .is_some_and(|pid| firecracker_process_is_live(pid, config))
}

async fn load_tunnel_material(db: &PgPool, session_id: Uuid) -> Result<TunnelMaterial, ApiError> {
    let tunnel = sqlx::query_as::<_, TunnelMaterial>(
        "SELECT display_name, openvpn_profile FROM connection_tunnels WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?
    .ok_or_else(|| bad_request("upload a connection tunnel before starting"))?;

    if tunnel.openvpn_profile.is_none() {
        return Err(bad_request(
            "uploaded tunnel is missing its OpenVPN profile",
        ));
    }

    Ok(tunnel)
}

async fn provision_session(state: AppState, session_id: Uuid) -> Result<(), ApiError> {
    let tunnel = load_tunnel_material(&state.db, session_id).await?;
    let openvpn_profile = tunnel
        .openvpn_profile
        .clone()
        .ok_or_else(|| bad_request("uploaded tunnel is missing its OpenVPN profile"))?;
    let (openvpn_profile, vpn_endpoint) =
        prepare_openvpn_profile_for_stage(session_id, openvpn_profile)?;
    tracing::info!(
        %session_id,
        vpn_remote_host = ?vpn_endpoint.as_ref().map(|endpoint| endpoint.host.as_str()),
        vpn_remote_port = ?vpn_endpoint.as_ref().map(|endpoint| endpoint.port.as_str()),
        vpn_remote_proto = ?vpn_endpoint.as_ref().map(|endpoint| endpoint.proto.as_str()),
        "parsed OpenVPN remote"
    );
    let reserved_stage = reserve_stage(&state.db, &state.config, session_id).await?;
    if let Some(network) = &reserved_stage.network {
        tracing::info!(
            %session_id,
            stage_id = %reserved_stage.id,
            slot = network.slot,
            tap_name = %network.tap_name,
            host_ip = %network.host_ip,
            guest_ip = %network.guest_ip,
            shim_url = %network.shim_url,
            "reserved stage network"
        );
    } else {
        tracing::info!(%session_id, stage_id = %reserved_stage.id, "reserved mock stage");
    }
    let stage = match spawn_stage(
        &state.config,
        session_id,
        &reserved_stage,
        vpn_endpoint.as_ref(),
    )
    .await
    {
        Ok(stage) => stage,
        Err(error) => {
            tracing::warn!(
                %session_id,
                error = api_error_message(&error),
                "failed to spawn stage"
            );
            mark_stage_failed(&state.db, reserved_stage.id).await?;
            let reason = api_error_message(&error).to_string();
            mark_session_start_failed(&state.db, session_id, &reason).await?;
            return Ok(());
        }
    };
    let now = Utc::now();
    sqlx::query(
        "UPDATE connection_tunnels SET status = 'stage_connect_requested' WHERE session_id = $1",
    )
    .bind(session_id)
    .execute(&state.db)
    .await
    .map_err(internal_error)?;
    sqlx::query(
        r#"
        INSERT INTO stages (
            id, session_id, status, shim_url, last_health_at, created_at, stage_pid,
            stage_slot, tap_name, host_ip, guest_ip
        )
        VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $9, $10)
        ON CONFLICT (session_id) DO UPDATE
        SET status = EXCLUDED.status,
            shim_url = EXCLUDED.shim_url,
            last_health_at = EXCLUDED.last_health_at,
            stage_pid = EXCLUDED.stage_pid,
            stage_slot = EXCLUDED.stage_slot,
            tap_name = EXCLUDED.tap_name,
            host_ip = EXCLUDED.host_ip,
            guest_ip = EXCLUDED.guest_ip
        "#,
    )
    .bind(stage.id)
    .bind(session_id)
    .bind("booting")
    .bind(&stage.shim_url)
    .bind(now)
    .bind(stage.stage_pid)
    .bind(stage.stage_slot)
    .bind(&stage.tap_name)
    .bind(&stage.host_ip)
    .bind(&stage.guest_ip)
    .execute(&state.db)
    .await
    .map_err(internal_error)?;
    push_event(
        &state.db,
        session_id,
        "stage",
        "Stage provisioned; waiting for Shim tunnel connect",
    )
    .await?;

    let shim_url = stage.shim_url.as_deref().unwrap_or(&state.config.shim_url);
    if let Err(error) = wait_for_shim(&state.http, shim_url).await {
        let reason = api_error_message(&error).to_string();
        tracing::warn!(
            %session_id,
            shim_url,
            error = %reason,
            "stage Shim did not become ready"
        );
        cleanup_failed_start(&state, session_id, &stage, &reason).await?;
        return Ok(());
    }

    let shim_response = connect_stage_tunnel(
        &state.http,
        shim_url,
        ShimConnectTunnelRequest {
            display_name: tunnel.display_name,
            openvpn_profile,
        },
    )
    .await;
    let shim_response = match shim_response {
        Ok(response) => response,
        Err(error) => {
            let reason = api_error_message(&error).to_string();
            tracing::warn!(
                %session_id,
                shim_url,
                error = %reason,
                "stage Shim tunnel connect failed"
            );
            cleanup_failed_start(&state, session_id, &stage, &reason).await?;
            return Ok(());
        }
    };
    if state.config.stage_provider == StageProvider::Firecracker
        && shim_response.status != "connected"
    {
        let reason = match shim_response.last_error.as_deref() {
            Some(error) if !error.trim().is_empty() => format!(
                "stage Shim did not connect OpenVPN: status={}, error={error}",
                shim_response.status
            ),
            _ => format!(
                "stage Shim did not connect OpenVPN: status={}",
                shim_response.status
            ),
        };
        tracing::warn!(
            %session_id,
            shim_url,
            status = %shim_response.status,
            last_error = ?shim_response.last_error,
            "stage Shim reported unsuccessful OpenVPN connect"
        );
        cleanup_failed_start(&state, session_id, &stage, &reason).await?;
        return Ok(());
    }
    let now = Utc::now();
    sqlx::query("UPDATE stages SET status = 'healthy', last_health_at = $1 WHERE id = $2")
        .bind(now)
        .bind(stage.id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    sqlx::query("UPDATE sessions SET status = 'active', updated_at = $1 WHERE id = $2")
        .bind(now)
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    sqlx::query("UPDATE connection_tunnels SET status = $1 WHERE session_id = $2")
        .bind(&shim_response.status)
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(
        &state.db,
        session_id,
        "tunnel",
        &format!("Shim tunnel status: {}", shim_response.status),
    )
    .await?;
    if let Some(error) = shim_response.last_error {
        push_event(
            &state.db,
            session_id,
            "tunnel",
            &format!("Shim tunnel error: {error}"),
        )
        .await?;
    }

    push_event(&state.db, session_id, "agent", "Agent session ready").await?;

    Ok(())
}

struct SpawnedStage {
    id: Uuid,
    shim_url: Option<String>,
    stage_pid: Option<i64>,
    stage_slot: Option<i32>,
    tap_name: Option<String>,
    host_ip: Option<String>,
    guest_ip: Option<String>,
}

#[derive(Debug, Clone)]
struct ReservedStage {
    id: Uuid,
    network: Option<StageNetwork>,
}

#[derive(Debug, Clone)]
struct StageNetwork {
    slot: i32,
    tap_name: String,
    host_ip: String,
    guest_ip: String,
    host_cidr: String,
    shim_url: String,
    guest_mac: String,
}

#[derive(Debug, Clone)]
struct VpnEndpoint {
    host: String,
    port: String,
    proto: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum NetdRequest<'a> {
    SetupStage {
        slot: i32,
        tap_name: &'a str,
        host_cidr: &'a str,
        guest_ip: &'a str,
        vpn_remote_host: Option<&'a str>,
        vpn_remote_port: Option<&'a str>,
        vpn_remote_proto: Option<&'a str>,
    },
    TeardownStage {
        tap_name: &'a str,
    },
}

#[derive(Debug, Deserialize)]
struct NetdResponse {
    ok: bool,
    message: String,
}

async fn reserve_stage(
    db: &PgPool,
    config: &AppConfig,
    session_id: Uuid,
) -> Result<ReservedStage, ApiError> {
    match config.stage_provider {
        StageProvider::Mock => Ok(ReservedStage {
            id: Uuid::new_v4(),
            network: None,
        }),
        StageProvider::Firecracker => {
            for _ in 0..3 {
                let network =
                    allocate_stage_network(db, session_id, config.max_stage_slots).await?;
                let stage_id = Uuid::new_v4();
                let result = sqlx::query_scalar::<_, Uuid>(
                    r#"
                    INSERT INTO stages (
                        id, session_id, status, shim_url, created_at,
                        stage_slot, tap_name, host_ip, guest_ip
                    )
                    VALUES ($1, $2, 'provisioning', $3, $4, $5, $6, $7, $8)
                    ON CONFLICT (session_id) DO UPDATE
                    SET status = 'provisioning',
                        shim_url = EXCLUDED.shim_url,
                        last_health_at = NULL,
                        stage_pid = NULL,
                        stage_slot = EXCLUDED.stage_slot,
                        tap_name = EXCLUDED.tap_name,
                        host_ip = EXCLUDED.host_ip,
                        guest_ip = EXCLUDED.guest_ip
                    RETURNING id
                    "#,
                )
                .bind(stage_id)
                .bind(session_id)
                .bind(&network.shim_url)
                .bind(Utc::now())
                .bind(network.slot)
                .bind(&network.tap_name)
                .bind(&network.host_ip)
                .bind(&network.guest_ip)
                .fetch_one(db)
                .await;

                match result {
                    Ok(id) => {
                        return Ok(ReservedStage {
                            id,
                            network: Some(network),
                        });
                    }
                    Err(error) if is_unique_violation(&error) => continue,
                    Err(error) => return Err(internal_error(error)),
                }
            }

            Err(bad_gateway("could not reserve a unique stage network slot"))
        }
    }
}

async fn allocate_stage_network(
    db: &PgPool,
    session_id: Uuid,
    max_stage_slots: i32,
) -> Result<StageNetwork, ApiError> {
    let active_slots = sqlx::query_scalar::<_, i32>(
        r#"
        SELECT stage_slot
        FROM stages
        WHERE stage_slot IS NOT NULL
          AND status NOT IN ('destroyed', 'failed')
          AND session_id <> $1
        ORDER BY stage_slot ASC
        "#,
    )
    .bind(session_id)
    .fetch_all(db)
    .await
    .map_err(internal_error)?;

    let slot = (1..=max_stage_slots)
        .find(|candidate| !active_slots.contains(candidate))
        .ok_or_else(|| bad_gateway("no stage network slots are available"))?;

    Ok(stage_network(slot))
}

fn stage_network(slot: i32) -> StageNetwork {
    let network_offset = slot * 4;
    let third_octet = network_offset / 256;
    let fourth_octet = network_offset % 256;
    let host_ip = format!("172.30.{third_octet}.{}", fourth_octet + 1);
    let guest_ip = format!("172.30.{third_octet}.{}", fourth_octet + 2);
    let shim_port = env::var("AEGIS_STAGE_SHIM_PORT").unwrap_or_else(|_| "19090".to_string());
    let mac_hi = (slot / 256) & 255;
    let mac_lo = slot & 255;

    StageNetwork {
        slot,
        tap_name: format!("ag{slot}"),
        host_cidr: format!("{host_ip}/30"),
        shim_url: format!("http://{guest_ip}:{shim_port}"),
        guest_mac: format!("AA:FC:00:00:{mac_hi:02X}:{mac_lo:02X}"),
        host_ip,
        guest_ip,
    }
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|database_error| database_error.code())
        .is_some_and(|code| code == "23505")
}

async fn mark_stage_failed(db: &PgPool, stage_id: Uuid) -> Result<(), ApiError> {
    sqlx::query("UPDATE stages SET status = 'failed' WHERE id = $1")
        .bind(stage_id)
        .execute(db)
        .await
        .map_err(internal_error)?;

    Ok(())
}

async fn cleanup_failed_start(
    state: &AppState,
    session_id: Uuid,
    stage: &SpawnedStage,
    reason: &str,
) -> Result<(), ApiError> {
    if let Some(pid) = stage.stage_pid {
        if let Err(error) = terminate_stage_process(pid).await {
            tracing::warn!(?error, %session_id, "failed to terminate stage after start failure");
        }
    }
    if let Some(tap_name) = &stage.tap_name {
        if let Err(error) = netd_request(
            &state.config,
            NetdRequest::TeardownStage {
                tap_name: tap_name.as_str(),
            },
        )
        .await
        {
            tracing::warn!(?error, %session_id, tap_name, "failed to tear down stage network after start failure");
        }
    }

    sqlx::query("UPDATE stages SET status = 'failed' WHERE id = $1")
        .bind(stage.id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    sqlx::query("UPDATE sessions SET status = 'failed', updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(
        &state.db,
        session_id,
        "stage",
        &format!("Stage start failed: {reason}"),
    )
    .await?;
    if matches!(state.config.stage_provider, StageProvider::Firecracker) {
        let console = state
            .config
            .stage_work_dir
            .join(session_id.to_string())
            .join("console.log");
        push_event(
            &state.db,
            session_id,
            "stage",
            &format!("Firecracker console log: {}", console.display()),
        )
        .await?;
    }

    Ok(())
}

async fn mark_session_start_failed(
    db: &PgPool,
    session_id: Uuid,
    reason: &str,
) -> Result<(), ApiError> {
    sqlx::query("UPDATE sessions SET status = 'failed', updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(db)
        .await
        .map_err(internal_error)?;
    push_event(
        db,
        session_id,
        "stage",
        &format!("Stage start failed: {reason}"),
    )
    .await?;

    Ok(())
}

async fn spawn_stage(
    config: &AppConfig,
    session_id: Uuid,
    reserved_stage: &ReservedStage,
    vpn_endpoint: Option<&VpnEndpoint>,
) -> Result<SpawnedStage, ApiError> {
    match config.stage_provider {
        StageProvider::Mock => Ok(SpawnedStage {
            id: reserved_stage.id,
            shim_url: Some(config.shim_url.clone()),
            stage_pid: None,
            stage_slot: None,
            tap_name: None,
            host_ip: None,
            guest_ip: None,
        }),
        StageProvider::Firecracker => {
            let network = reserved_stage
                .network
                .as_ref()
                .ok_or_else(|| bad_gateway("missing reserved stage network"))?;
            tracing::info!(
                %session_id,
                slot = network.slot,
                tap_name = %network.tap_name,
                host_cidr = %network.host_cidr,
                guest_ip = %network.guest_ip,
                "requesting netd stage setup"
            );
            let netd_message = netd_request(
                config,
                NetdRequest::SetupStage {
                    slot: network.slot,
                    tap_name: &network.tap_name,
                    host_cidr: &network.host_cidr,
                    guest_ip: &network.guest_ip,
                    vpn_remote_host: vpn_endpoint.map(|endpoint| endpoint.host.as_str()),
                    vpn_remote_port: vpn_endpoint.map(|endpoint| endpoint.port.as_str()),
                    vpn_remote_proto: vpn_endpoint.map(|endpoint| endpoint.proto.as_str()),
                },
            )
            .await?;
            tracing::info!(%session_id, message = %netd_message, "netd stage setup complete");

            let mut child = match start_firecracker(config, session_id, network).await {
                Ok(child) => child,
                Err(error) => {
                    let _ = netd_request(
                        config,
                        NetdRequest::TeardownStage {
                            tap_name: &network.tap_name,
                        },
                    )
                    .await;
                    return Err(error);
                }
            };

            let pid = child.id().map(i64::from);
            let netd_socket = config.netd_socket.clone();
            let tap_name = network.tap_name.clone();
            tokio::spawn(async move {
                let _ = child.wait().await;
                if let Err(error) = netd_teardown_socket(&netd_socket, &tap_name).await {
                    tracing::warn!(
                        ?error,
                        tap_name,
                        "failed to tear down stage network after Firecracker exit"
                    );
                }
            });

            Ok(SpawnedStage {
                id: reserved_stage.id,
                shim_url: Some(network.shim_url.clone()),
                stage_pid: pid,
                stage_slot: Some(network.slot),
                tap_name: Some(network.tap_name.clone()),
                host_ip: Some(network.host_ip.clone()),
                guest_ip: Some(network.guest_ip.clone()),
            })
        }
    }
}

async fn start_firecracker(
    config: &AppConfig,
    session_id: Uuid,
    network: &StageNetwork,
) -> Result<Child, ApiError> {
    if !config.stage_kernel.exists() {
        return Err(bad_gateway(&format!(
            "stage kernel not found: {}",
            config.stage_kernel.display()
        )));
    }
    if !config.stage_rootfs.exists() {
        return Err(bad_gateway(&format!(
            "stage rootfs not found: {}",
            config.stage_rootfs.display()
        )));
    }
    validate_stage_kernel_has_tun(&config.stage_kernel).await?;

    let work_dir = config.stage_work_dir.join(session_id.to_string());
    tracing::info!(
        %session_id,
        work_dir = %work_dir.display(),
        kernel = %config.stage_kernel.display(),
        rootfs = %config.stage_rootfs.display(),
        "preparing Firecracker stage"
    );
    fs::create_dir_all(&work_dir)
        .await
        .map_err(|error| bad_gateway(&format!("failed to create stage work dir: {error}")))?;
    let sock = work_dir.join("firecracker.sock");
    let log = work_dir.join("firecracker.log");
    let metrics = work_dir.join("metrics.json");
    let console = work_dir.join("console.log");
    let firecracker_stderr = work_dir.join("firecracker.stderr.log");
    let rootfs_copy = session_rootfs_copy_path(config, session_id);

    let _ = fs::remove_file(&sock).await;
    let _ = fs::remove_file(&metrics).await;
    let _ = fs::remove_file(&console).await;
    let _ = fs::remove_file(&firecracker_stderr).await;
    fs::write(&metrics, "{}\n")
        .await
        .map_err(|error| bad_gateway(&format!("failed to initialize metrics file: {error}")))?;
    fs::copy(&config.stage_rootfs, &rootfs_copy)
        .await
        .map_err(|error| bad_gateway(&format!("failed to copy stage rootfs: {error}")))?;
    tracing::info!(
        %session_id,
        rootfs_copy = %rootfs_copy.display(),
        "copied stage rootfs"
    );

    let console_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&console)
        .map_err(|error| {
            bad_gateway(&format!(
                "failed to open Firecracker console log {}: {error}",
                console.display()
            ))
        })?;
    let firecracker_stderr_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&firecracker_stderr)
        .map_err(|error| {
            bad_gateway(&format!(
                "failed to open Firecracker stderr log {}: {error}",
                firecracker_stderr.display()
            ))
        })?;

    let mut child = Command::new(&config.firecracker_bin)
        .arg("--api-sock")
        .arg(&sock)
        .arg("--log-path")
        .arg(&log)
        .arg("--level")
        .arg("Debug")
        .arg("--metrics-path")
        .arg(&metrics)
        .stdin(Stdio::null())
        .stdout(Stdio::from(console_file))
        .stderr(Stdio::from(firecracker_stderr_file))
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            bad_gateway(&format!(
                "failed to spawn Firecracker {}: {error}",
                config.firecracker_bin.display()
            ))
        })?;
    tracing::info!(
        %session_id,
        pid = ?child.id(),
        socket = %sock.display(),
        log = %log.display(),
        metrics = %metrics.display(),
        console = %console.display(),
        stderr = %firecracker_stderr.display(),
        "Firecracker process spawned"
    );

    if let Err(error) = wait_for_unix_socket(&sock).await {
        let _ = child.kill().await;
        return Err(error);
    }
    tracing::info!(%session_id, socket = %sock.display(), "Firecracker API socket ready");

    let boot_args = format!(
        "console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda rw init=/firecracker-init ip={}::{}:255.255.255.252:kali-aegis:eth0:off",
        network.guest_ip, network.host_ip
    );

    if let Err(error) = configure_firecracker(config, network, &sock, &rootfs_copy, boot_args).await
    {
        let _ = child.kill().await;
        return Err(error);
    }
    tracing::info!(%session_id, "Firecracker VM configured and started");

    Ok(child)
}

async fn validate_stage_kernel_has_tun(kernel: &PathBuf) -> Result<(), ApiError> {
    let bytes = fs::read(kernel)
        .await
        .map_err(|error| bad_gateway(&format!("failed to read stage kernel: {error}")))?;
    if kernel_bytes_have_builtin_tun(&bytes) {
        return Ok(());
    }

    Err(bad_gateway(&format!(
        "stage kernel {} does not appear to include built-in TUN/TAP support. OpenVPN inside the Stage requires CONFIG_TUN=y; replace stage/kernels/vmlinux with a Firecracker-compatible kernel built with CONFIG_TUN=y and rerun aegis-start.",
        kernel.display()
    )))
}

fn kernel_bytes_have_builtin_tun(bytes: &[u8]) -> bool {
    const NEEDLES: &[&[u8]] = &[
        b"tun_chr_open",
        b"tun_chr_ioctl",
        b"tun_net_init",
        b"tun_set_iff",
        b"Universal TUN/TAP",
        b"/dev/net/tun",
    ];

    NEEDLES
        .iter()
        .any(|needle| bytes.windows(needle.len()).any(|window| window == *needle))
}

fn session_rootfs_copy_path(config: &AppConfig, session_id: Uuid) -> PathBuf {
    config
        .stage_work_dir
        .join(session_id.to_string())
        .join("rootfs.ext4")
}

async fn configure_firecracker(
    config: &AppConfig,
    network: &StageNetwork,
    sock: &PathBuf,
    rootfs_copy: &PathBuf,
    boot_args: String,
) -> Result<(), ApiError> {
    tracing::info!(
        socket = %sock.display(),
        tap_name = %network.tap_name,
        guest_mac = %network.guest_mac,
        guest_ip = %network.guest_ip,
        host_ip = %network.host_ip,
        "configuring Firecracker VM"
    );
    VmBuilder::new(sock)
        .boot_source(BootSource {
            kernel_image_path: absolute_path(&config.stage_kernel)?,
            boot_args: Some(boot_args),
            initrd_path: None,
        })
        .machine_config(MachineConfiguration {
            vcpu_count: NonZeroU64::new(2).expect("static vCPU count is non-zero"),
            mem_size_mib: 2048,
            smt: false,
            track_dirty_pages: false,
            cpu_template: None,
            huge_pages: None,
        })
        .drive(Drive {
            drive_id: "rootfs".to_string(),
            path_on_host: Some(absolute_path(rootfs_copy)?),
            is_root_device: true,
            is_read_only: Some(false),
            cache_type: DriveCacheType::Writeback,
            io_engine: DriveIoEngine::Sync,
            partuuid: None,
            rate_limiter: None,
            socket: None,
        })
        .network_interface(NetworkInterface {
            iface_id: "eth0".to_string(),
            guest_mac: Some(network.guest_mac.clone()),
            host_dev_name: network.tap_name.clone(),
            rx_rate_limiter: None,
            tx_rate_limiter: None,
        })
        .start()
        .await
        .map_err(|error| bad_gateway(&format!("failed to configure Firecracker VM: {error}")))?;

    Ok(())
}

async fn wait_for_unix_socket(sock: &PathBuf) -> Result<(), ApiError> {
    for _ in 0..80 {
        if UnixStream::connect(sock).await.is_ok() {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }

    Err(bad_gateway(&format!(
        "Firecracker API socket did not appear: {}",
        sock.display()
    )))
}

async fn netd_request(config: &AppConfig, request: NetdRequest<'_>) -> Result<String, ApiError> {
    let request_debug = format!("{request:?}");
    tracing::info!(
        request = %request_debug,
        socket = %config.netd_socket.display(),
        "sending netd request"
    );
    let body = serde_json::to_vec(&request)
        .map_err(|error| bad_gateway(&format!("failed to encode netd request: {error}")))?;
    let mut payload = body;
    payload.push(b'\n');
    let response = unix_json_line_request(&config.netd_socket, payload).await?;
    let response: NetdResponse = serde_json::from_str(&response)
        .map_err(|error| bad_gateway(&format!("invalid netd response: {error}")))?;
    if response.ok {
        tracing::info!(request = %request_debug, message = %response.message, "netd request succeeded");
        Ok(response.message)
    } else {
        tracing::warn!(request = %request_debug, message = %response.message, "netd request failed");
        Err(bad_gateway(&format!(
            "netd rejected request: {}",
            response.message
        )))
    }
}

async fn netd_teardown_socket(socket: &PathBuf, tap_name: &str) -> Result<String, ApiError> {
    tracing::info!(tap_name, socket = %socket.display(), "sending netd teardown request");
    let body = serde_json::to_vec(&NetdRequest::TeardownStage { tap_name })
        .map_err(|error| bad_gateway(&format!("failed to encode netd request: {error}")))?;
    let mut payload = body;
    payload.push(b'\n');
    let response = unix_json_line_request(socket, payload).await?;
    let response: NetdResponse = serde_json::from_str(&response)
        .map_err(|error| bad_gateway(&format!("invalid netd response: {error}")))?;
    if response.ok {
        tracing::info!(tap_name, message = %response.message, "netd teardown succeeded");
        Ok(response.message)
    } else {
        tracing::warn!(tap_name, message = %response.message, "netd teardown failed");
        Err(bad_gateway(&format!(
            "netd rejected request: {}",
            response.message
        )))
    }
}

async fn unix_json_line_request(sock: &PathBuf, request: Vec<u8>) -> Result<String, ApiError> {
    let mut stream = UnixStream::connect(sock).await.map_err(|error| {
        bad_gateway(&format!(
            "failed to connect to netd {}: {error}",
            sock.display()
        ))
    })?;
    stream
        .write_all(&request)
        .await
        .map_err(|error| bad_gateway(&format!("failed to write netd request: {error}")))?;
    stream
        .shutdown()
        .await
        .map_err(|error| bad_gateway(&format!("failed to finish netd request: {error}")))?;

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .map_err(|error| bad_gateway(&format!("failed to read netd response: {error}")))?;
    Ok(response)
}

fn absolute_path(path: &PathBuf) -> Result<String, ApiError> {
    path.canonicalize()
        .map(|path| path.display().to_string())
        .map_err(|error| bad_gateway(&format!("failed to resolve {}: {error}", path.display())))
}

fn parse_openvpn_remote(profile: &str) -> Option<VpnEndpoint> {
    let mut proto = "udp".to_string();
    for line in profile.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("proto") => {
                if let Some(value) = parts.next() {
                    proto = value.to_ascii_lowercase();
                }
            }
            Some("remote") => {
                let host = parts.next()?.to_string();
                let port = parts.next().unwrap_or("1194").to_string();
                let proto = parts
                    .next()
                    .map(|value| value.to_ascii_lowercase())
                    .unwrap_or_else(|| proto.clone());
                return Some(VpnEndpoint { host, port, proto });
            }
            _ => {}
        }
    }

    None
}

fn prepare_openvpn_profile_for_stage(
    session_id: Uuid,
    profile: String,
) -> Result<(String, Option<VpnEndpoint>), ApiError> {
    let (profile, stripped_script_directives) = sanitize_openvpn_profile_for_stage(&profile);
    if stripped_script_directives > 0 {
        tracing::info!(
            %session_id,
            stripped_script_directives,
            "removed client-side OpenVPN script directives for stage safety"
        );
    }

    let Some(endpoint) = parse_openvpn_remote(&profile) else {
        return Ok((profile, None));
    };
    if endpoint.host.parse::<IpAddr>().is_ok() {
        return Ok((profile, Some(endpoint)));
    }

    let resolved_ip = resolve_openvpn_remote_ipv4(&endpoint)?;
    let resolved_host = resolved_ip.to_string();
    let rewritten_profile = rewrite_first_openvpn_remote_host(&profile, &resolved_host);
    tracing::info!(
        %session_id,
        vpn_remote_host = %endpoint.host,
        vpn_remote_ip = %resolved_host,
        vpn_remote_port = %endpoint.port,
        vpn_remote_proto = %endpoint.proto,
        "resolved OpenVPN remote for stage bootstrap allowlist"
    );

    Ok((
        rewritten_profile,
        Some(VpnEndpoint {
            host: resolved_host,
            port: endpoint.port,
            proto: endpoint.proto,
        }),
    ))
}

fn sanitize_openvpn_profile_for_stage(profile: &str) -> (String, usize) {
    let mut sanitized = String::with_capacity(profile.len());
    let mut stripped = 0usize;
    let mut inline_block: Option<String> = None;

    for line in profile.lines() {
        let trimmed = line.trim();
        if let Some(block) = inline_block.as_deref() {
            sanitized.push_str(line);
            sanitized.push('\n');
            if trimmed.eq_ignore_ascii_case(&format!("</{block}>")) {
                inline_block = None;
            }
            continue;
        }

        if trimmed.starts_with('<') && !trimmed.starts_with("</") {
            if let Some(end) = trimmed.find('>') {
                let tag = trimmed[1..end].trim().to_ascii_lowercase();
                if matches!(
                    tag.as_str(),
                    "ca" | "cert" | "key" | "tls-auth" | "tls-crypt" | "secret"
                ) {
                    inline_block = Some(tag);
                }
            }
            sanitized.push_str(line);
            sanitized.push('\n');
            continue;
        }

        let directive = trimmed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            directive.as_str(),
            "script-security"
                | "up"
                | "down"
                | "down-pre"
                | "ipchange"
                | "route-up"
                | "route-pre-down"
                | "learn-address"
        ) {
            stripped += 1;
            continue;
        }

        sanitized.push_str(line);
        sanitized.push('\n');
    }

    if !profile.ends_with('\n') {
        sanitized.pop();
    }

    let mut sanitized = ensure_openvpn_pull_filter(
        &sanitized,
        "pull-filter ignore \"block-outside-dns\"",
        "block-outside-dns",
    );
    if !profile.ends_with('\n') && sanitized.ends_with('\n') {
        sanitized.pop();
    }

    (sanitized, stripped)
}

fn ensure_openvpn_pull_filter(profile: &str, line_to_add: &str, needle: &str) -> String {
    let has_filter = profile.lines().any(|line| {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        lower.starts_with("pull-filter") && lower.contains(&needle.to_ascii_lowercase())
    });
    if has_filter {
        return profile.to_string();
    }

    let mut updated = String::with_capacity(profile.len() + line_to_add.len() + 2);
    updated.push_str(profile);
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(line_to_add);
    updated.push('\n');
    updated
}

fn resolve_openvpn_remote_ipv4(endpoint: &VpnEndpoint) -> Result<IpAddr, ApiError> {
    let port = endpoint.port.parse::<u16>().map_err(|error| {
        bad_request(&format!(
            "OpenVPN remote port is invalid: {} ({error})",
            endpoint.port
        ))
    })?;
    let addresses = (endpoint.host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| {
            bad_gateway(&format!(
                "failed to resolve OpenVPN remote {}:{}: {error}",
                endpoint.host, endpoint.port
            ))
        })?;

    addresses
        .map(|address| address.ip())
        .find(|address| address.is_ipv4())
        .ok_or_else(|| {
            bad_gateway(&format!(
                "OpenVPN remote {} resolved without an IPv4 address",
                endpoint.host
            ))
        })
}

fn rewrite_first_openvpn_remote_host(profile: &str, resolved_host: &str) -> String {
    let mut rewritten = String::with_capacity(profile.len() + resolved_host.len());
    let mut replaced = false;

    for line in profile.lines() {
        if !replaced {
            let leading_len = line.len() - line.trim_start().len();
            let leading = &line[..leading_len];
            let trimmed = line.trim_start();
            let tokens = trimmed.split_whitespace().collect::<Vec<_>>();
            if tokens.first() == Some(&"remote") && tokens.len() >= 2 {
                rewritten.push_str(leading);
                rewritten.push_str("remote ");
                rewritten.push_str(resolved_host);
                for token in tokens.iter().skip(2) {
                    rewritten.push(' ');
                    rewritten.push_str(token);
                }
                rewritten.push('\n');
                replaced = true;
                continue;
            }
        }

        rewritten.push_str(line);
        rewritten.push('\n');
    }

    if !profile.ends_with('\n') {
        rewritten.pop();
    }

    rewritten
}

async fn stop_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Session>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    dismiss_session(
        &state,
        session_id,
        "Session paused; stage dismissed",
        "paused",
    )
    .await?;

    Ok(Json(load_session(&state.db, session_id).await?))
}

async fn resume_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    start_session(State(state), headers, Path(session_id)).await
}

async fn dismiss_session(
    state: &AppState,
    session_id: Uuid,
    event_message: &str,
    session_status: &str,
) -> Result<(), ApiError> {
    stop_session_interactive_terminals(state, session_id, session_status).await?;
    if let Some(shim_url) = stage_shim_url(&state.db, session_id).await? {
        if let Err(error) = disconnect_stage_tunnel(&state.http, &shim_url).await {
            tracing::warn!(?error, %session_id, "failed to disconnect stage tunnel");
            push_event(
                &state.db,
                session_id,
                "tunnel",
                "Stage tunnel disconnect request failed; continuing teardown",
            )
            .await?;
        }
    }
    if let Some(pid) = stage_pid(&state.db, session_id).await? {
        terminate_stage_process(pid).await?;
    }
    if let Some(tap_name) = stage_tap_name(&state.db, session_id).await? {
        if let Err(error) = netd_request(
            &state.config,
            NetdRequest::TeardownStage {
                tap_name: tap_name.as_str(),
            },
        )
        .await
        {
            tracing::warn!(?error, %session_id, tap_name, "failed to tear down stage network");
        }
    }
    if session_status == "paused" {
        delete_session_disk_after_pause(state, session_id).await;
    }
    sqlx::query("UPDATE sessions SET status = $1, updated_at = $2 WHERE id = $3")
        .bind(session_status)
        .bind(Utc::now())
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    sqlx::query("UPDATE stages SET status = 'destroyed' WHERE session_id = $1")
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(&state.db, session_id, "session", event_message).await?;

    Ok(())
}

async fn delete_session_disk_after_pause(state: &AppState, session_id: Uuid) {
    if !state.config.delete_session_disk_on_pause {
        tracing::info!(
            %session_id,
            "leaving Firecracker session disk in place because AEGIS_DELETE_SESSION_DISK_ON_PAUSE is disabled"
        );
        return;
    }
    if state.config.stage_provider != StageProvider::Firecracker {
        return;
    }

    let rootfs_copy = session_rootfs_copy_path(&state.config, session_id);
    match fs::remove_file(&rootfs_copy).await {
        Ok(()) => {
            tracing::info!(
                %session_id,
                rootfs_copy = %rootfs_copy.display(),
                "deleted paused session Firecracker disk"
            );
            if let Err(error) = push_event(
                &state.db,
                session_id,
                "stage",
                "Deleted paused session disk; resume will spawn a fresh VM",
            )
            .await
            {
                tracing::warn!(
                    ?error,
                    %session_id,
                    "failed to record paused session disk deletion event"
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(
                %session_id,
                rootfs_copy = %rootfs_copy.display(),
                "paused session Firecracker disk was already absent"
            );
        }
        Err(error) => {
            tracing::warn!(
                %session_id,
                rootfs_copy = %rootfs_copy.display(),
                %error,
                "failed to delete paused session Firecracker disk"
            );
            if let Err(event_error) = push_event(
                &state.db,
                session_id,
                "stage",
                &format!(
                    "Failed to delete paused session disk {}: {error}",
                    rootfs_copy.display()
                ),
            )
            .await
            {
                tracing::warn!(
                    ?event_error,
                    %session_id,
                    "failed to record paused session disk deletion failure event"
                );
            }
        }
    }
}

async fn reconcile_stale_stage_sessions(state: &AppState) -> anyhow::Result<()> {
    if state.config.stage_provider != StageProvider::Firecracker {
        return Ok(());
    }

    let rows = sqlx::query_as::<_, StageRuntimeRow>(
        r#"
        SELECT
            sessions.id AS session_id,
            sessions.status AS session_status,
            stages.status AS stage_status,
            stages.stage_pid,
            stages.tap_name
        FROM sessions
        LEFT JOIN stages ON stages.session_id = sessions.id
        WHERE sessions.status IN ('active', 'starting')
        "#,
    )
    .fetch_all(&state.db)
    .await?;

    for row in rows {
        let reason = stale_stage_reason(&row, &state.config);
        let Some(reason) = reason else {
            continue;
        };

        tracing::warn!(
            session_id = %row.session_id,
            session_status = %row.session_status,
            stage_status = ?row.stage_status,
            stage_pid = ?row.stage_pid,
            tap_name = ?row.tap_name,
            reason,
            "marking stale session as resumable"
        );

        if let Some(tap_name) = row.tap_name.as_deref() {
            if let Err(error) =
                netd_request(&state.config, NetdRequest::TeardownStage { tap_name }).await
            {
                tracing::warn!(
                    ?error,
                    session_id = %row.session_id,
                    tap_name,
                    "failed to tear down stale TAP during startup reconciliation"
                );
            }
        }
        delete_session_disk_after_pause(state, row.session_id).await;

        sqlx::query("UPDATE sessions SET status = 'paused', updated_at = $1 WHERE id = $2")
            .bind(Utc::now())
            .bind(row.session_id)
            .execute(&state.db)
            .await?;
        sqlx::query(
            "UPDATE stages SET status = 'destroyed', stage_pid = NULL WHERE session_id = $1",
        )
        .bind(row.session_id)
        .execute(&state.db)
        .await?;
        sqlx::query(
            "UPDATE interactive_sessions SET status = 'paused', updated_at = $1, closed_at = COALESCE(closed_at, $1) WHERE session_id = $2 AND status = 'running'",
        )
        .bind(Utc::now())
        .bind(row.session_id)
        .execute(&state.db)
        .await?;
        push_event(
            &state.db,
            row.session_id,
            "session",
            &format!(
                "Server startup could not find the Stage VM ({reason}); resume to spawn a fresh VM."
            ),
        )
        .await
        .map_err(|error| anyhow::anyhow!(api_error_message(&error).to_string()))?;
    }

    Ok(())
}

fn stale_stage_reason(row: &StageRuntimeRow, config: &AppConfig) -> Option<String> {
    match row.stage_status.as_deref() {
        None => return Some("missing stage record".to_string()),
        Some("destroyed" | "failed") => {
            return Some(format!(
                "stage is marked {}",
                row.stage_status.as_deref().unwrap_or("unknown")
            ));
        }
        _ => {}
    }

    let Some(pid) = row.stage_pid else {
        return Some("missing Firecracker process id".to_string());
    };
    if firecracker_process_is_live(pid, config) {
        None
    } else {
        Some(format!("Firecracker process {pid} is not running"))
    }
}

fn firecracker_process_is_live(pid: i64, config: &AppConfig) -> bool {
    if pid <= 0 {
        return false;
    }

    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return false;
    }

    let expected = config
        .firecracker_bin
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("firecracker");
    match std::fs::read(proc_dir.join("cmdline")) {
        Ok(cmdline) => {
            let cmdline = String::from_utf8_lossy(&cmdline);
            cmdline.contains(expected) || cmdline.contains("firecracker")
        }
        Err(_) => true,
    }
}

async fn session_timeout_worker(state: AppState) {
    let timeout = ChronoDuration::minutes(state.config.session_timeout_minutes.max(1));
    loop {
        sleep(Duration::from_secs(60)).await;
        let cutoff = Utc::now() - timeout;
        let session_ids = sqlx::query_scalar::<_, Uuid>(
            r#"
            SELECT id
            FROM sessions
            WHERE status = 'active'
              AND updated_at < $1
            "#,
        )
        .bind(cutoff)
        .fetch_all(&state.db)
        .await;

        let session_ids = match session_ids {
            Ok(session_ids) => session_ids,
            Err(error) => {
                tracing::warn!(?error, "failed to scan timed out sessions");
                continue;
            }
        };

        for session_id in session_ids {
            if let Err(error) = dismiss_session(
                &state,
                session_id,
                "Session timed out; stage dismissed",
                "paused",
            )
            .await
            {
                tracing::warn!(?error, %session_id, "failed to dismiss timed out session");
            }
        }
    }
}

async fn connect_stage_tunnel(
    http: &Client,
    shim_url: &str,
    payload: ShimConnectTunnelRequest,
) -> Result<ShimTunnelResponse, ApiError> {
    let url = format!("{}/tunnel/openvpn/connect", shim_url.trim_end_matches('/'));
    tracing::info!(
        shim_url,
        tunnel_display_name = %payload.display_name,
        "requesting stage Shim tunnel connect"
    );
    let response = http
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;

    let status = response.status();
    if !status.is_success() {
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("failed to read response body: {error}"));
        return Err(bad_gateway(&format!(
            "stage Shim rejected tunnel connect: {status}; {body}"
        )));
    }
    tracing::info!(shim_url, %status, "stage Shim tunnel connect accepted");

    response
        .json::<ShimTunnelResponse>()
        .await
        .map_err(|error| bad_gateway(&format!("invalid stage Shim response: {error}")))
}

async fn disconnect_stage_tunnel(http: &Client, shim_url: &str) -> Result<(), ApiError> {
    let url = format!("{}/tunnel/disconnect", shim_url.trim_end_matches('/'));
    let response = http
        .post(url)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;

    if !response.status().is_success() {
        return Err(bad_gateway(&format!(
            "stage Shim rejected tunnel disconnect: {}",
            response.status()
        )));
    }

    Ok(())
}

async fn stage_shim_url(db: &PgPool, session_id: Uuid) -> Result<Option<String>, ApiError> {
    let shim_url = sqlx::query_scalar::<_, Option<String>>(
        "SELECT shim_url FROM stages WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?;

    Ok(shim_url.flatten())
}

async fn stage_pid(db: &PgPool, session_id: Uuid) -> Result<Option<i64>, ApiError> {
    let pid =
        sqlx::query_scalar::<_, Option<i64>>("SELECT stage_pid FROM stages WHERE session_id = $1")
            .bind(session_id)
            .fetch_optional(db)
            .await
            .map_err(internal_error)?;

    Ok(pid.flatten())
}

async fn stage_tap_name(db: &PgPool, session_id: Uuid) -> Result<Option<String>, ApiError> {
    let tap_name = sqlx::query_scalar::<_, Option<String>>(
        "SELECT tap_name FROM stages WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?;

    Ok(tap_name.flatten())
}

async fn wait_for_shim(http: &Client, shim_url: &str) -> Result<(), ApiError> {
    let url = format!("{}/health", shim_url.trim_end_matches('/'));
    let mut last_error = None;
    tracing::info!(shim_url, "waiting for stage Shim health");

    for attempt in 1..=120 {
        match http.get(&url).send().await {
            Ok(response) if response.status().is_success() => {
                tracing::info!(shim_url, attempt, "stage Shim became healthy");
                return Ok(());
            }
            Ok(response) => last_error = Some(format!("status {}", response.status())),
            Err(error) => last_error = Some(error.to_string()),
        }
        if attempt % 20 == 0 {
            tracing::info!(
                shim_url,
                attempt,
                last_error = ?last_error,
                "still waiting for stage Shim"
            );
        }
        sleep(Duration::from_millis(500)).await;
    }

    Err(bad_gateway(&format!(
        "stage Shim did not become healthy at {shim_url}: {}",
        last_error.unwrap_or_else(|| "timeout".to_string())
    )))
}

async fn terminate_stage_process(pid: i64) -> Result<(), ApiError> {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .await
        .map_err(|error| {
            bad_gateway(&format!("failed to terminate stage process {pid}: {error}"))
        })?;

    if status.success() {
        Ok(())
    } else {
        Err(bad_gateway(&format!(
            "failed to terminate stage process {pid}: {status}"
        )))
    }
}

async fn run_agent_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    Json(payload): Json<AgentCommandRequest>,
) -> Result<Json<AgentCommandResponse>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    let shim_url = stage_shim_url(&state.db, session_id)
        .await?
        .ok_or_else(|| bad_request("session has no active stage"))?;
    let command_response = run_stage_command(&state, &shim_url, &payload).await?;
    push_event(
        &state.db,
        session_id,
        "agent",
        &format!("Command executed: {}", payload.command),
    )
    .await?;
    touch_session(&state.db, session_id).await?;

    Ok(Json(command_response))
}

async fn run_agent_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    Json(payload): Json<AgentMessageRequest>,
) -> Result<Json<AgentTurnResponse>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    Ok(Json(
        execute_agent_turn(&state, session_id, payload.message, None, None).await?,
    ))
}

async fn execute_agent_turn(
    state: &AppState,
    session_id: Uuid,
    message: String,
    request_id: Option<String>,
    progress_tx: Option<mpsc::UnboundedSender<SessionWsUpdate>>,
) -> Result<AgentTurnResponse, ApiError> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err(bad_request("agent message cannot be empty"));
    }

    let shim_url = stage_shim_url(&state.db, session_id)
        .await?
        .ok_or_else(|| bad_request("session has no active stage"))?;
    tracing::info!(
        %session_id,
        shim_url,
        message_len = message.len(),
        "agent turn requested"
    );
    let session = load_session(&state.db, session_id).await?;
    let events = recent_events(&state.db, session_id, 40).await?;
    let conversation = recent_conversation_messages(&state.db, session_id, 16).await?;
    let interactive_memory =
        recent_interactive_transcript_memory(&state.db, session_id, 8000).await?;
    let mut completed_commands = recent_completed_agent_commands(&events);
    let allow_repeat = operator_requested_command_repeat(&message);

    push_event(
        &state.db,
        session_id,
        "agent",
        &format!("User task: {message}"),
    )
    .await?;
    push_conversation_message(&state.db, session_id, "user", &message).await?;
    touch_session(&state.db, session_id).await?;

    emit_agent_progress(
        &progress_tx,
        request_id.as_deref(),
        "planning",
        "Planning commands with the local model",
        None,
    );
    let plan = plan_agent_turn(
        state,
        &session,
        &events,
        &conversation,
        &interactive_memory,
        &message,
    )
    .await?;
    push_event(
        &state.db,
        session_id,
        "agent",
        &format!("LLM planned {} command(s)", plan.commands.len()),
    )
    .await?;
    emit_agent_progress(
        &progress_tx,
        request_id.as_deref(),
        "planned",
        &format!("LLM planned {} command(s)", plan.commands.len()),
        None,
    );

    let mut executions = Vec::new();
    for planned in plan.commands.iter().take(MAX_AGENT_PLAN_COMMANDS) {
        let normalized_command = normalize_agent_command_for_memory(&planned.command);
        if !allow_repeat && completed_commands.contains(&normalized_command) {
            let reason = "same command already completed recently";
            push_event(
                &state.db,
                session_id,
                "agent",
                &format!("Skipped command: {} ({reason})", planned.command),
            )
            .await?;
            emit_agent_progress(
                &progress_tx,
                request_id.as_deref(),
                "command_skipped",
                &format!("Skipped command: {reason}"),
                Some(AgentProgressCommand {
                    command: planned.command.clone(),
                    purpose: planned.purpose.clone(),
                    status: "skipped",
                    skip_reason: Some(reason.to_string()),
                    result: None,
                }),
            );
            executions.push(AgentCommandExecution {
                command: planned.command.clone(),
                purpose: planned.purpose.clone(),
                skipped: true,
                skip_reason: Some(reason.to_string()),
                result: None,
            });
            continue;
        }

        if let Some(reason) = agent_command_rejection_reason(&planned.command) {
            push_event(
                &state.db,
                session_id,
                "agent",
                &format!("Skipped command: {} ({reason})", planned.command),
            )
            .await?;
            emit_agent_progress(
                &progress_tx,
                request_id.as_deref(),
                "command_skipped",
                &format!("Skipped command: {reason}"),
                Some(AgentProgressCommand {
                    command: planned.command.clone(),
                    purpose: planned.purpose.clone(),
                    status: "skipped",
                    skip_reason: Some(reason.to_string()),
                    result: None,
                }),
            );
            executions.push(AgentCommandExecution {
                command: planned.command.clone(),
                purpose: planned.purpose.clone(),
                skipped: true,
                skip_reason: Some(reason.to_string()),
                result: None,
            });
            continue;
        }

        let command_budget_seconds = agent_command_timeout_seconds(&planned.command);
        let request = AgentCommandRequest {
            command: bounded_agent_shell_command(&planned.command, command_budget_seconds),
            timeout_seconds: Some(command_budget_seconds + 5),
        };
        emit_agent_progress(
            &progress_tx,
            request_id.as_deref(),
            "command_running",
            "Running command inside the Stage",
            Some(AgentProgressCommand {
                command: planned.command.clone(),
                purpose: planned.purpose.clone(),
                status: "running",
                skip_reason: None,
                result: None,
            }),
        );
        let mut result = run_stage_command_for_agent(state, &shim_url, &request).await;
        if result.exit_code == Some(124) && result.stderr.trim().is_empty() {
            result.stderr = format!("command timed out after {command_budget_seconds}s");
        }
        let command_failed = agent_command_result_status(&result) != "completed";
        let status = if command_failed {
            "failed"
        } else {
            "completed"
        };
        let event_message = if command_failed {
            format!("LLM command failed: {}", planned.command)
        } else {
            format!("LLM command executed: {}", planned.command)
        };
        push_event(&state.db, session_id, "agent", &event_message).await?;
        push_event(
            &state.db,
            session_id,
            "agent_observation",
            &format_agent_command_result_event(planned, &result),
        )
        .await?;
        if !command_failed {
            completed_commands.insert(normalized_command);
        }
        emit_agent_progress(
            &progress_tx,
            request_id.as_deref(),
            if command_failed {
                "command_failed"
            } else {
                "command_completed"
            },
            if command_failed {
                "Command failed or timed out"
            } else {
                "Command completed"
            },
            Some(AgentProgressCommand {
                command: planned.command.clone(),
                purpose: planned.purpose.clone(),
                status,
                skip_reason: None,
                result: Some(result.clone()),
            }),
        );
        executions.push(AgentCommandExecution {
            command: planned.command.clone(),
            purpose: planned.purpose.clone(),
            skipped: false,
            skip_reason: None,
            result: Some(result),
        });
    }

    let answer = match finalize_agent_turn_answer(
        state,
        &session,
        &events,
        &conversation,
        &interactive_memory,
        &message,
        &plan.answer,
        &executions,
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(
                %session_id,
                error = %api_error_message(&error),
                "failed to finalize agent answer; using command-output fallback"
            );
            fallback_agent_turn_answer(&plan.answer, &executions)
        }
    };
    push_event(
        &state.db,
        session_id,
        "agent",
        &format!("Agent response: {}", truncate_chars(&answer, 1000)),
    )
    .await?;
    push_conversation_message(&state.db, session_id, "assistant", &answer).await?;

    Ok(AgentTurnResponse {
        answer,
        commands: executions,
    })
}

fn emit_agent_progress(
    progress_tx: &Option<mpsc::UnboundedSender<SessionWsUpdate>>,
    request_id: Option<&str>,
    phase: &'static str,
    message: &str,
    command: Option<AgentProgressCommand>,
) {
    let (Some(progress_tx), Some(request_id)) = (progress_tx, request_id) else {
        return;
    };

    let _ = progress_tx.send(SessionWsUpdate::Progress(SessionAgentProgress {
        kind: "agent_progress",
        request_id: request_id.to_string(),
        phase,
        message: message.to_string(),
        command,
        server_time: Utc::now(),
    }));
}

async fn run_stage_command(
    state: &AppState,
    shim_url: &str,
    payload: &AgentCommandRequest,
) -> Result<AgentCommandResponse, ApiError> {
    let url = format!("{}/mcp/shell", shim_url.trim_end_matches('/'));
    tracing::info!(
        shim_url,
        command = %payload.command,
        timeout_seconds = ?payload.timeout_seconds,
        "sending command to stage Shim"
    );
    let response = state
        .http
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("failed to read response body: {error}"));
        return Err(bad_gateway(&format!(
            "stage Shim rejected command: {status}; {body}"
        )));
    }
    tracing::info!(shim_url, command = %payload.command, "stage Shim command accepted");

    response
        .json::<AgentCommandResponse>()
        .await
        .map_err(|error| bad_gateway(&format!("invalid stage Shim response: {error}")))
}

async fn run_stage_command_for_agent(
    state: &AppState,
    shim_url: &str,
    payload: &AgentCommandRequest,
) -> AgentCommandResponse {
    match run_stage_command(state, shim_url, payload).await {
        Ok(response) => response,
        Err(error) => AgentCommandResponse {
            accepted: false,
            exit_code: None,
            stdout: String::new(),
            stderr: api_error_message(&error).to_string(),
        },
    }
}

fn agent_command_timeout_seconds(command: &str) -> u64 {
    let normalized = command.to_ascii_lowercase();
    if normalized.contains("nmap")
        || normalized.contains("rustscan")
        || normalized.contains("masscan")
    {
        90
    } else if normalized.contains("curl")
        || normalized.contains("wget")
        || normalized.contains("openssl s_client")
    {
        30
    } else {
        45
    }
}

fn bounded_agent_shell_command(command: &str, timeout_seconds: u64) -> String {
    let trimmed = command.trim();
    if trimmed.starts_with("timeout ") || trimmed.starts_with("gtimeout ") {
        return trimmed.to_string();
    }

    format!(
        "timeout --kill-after=2s {timeout_seconds}s sh -lc {}",
        shell_single_quote(trimmed)
    )
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn normalize_agent_command_for_memory(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn operator_requested_command_repeat(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    [
        "again",
        "rerun",
        "re-run",
        "repeat",
        "retry",
        "refresh",
        "run it again",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

fn recent_completed_agent_commands(events: &[SessionEvent]) -> HashSet<String> {
    let mut commands = HashSet::new();
    for event in events {
        if event.kind == "agent_observation" {
            if !event
                .message
                .lines()
                .any(|line| line.trim() == "status: completed")
            {
                continue;
            }
            if let Some(command) = event
                .message
                .lines()
                .find_map(|line| line.strip_prefix("command: "))
            {
                commands.insert(normalize_agent_command_for_memory(command));
            }
            continue;
        }

        if event.kind == "agent" {
            if let Some(command) = event.message.strip_prefix("LLM command executed: ") {
                commands.insert(normalize_agent_command_for_memory(command));
            }
        }
    }
    commands
}

fn agent_command_result_status(result: &AgentCommandResponse) -> &'static str {
    if result.accepted && result.exit_code == Some(0) {
        "completed"
    } else if result.exit_code == Some(124) {
        "timed_out"
    } else {
        "failed"
    }
}

fn format_agent_command_result_event(
    planned: &AgentPlannedCommand,
    result: &AgentCommandResponse,
) -> String {
    let stdout = summarize_agent_stdio(&result.stdout, AGENT_MEMORY_STREAM_LIMIT);
    let stderr = summarize_agent_stdio(&result.stderr, AGENT_MEMORY_STREAM_LIMIT);
    let message = format!(
        "Command observation\ncommand: {}\npurpose: {}\nstatus: {}\naccepted: {}\nexit_code: {}\nstdout:\n{}\nstderr:\n{}",
        planned.command,
        planned.purpose,
        agent_command_result_status(result),
        result.accepted,
        result
            .exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "null".to_string()),
        stdout,
        stderr
    );
    truncate_chars(&message, AGENT_MEMORY_EVENT_LIMIT)
}

fn summarize_agent_stdio(output: &str, max_chars: usize) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        "(empty)".to_string()
    } else {
        truncate_middle_chars(trimmed, max_chars)
    }
}

fn truncate_middle_chars(value: &str, max_chars: usize) -> String {
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_string();
    }
    if max_chars < 32 {
        return truncate_chars(value, max_chars);
    }

    let head_len = max_chars / 2;
    let tail_len = max_chars - head_len;
    let head = value.chars().take(head_len).collect::<String>();
    let tail = value
        .chars()
        .rev()
        .take(tail_len)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    format!("{head}\n... truncated ...\n{tail}")
}

async fn finalize_agent_turn_answer(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
    plan_answer: &str,
    executions: &[AgentCommandExecution],
) -> Result<String, ApiError> {
    if executions.is_empty() {
        return Ok(plan_answer.trim().to_string());
    }

    match state.config.llm_provider {
        LlmProvider::Mock => Ok(fallback_agent_turn_answer(plan_answer, executions)),
        LlmProvider::Command => {
            command_llm_answer(
                state,
                session,
                events,
                conversation,
                interactive_memory,
                message,
                plan_answer,
                executions,
            )
            .await
        }
        LlmProvider::OpenAiCompatible => {
            openai_compatible_answer(
                state,
                session,
                events,
                conversation,
                interactive_memory,
                message,
                plan_answer,
                executions,
            )
            .await
        }
    }
}

async fn openai_compatible_answer(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
    plan_answer: &str,
    executions: &[AgentCommandExecution],
) -> Result<String, ApiError> {
    let url = format!(
        "{}/chat/completions",
        state.config.llm_base_url.trim_end_matches('/')
    );
    let request = OpenAiChatRequest {
        model: state.config.llm_model.clone(),
        temperature: state.config.llm_temperature,
        max_tokens: state.config.llm_max_tokens.min(512),
        messages: vec![
            OpenAiChatMessage {
                role: "system",
                content: agent_answer_system_prompt(),
            },
            OpenAiChatMessage {
                role: "user",
                content: agent_answer_user_prompt(
                    session,
                    events,
                    conversation,
                    interactive_memory,
                    message,
                    plan_answer,
                    executions,
                ),
            },
        ],
    };
    tracing::info!(
        session_id = %session.id,
        model = %request.model,
        max_tokens = request.max_tokens,
        "requesting LLM provider final answer"
    );

    let mut builder = state.http.post(url).json(&request);
    if let Some(api_key) = &state.config.llm_api_key {
        builder = builder.bearer_auth(api_key);
    }
    let response = builder
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach LLM provider: {error}")))?;

    if !response.status().is_success() {
        return Err(bad_gateway(&format!(
            "LLM provider rejected final answer request: {}",
            response.status()
        )));
    }

    let response = response
        .json::<OpenAiChatResponse>()
        .await
        .map_err(|error| bad_gateway(&format!("invalid LLM provider response: {error}")))?;
    let content = response
        .choices
        .first()
        .map(|choice| choice.message.content.trim())
        .ok_or_else(|| bad_gateway("LLM provider returned no final answer choices"))?;
    let finish_reason = response
        .choices
        .first()
        .and_then(|choice| choice.finish_reason.as_deref())
        .unwrap_or("unknown");
    tracing::info!(
        session_id = %session.id,
        finish_reason,
        response_chars = content.chars().count(),
        response_preview = %truncate_chars(content, 500),
        "received LLM provider final answer"
    );
    parse_llm_answer(content)
}

async fn command_llm_answer(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
    plan_answer: &str,
    executions: &[AgentCommandExecution],
) -> Result<String, ApiError> {
    let command = state.config.llm_command.as_ref().ok_or_else(|| {
        bad_gateway("AEGIS_LLM_COMMAND is required when AEGIS_LLM_PROVIDER=command")
    })?;
    tracing::info!(command, session_id = %session.id, "finalizing agent answer via LLM command");
    let request = CommandLlmRequest {
        model_path: state.config.model_path.display().to_string(),
        model: state.config.llm_model.clone(),
        system: agent_answer_system_prompt(),
        user: agent_answer_user_prompt(
            session,
            events,
            conversation,
            interactive_memory,
            message,
            plan_answer,
            executions,
        ),
    };
    let request = serde_json::to_vec(&request)
        .map_err(|error| bad_gateway(&format!("failed to encode LLM command request: {error}")))?;

    let mut child = Command::new(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| bad_gateway(&format!("failed to spawn LLM command {command}: {error}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&request).await.map_err(|error| {
            bad_gateway(&format!("failed to write LLM command request: {error}"))
        })?;
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|error| bad_gateway(&format!("failed to wait for LLM command: {error}")))?;
    if !output.status.success() {
        tracing::warn!(
            command,
            status = %output.status,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "LLM command failed while finalizing answer"
        );
        return Err(bad_gateway(&format!(
            "LLM command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    let content = String::from_utf8(output.stdout)
        .map_err(|error| bad_gateway(&format!("LLM command returned non-UTF8 output: {error}")))?;
    parse_llm_answer(&content)
}

fn fallback_agent_turn_answer(plan_answer: &str, executions: &[AgentCommandExecution]) -> String {
    let executed = executions
        .iter()
        .filter(|execution| !execution.skipped)
        .count();
    let failed = executions
        .iter()
        .filter(|execution| {
            execution
                .result
                .as_ref()
                .map(|result| agent_command_result_status(result) != "completed")
                .unwrap_or(false)
        })
        .count();
    let skipped = executions
        .iter()
        .filter(|execution| execution.skipped)
        .count();

    let mut answer = plan_answer.trim().to_string();
    if answer.is_empty() {
        answer = "I ran the requested assessment step.".to_string();
    }
    answer.push_str(&format!(
        "\n\nObserved {executed} executed command(s), {failed} failed command(s), and {skipped} skipped command(s). The command output is attached below."
    ));
    answer
}

fn agent_turn_observations(executions: &[AgentCommandExecution], max_chars: usize) -> String {
    let mut observations = String::new();
    for execution in executions {
        observations.push_str("---\n");
        observations.push_str(&format!("command: {}\n", execution.command));
        observations.push_str(&format!("purpose: {}\n", execution.purpose));
        if execution.skipped {
            observations.push_str("status: skipped\n");
            observations.push_str(&format!(
                "skip_reason: {}\n",
                execution.skip_reason.as_deref().unwrap_or("unknown")
            ));
            continue;
        }

        if let Some(result) = &execution.result {
            observations.push_str(&format!(
                "status: {}\n",
                agent_command_result_status(result)
            ));
            observations.push_str(&format!("accepted: {}\n", result.accepted));
            observations.push_str(&format!(
                "exit_code: {}\n",
                result
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "null".to_string())
            ));
            observations.push_str("stdout:\n");
            observations.push_str(&summarize_agent_stdio(
                &result.stdout,
                AGENT_MEMORY_STREAM_LIMIT,
            ));
            observations.push('\n');
            observations.push_str("stderr:\n");
            observations.push_str(&summarize_agent_stdio(
                &result.stderr,
                AGENT_MEMORY_STREAM_LIMIT,
            ));
            observations.push('\n');
        }
    }
    truncate_chars(&observations, max_chars)
}

fn agent_answer_system_prompt() -> String {
    r#"You are Project Aegis, a cybersecurity assessment agent. You are provided with a headless Kali Linux box, and all of its commands are available to you.

Rules:
- Write the final operator-facing response for this turn using only the provided command observations.
- Be concise and factual.
- Mention command failures or timeouts when they affect confidence.
- Do not invent findings that are not supported by command output.
- Do not request more shell access in this answer.
- Return ONLY compact JSON with this schema:
  {"answer":"short final response"}
- Do not wrap the JSON in Markdown fences or explanatory prose.
"#
        .to_string()
}

fn agent_recent_event_memory(events: &[SessionEvent], max_chars: usize) -> String {
    let lines = events
        .iter()
        .map(|event| format!("{}: {} - {}", event.created_at, event.kind, event.message))
        .collect::<Vec<_>>()
        .join("\n");
    if lines.trim().is_empty() {
        "(empty)".to_string()
    } else {
        truncate_chars(&lines, max_chars)
    }
}

fn nonempty_memory(memory: &str) -> &str {
    if memory.trim().is_empty() {
        "(empty)"
    } else {
        memory
    }
}

fn agent_answer_user_prompt(
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
    plan_answer: &str,
    executions: &[AgentCommandExecution],
) -> String {
    format!(
        "Session: {} ({})\ninitial_target_ip={}\nOperator task:\n{}\nRecent conversation before this turn:\n{}\nInitial model plan summary:\n{}\nRecent one-shot command memory before this turn:\n{}\nRecent interactive terminal memory before this turn:\n{}\nThis turn observations:\n{}",
        session.name,
        session.status,
        session.target_ip.as_deref().unwrap_or("not_set"),
        message,
        conversation_transcript(conversation, 4000),
        plan_answer,
        agent_recent_event_memory(events, 4000),
        nonempty_memory(interactive_memory),
        agent_turn_observations(executions, AGENT_FINAL_OBSERVATION_LIMIT)
    )
}

async fn plan_agent_turn(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
) -> Result<LlmPlan, ApiError> {
    match state.config.llm_provider {
        LlmProvider::Mock => Ok(mock_llm_plan(message)),
        LlmProvider::Command => {
            command_llm_plan(
                state,
                session,
                events,
                conversation,
                interactive_memory,
                message,
            )
            .await
        }
        LlmProvider::OpenAiCompatible => {
            openai_compatible_plan(
                state,
                session,
                events,
                conversation,
                interactive_memory,
                message,
            )
            .await
        }
    }
}

fn mock_llm_plan(message: &str) -> LlmPlan {
    LlmPlan {
        answer: format!(
            "I will collect stage and tunnel context first, then use that evidence to answer: {message}"
        ),
        commands: vec![
            AgentPlannedCommand {
                command: "id && hostname && date -Is".to_string(),
                purpose: "Identify the execution context inside the Stage".to_string(),
            },
            AgentPlannedCommand {
                command: "ip addr show && ip route show".to_string(),
                purpose: "Verify stage networking and VPN route state".to_string(),
            },
            AgentPlannedCommand {
                command: "test -d /etc/openvpn && ls -la /etc/openvpn || true".to_string(),
                purpose: "Inspect OpenVPN configuration presence inside the Stage".to_string(),
            },
        ],
    }
}

async fn openai_compatible_plan(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
) -> Result<LlmPlan, ApiError> {
    let url = format!(
        "{}/chat/completions",
        state.config.llm_base_url.trim_end_matches('/')
    );
    let request = OpenAiChatRequest {
        model: state.config.llm_model.clone(),
        temperature: state.config.llm_temperature,
        max_tokens: state.config.llm_max_tokens,
        messages: agent_chat_messages(session, events, conversation, interactive_memory, message),
    };
    tracing::info!(
        session_id = %session.id,
        model = %request.model,
        temperature = request.temperature,
        max_tokens = request.max_tokens,
        "requesting LLM provider plan"
    );

    let mut builder = state.http.post(url).json(&request);
    if let Some(api_key) = &state.config.llm_api_key {
        builder = builder.bearer_auth(api_key);
    }
    let response = builder
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach LLM provider: {error}")))?;

    if !response.status().is_success() {
        return Err(bad_gateway(&format!(
            "LLM provider rejected request: {}",
            response.status()
        )));
    }

    let response = response
        .json::<OpenAiChatResponse>()
        .await
        .map_err(|error| bad_gateway(&format!("invalid LLM provider response: {error}")))?;
    let content = response
        .choices
        .first()
        .map(|choice| choice.message.content.trim())
        .ok_or_else(|| bad_gateway("LLM provider returned no choices"))?;
    let finish_reason = response
        .choices
        .first()
        .and_then(|choice| choice.finish_reason.as_deref())
        .unwrap_or("unknown");
    tracing::info!(
        session_id = %session.id,
        finish_reason,
        response_chars = content.chars().count(),
        response_preview = %truncate_chars(content, 500),
        "received LLM provider response"
    );
    parse_llm_plan(content)
}

async fn command_llm_plan(
    state: &AppState,
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
) -> Result<LlmPlan, ApiError> {
    let command = state.config.llm_command.as_ref().ok_or_else(|| {
        bad_gateway("AEGIS_LLM_COMMAND is required when AEGIS_LLM_PROVIDER=command")
    })?;
    tracing::info!(command, session_id = %session.id, "planning agent turn via LLM command");
    let request = CommandLlmRequest {
        model_path: state.config.model_path.display().to_string(),
        model: state.config.llm_model.clone(),
        system: agent_system_prompt(),
        user: agent_user_prompt(session, events, conversation, interactive_memory, message),
    };
    let request = serde_json::to_vec(&request)
        .map_err(|error| bad_gateway(&format!("failed to encode LLM command request: {error}")))?;

    let mut child = Command::new(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| bad_gateway(&format!("failed to spawn LLM command {command}: {error}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&request).await.map_err(|error| {
            bad_gateway(&format!("failed to write LLM command request: {error}"))
        })?;
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|error| bad_gateway(&format!("failed to wait for LLM command: {error}")))?;
    if !output.status.success() {
        tracing::warn!(
            command,
            status = %output.status,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "LLM command failed"
        );
        return Err(bad_gateway(&format!(
            "LLM command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    tracing::info!(
        command,
        stdout_bytes = output.stdout.len(),
        "LLM command completed"
    );

    let content = String::from_utf8(output.stdout)
        .map_err(|error| bad_gateway(&format!("LLM command returned non-UTF8 output: {error}")))?;
    parse_llm_plan(&content)
}

fn parse_llm_plan(content: &str) -> Result<LlmPlan, ApiError> {
    let trimmed = content.trim();
    if let Ok(plan) = serde_json::from_str::<LlmPlan>(trimmed) {
        return Ok(normalize_llm_plan(plan));
    }

    for fenced in markdown_code_fence_bodies(trimmed) {
        if let Ok(plan) = serde_json::from_str::<LlmPlan>(fenced) {
            return Ok(normalize_llm_plan(plan));
        }
        for candidate in json_object_candidates(fenced) {
            if let Ok(plan) = serde_json::from_str::<LlmPlan>(candidate) {
                return Ok(normalize_llm_plan(plan));
            }
        }
    }

    for candidate in json_object_candidates(trimmed) {
        if let Ok(plan) = serde_json::from_str::<LlmPlan>(candidate) {
            return Ok(normalize_llm_plan(plan));
        }
    }

    tracing::warn!(
        response_preview = %truncate_chars(trimmed, 800),
        "LLM response was not valid agent JSON; returning a no-command fallback"
    );

    Ok(LlmPlan {
        answer: if trimmed.is_empty() {
            "The model returned an empty response. No commands were executed.".to_string()
        } else {
            truncate_chars(trimmed, 4000)
        },
        commands: Vec::new(),
    })
}

fn parse_llm_answer(content: &str) -> Result<String, ApiError> {
    let trimmed = content.trim();
    if let Ok(answer) = serde_json::from_str::<LlmAnswer>(trimmed) {
        return Ok(normalize_llm_answer(answer));
    }
    if let Ok(plan) = serde_json::from_str::<LlmPlan>(trimmed) {
        return Ok(normalize_llm_answer(LlmAnswer {
            answer: plan.answer,
        }));
    }

    for fenced in markdown_code_fence_bodies(trimmed) {
        if let Ok(answer) = serde_json::from_str::<LlmAnswer>(fenced) {
            return Ok(normalize_llm_answer(answer));
        }
        if let Ok(plan) = serde_json::from_str::<LlmPlan>(fenced) {
            return Ok(normalize_llm_answer(LlmAnswer {
                answer: plan.answer,
            }));
        }
        for candidate in json_object_candidates(fenced) {
            if let Ok(answer) = serde_json::from_str::<LlmAnswer>(candidate) {
                return Ok(normalize_llm_answer(answer));
            }
            if let Ok(plan) = serde_json::from_str::<LlmPlan>(candidate) {
                return Ok(normalize_llm_answer(LlmAnswer {
                    answer: plan.answer,
                }));
            }
        }
    }

    for candidate in json_object_candidates(trimmed) {
        if let Ok(answer) = serde_json::from_str::<LlmAnswer>(candidate) {
            return Ok(normalize_llm_answer(answer));
        }
        if let Ok(plan) = serde_json::from_str::<LlmPlan>(candidate) {
            return Ok(normalize_llm_answer(LlmAnswer {
                answer: plan.answer,
            }));
        }
    }

    tracing::warn!(
        response_preview = %truncate_chars(trimmed, 800),
        "LLM final answer was not valid answer JSON; using raw text"
    );
    if trimmed.is_empty() {
        Ok("The model returned an empty final answer.".to_string())
    } else {
        Ok(truncate_chars(trimmed, 4000))
    }
}

fn normalize_llm_answer(mut answer: LlmAnswer) -> String {
    answer.answer = answer.answer.trim().to_string();
    if answer.answer.is_empty() {
        "The model returned an empty final answer.".to_string()
    } else {
        truncate_chars(&answer.answer, 4000)
    }
}

fn normalize_llm_plan(mut plan: LlmPlan) -> LlmPlan {
    plan.answer = plan.answer.trim().to_string();
    if plan.answer.is_empty() {
        plan.answer = "The model returned an empty answer. No commands were executed.".to_string();
    }
    plan.commands = plan
        .commands
        .into_iter()
        .filter_map(|mut command| {
            command.command = command.command.trim().to_string();
            command.purpose = command.purpose.trim().to_string();
            if command.command.is_empty() {
                None
            } else {
                if command.purpose.is_empty() {
                    command.purpose = "Run model-planned command".to_string();
                }
                Some(command)
            }
        })
        .collect();
    if plan.commands.len() > MAX_AGENT_PLAN_COMMANDS {
        tracing::warn!(
            command_count = plan.commands.len(),
            max_commands = MAX_AGENT_PLAN_COMMANDS,
            "LLM planned too many commands; truncating plan"
        );
        plan.commands.truncate(MAX_AGENT_PLAN_COMMANDS);
    }
    plan
}

fn markdown_code_fence_bodies(input: &str) -> Vec<&str> {
    let mut bodies = Vec::new();
    let mut remaining = input;

    while let Some(start) = remaining.find("```") {
        let after_open = &remaining[start + 3..];
        let Some(first_newline) = after_open.find('\n') else {
            break;
        };
        let body_and_rest = &after_open[first_newline + 1..];
        let Some(end) = body_and_rest.find("```") else {
            break;
        };

        bodies.push(body_and_rest[..end].trim());
        remaining = &body_and_rest[end + 3..];
    }

    bodies
}

fn json_object_candidates(input: &str) -> Vec<&str> {
    let mut candidates = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (index, character) in input.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            match character {
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }

        match character {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(start_index) = start.take() {
                        candidates.push(&input[start_index..index + character.len_utf8()]);
                    }
                }
            }
            _ => {}
        }
    }

    candidates
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut truncated = value.chars().take(max_chars).collect::<String>();
    if value.chars().count() > max_chars {
        truncated.push_str("...");
    }
    truncated
}

fn agent_system_prompt() -> String {
    r#"You are Project Aegis, a cybersecurity assessment agent. You are provided with a headless Kali Linux box, and all of its commands are available to you.

Rules:
- Only assess systems reachable through the customer-provided OpenVPN tunnel.
- Do not target public internet systems, cloud metadata services, or infrastructure outside the provided tunnel.
- Prefer read-only discovery and verification commands.
- Do not run destructive commands, persistence, credential theft, denial-of-service, exploit deployment, or data exfiltration.
- Use shell commands only when needed to inspect the workspace, tunnel, or in-scope customer network.
- Treat Recent events as memory. If command observations are present, use their stdout/stderr to decide the next step.
- Treat Recent interactive terminal transcript as operator-provided tool memory. Use it when answering follow-up questions or planning the next bounded command.
- Do not repeat a successful command from Recent events unless the operator explicitly asks for a rerun.
- Every network command must be bounded. Use curl with --connect-timeout 5 --max-time 15, wget with --timeout=15 --tries=1, ping with -c 3 -W 2, and nmap with --host-timeout 60s --max-retries 1.
- Avoid commands that can wait forever for a service response.
- Return at most 3 commands.
- Keep every command under 180 characters.
- Do not repeat a shell option or flag in the same command.
- For an initial target IP, use that literal IP. Do not invent hostnames or public targets.
- Use simple discovery commands. Preferred forms are: ip route; ip addr show; ping -c 3 -W 2 TARGET; curl --connect-timeout 5 --max-time 15 -I http://TARGET; nmap -Pn -sV --host-timeout 60s --max-retries 1 -p 1-1000 TARGET.
- Return ONLY compact JSON with this schema:
  {"answer":"short operator-facing summary","commands":[{"command":"shell command","purpose":"why this command is needed"}]}
- Do not wrap the JSON in Markdown fences or explanatory prose.
"#
        .to_string()
}

fn agent_chat_messages(
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
) -> Vec<OpenAiChatMessage> {
    let mut messages = vec![
        OpenAiChatMessage {
            role: "system",
            content: agent_system_prompt(),
        },
        OpenAiChatMessage {
            role: "user",
            content: agent_context_prompt(session, events, interactive_memory),
        },
    ];

    for item in conversation
        .iter()
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        messages.push(OpenAiChatMessage {
            role: conversation_role_for_llm(&item.role),
            content: truncate_chars(&item.content, 2000),
        });
    }

    messages.push(OpenAiChatMessage {
        role: "user",
        content: format!(
            "Operator task:\n{message}\n\nReturn the next bounded command plan as JSON."
        ),
    });
    messages
}

fn conversation_role_for_llm(role: &str) -> &'static str {
    match role {
        "assistant" => "assistant",
        "system" => "user",
        _ => "user",
    }
}

fn conversation_transcript(conversation: &[ConversationMessage], max_chars: usize) -> String {
    let transcript = conversation
        .iter()
        .map(|message| {
            format!(
                "{} {}: {}",
                message.created_at, message.role, message.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if transcript.trim().is_empty() {
        "(empty)".to_string()
    } else {
        truncate_chars(&transcript, max_chars)
    }
}

fn agent_user_prompt(
    session: &Session,
    events: &[SessionEvent],
    conversation: &[ConversationMessage],
    interactive_memory: &str,
    message: &str,
) -> String {
    format!(
        "{}\nRecent conversation:\n{}\n\nOperator task:\n{message}",
        agent_context_prompt(session, events, interactive_memory),
        conversation_transcript(conversation, 5000)
    )
}

fn agent_context_prompt(
    session: &Session,
    events: &[SessionEvent],
    interactive_memory: &str,
) -> String {
    let stage = session
        .stage
        .as_ref()
        .map(|stage| {
            format!(
                "stage_status={}, shim_url={:?}, guest_ip={:?}, tap={:?}",
                stage.status, stage.shim_url, stage.guest_ip, stage.tap_name
            )
        })
        .unwrap_or_else(|| "stage_status=not_provisioned".to_string());
    let tunnel = session
        .tunnel
        .as_ref()
        .map(|tunnel| format!("tunnel_status={}, kind={}", tunnel.status, tunnel.kind))
        .unwrap_or_else(|| "tunnel_status=not_uploaded".to_string());
    let event_lines = events
        .iter()
        .map(|event| format!("{}: {} - {}", event.created_at, event.kind, event.message))
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        "Session: {} ({})\ninitial_target_ip={}\n{stage}\n{tunnel}\nRecent events, including one-shot command observations from previous turns:\n{event_lines}\nRecent interactive terminal transcript:\n{}",
        session.name,
        session.status,
        session.target_ip.as_deref().unwrap_or("not_set"),
        nonempty_memory(interactive_memory)
    )
}

fn agent_command_rejection_reason(command: &str) -> Option<&'static str> {
    if command.chars().count() > 240 {
        return Some("model-planned command was too long");
    }
    if has_repeated_shell_option(command) {
        return Some("model-planned command repeated a shell option");
    }

    let normalized = command.to_ascii_lowercase();
    let blocked = [
        "rm -rf",
        "mkfs",
        "dd if=",
        ":(){",
        "shutdown",
        "reboot",
        "halt",
        "poweroff",
        "useradd",
        "adduser",
        "passwd",
        "chmod 777",
        "nc -l",
        "netcat -l",
        "curl 169.254.169.254",
        "wget 169.254.169.254",
    ];
    if blocked.iter().any(|needle| normalized.contains(needle)) {
        Some("blocked by orchestrator agent policy")
    } else {
        None
    }
}

fn has_repeated_shell_option(command: &str) -> bool {
    let mut seen = HashMap::<String, usize>::new();
    for token in command.split_whitespace() {
        let trimmed = token
            .trim_matches(|character| matches!(character, '"' | '\'' | ',' | ';'))
            .trim();
        let option = trimmed
            .split_once('=')
            .map(|(option, _)| option)
            .unwrap_or(trimmed);
        if !option.starts_with('-') || option == "-" || option == "--" {
            continue;
        }

        let count = seen.entry(option.to_string()).or_default();
        *count += 1;
        if (option.len() >= 4 && *count > 1) || *count > 2 {
            return true;
        }
    }

    false
}

fn validate_target_ip(value: &str) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(bad_request("target IP address is required"));
    }
    if trimmed.parse::<std::net::IpAddr>().is_err() {
        return Err(bad_request("target IP address is invalid"));
    }

    Ok(trimmed.to_string())
}

async fn list_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Vec<SessionEvent>>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    let events = sqlx::query_as::<_, SessionEvent>(
        r#"
        SELECT id, session_id, kind, message, created_at
        FROM session_events
        WHERE session_id = $1
        ORDER BY created_at ASC
        "#,
    )
    .bind(session_id)
    .fetch_all(&state.db)
    .await
    .map_err(internal_error)?;

    Ok(Json(events))
}

async fn list_conversation_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Vec<ConversationMessage>>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    let messages = conversation_messages(&state.db, session_id).await?;

    Ok(Json(messages))
}

async fn list_interactive_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Vec<InteractiveSession>>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;

    Ok(Json(
        load_interactive_sessions(&state.db, session_id).await?,
    ))
}

async fn start_interactive_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    Json(payload): Json<InteractiveStartRequest>,
) -> Result<(StatusCode, Json<InteractiveSession>), ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    let terminal = create_interactive_terminal(&state, session_id, payload).await?;

    Ok((StatusCode::CREATED, Json(terminal)))
}

async fn send_interactive_input(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((session_id, terminal_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<InteractiveInputRequest>,
) -> Result<StatusCode, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    send_interactive_input_to_terminal(&state, session_id, terminal_id, &payload.data).await?;

    Ok(StatusCode::NO_CONTENT)
}

async fn stop_interactive_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((session_id, terminal_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<InteractiveSession>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    let terminal = stop_interactive_terminal(&state, session_id, terminal_id, "stopped").await?;

    Ok(Json(terminal))
}

async fn list_interactive_transcript(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((session_id, terminal_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<InteractiveTranscriptQuery>,
) -> Result<Json<Vec<InteractiveTranscriptChunk>>, ApiError> {
    let user = current_user(&state.db, &headers).await?;
    ensure_session_access(&state.db, &user, session_id).await?;
    ensure_interactive_session_belongs_to_session(&state.db, session_id, terminal_id).await?;
    let chunks = interactive_transcript_after(
        &state.db,
        terminal_id,
        query.after_cursor.unwrap_or(0),
        1000,
    )
    .await?;

    Ok(Json(chunks))
}

async fn session_ws(
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
    Query(auth): Query<WsAuth>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let user = current_user_from_token(&state.db, &auth.token).await?;
    ensure_session_access(&state.db, &user, session_id).await?;

    Ok(ws
        .on_upgrade(move |socket| session_ws_loop(socket, state, session_id))
        .into_response())
}

async fn session_ws_loop(mut socket: WebSocket, state: AppState, session_id: Uuid) {
    tracing::info!(%session_id, "session websocket connected");
    let (agent_tx, mut agent_rx) = mpsc::unbounded_channel::<SessionWsUpdate>();
    let mut snapshot_tick = tokio::time::interval(Duration::from_secs(1));
    snapshot_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = snapshot_tick.tick() => {
                match session_ws_snapshot(&state, session_id).await {
                    Ok(snapshot) => {
                        if !send_ws_payload(&mut socket, &snapshot, session_id, "snapshot").await {
                            break;
                        }
                    }
                    Err(error) => {
                        let payload = serde_json::json!({
                            "kind": "error",
                            "error": api_error_message(&error),
                            "server_time": Utc::now(),
                        });
                        let _ = send_ws_payload(&mut socket, &payload, session_id, "error").await;
                        break;
                    }
                }
            }
            Some(update) = agent_rx.recv() => {
                match update {
                    SessionWsUpdate::Progress(payload) => {
                        if !send_ws_payload(&mut socket, &payload, session_id, "agent_progress").await {
                            break;
                        }
                    }
                    SessionWsUpdate::Finished { request_id, result } => {
                        match result {
                            Ok(result) => {
                                let payload = SessionAgentResult {
                                    kind: "agent_result",
                                    request_id,
                                    result,
                                    server_time: Utc::now(),
                                };
                                if !send_ws_payload(&mut socket, &payload, session_id, "agent_result").await {
                                    break;
                                }
                            }
                            Err(error) => {
                                let payload = SessionAgentError {
                                    kind: "agent_error",
                                    request_id,
                                    error,
                                    server_time: Utc::now(),
                                };
                                if !send_ws_payload(&mut socket, &payload, session_id, "agent_error").await {
                                    break;
                                }
                            }
                        }
                    }
                    SessionWsUpdate::InteractiveOutput(payload) => {
                        if !send_ws_payload(&mut socket, &payload, session_id, "interactive_output").await {
                            break;
                        }
                    }
                    SessionWsUpdate::InteractiveStopped(payload) => {
                        if !send_ws_payload(&mut socket, &payload, session_id, "interactive_stopped").await {
                            break;
                        }
                    }
                    SessionWsUpdate::InteractiveError(payload) => {
                        if !send_ws_payload(&mut socket, &payload, session_id, "interactive_error").await {
                            break;
                        }
                    }
                }
            }
            message = socket.next() => {
                match message {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Text(text))) => {
                        if !handle_session_ws_client_message(
                            &mut socket,
                            &state,
                            session_id,
                            &agent_tx,
                            text.as_str(),
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        match String::from_utf8(bytes.to_vec()) {
                            Ok(text) => {
                                if !handle_session_ws_client_message(
                                    &mut socket,
                                    &state,
                                    session_id,
                                    &agent_tx,
                                    &text,
                                )
                                .await
                                {
                                    break;
                                }
                            }
                            Err(_) => {
                                let payload = serde_json::json!({
                                    "kind": "error",
                                    "error": "websocket message must be UTF-8 JSON",
                                    "server_time": Utc::now(),
                                });
                                if !send_ws_payload(&mut socket, &payload, session_id, "error").await {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Err(error)) => {
                        tracing::warn!(?error, %session_id, "session websocket read failed");
                        break;
                    }
                }
            }
        }
    }

    tracing::info!(%session_id, "session websocket disconnected");
}

async fn session_ws_snapshot(
    state: &AppState,
    session_id: Uuid,
) -> Result<SessionRealtimeSnapshot, ApiError> {
    let session = load_session(&state.db, session_id).await?;
    let events = recent_events(&state.db, session_id, 100).await?;
    let messages = conversation_messages(&state.db, session_id).await?;
    let interactive_sessions = load_interactive_sessions(&state.db, session_id).await?;
    Ok(SessionRealtimeSnapshot {
        kind: "snapshot",
        session,
        events,
        messages,
        interactive_sessions,
        server_time: Utc::now(),
    })
}

async fn handle_session_ws_client_message(
    socket: &mut WebSocket,
    state: &AppState,
    session_id: Uuid,
    agent_tx: &mpsc::UnboundedSender<SessionWsUpdate>,
    text: &str,
) -> bool {
    match serde_json::from_str::<SessionWsClientMessage>(text) {
        Ok(SessionWsClientMessage::AgentMessage {
            request_id,
            message,
        }) => {
            tracing::info!(
                %session_id,
                request_id = %request_id,
                message_len = message.len(),
                "agent websocket turn requested"
            );
            let started = SessionAgentStarted {
                kind: "agent_started",
                request_id: request_id.clone(),
                server_time: Utc::now(),
            };
            if !send_ws_payload(socket, &started, session_id, "agent_started").await {
                return false;
            }

            let state = state.clone();
            let agent_tx = agent_tx.clone();
            let progress_tx = Some(agent_tx.clone());
            let progress_request_id = Some(request_id.clone());
            tokio::spawn(async move {
                let result = execute_agent_turn(
                    &state,
                    session_id,
                    message,
                    progress_request_id,
                    progress_tx,
                )
                .await
                .map_err(|error| api_error_message(&error).to_string());
                let _ = agent_tx.send(SessionWsUpdate::Finished { request_id, result });
            });
            true
        }
        Ok(SessionWsClientMessage::InteractiveStart {
            request_id,
            command,
            purpose,
        }) => {
            tracing::info!(
                %session_id,
                request_id = %request_id,
                command = %command,
                "interactive websocket start requested"
            );
            match create_interactive_terminal(
                state,
                session_id,
                InteractiveStartRequest {
                    command,
                    purpose,
                    timeout_seconds: None,
                    idle_timeout_seconds: None,
                },
            )
            .await
            {
                Ok(terminal) => {
                    let payload = SessionInteractiveStarted {
                        kind: "interactive_started",
                        request_id: request_id.clone(),
                        terminal: terminal.clone(),
                        server_time: Utc::now(),
                    };
                    if !send_ws_payload(socket, &payload, session_id, "interactive_started").await {
                        return false;
                    }
                    spawn_interactive_output_poller(
                        state.clone(),
                        session_id,
                        terminal.id,
                        terminal.shim_session_id,
                        0,
                        agent_tx.clone(),
                        request_id,
                    );
                    true
                }
                Err(error) => {
                    let payload = SessionInteractiveError {
                        kind: "interactive_error",
                        request_id,
                        error: api_error_message(&error).to_string(),
                        server_time: Utc::now(),
                    };
                    send_ws_payload(socket, &payload, session_id, "interactive_error").await
                }
            }
        }
        Ok(SessionWsClientMessage::InteractiveAttach {
            request_id,
            terminal_id,
        }) => match load_interactive_session(&state.db, session_id, terminal_id).await {
            Ok(terminal) => {
                let mut cursor = 0;
                match interactive_transcript_after(&state.db, terminal_id, 0, 1000).await {
                    Ok(chunks) => {
                        for chunk in chunks {
                            cursor = cursor.max(chunk.cursor);
                            let payload = SessionInteractiveOutput {
                                kind: "interactive_output",
                                terminal_id,
                                cursor: chunk.cursor,
                                stream: chunk.stream,
                                data: chunk.data,
                                time: chunk.created_at,
                                server_time: Utc::now(),
                            };
                            if !send_ws_payload(socket, &payload, session_id, "interactive_output")
                                .await
                            {
                                return false;
                            }
                        }
                    }
                    Err(error) => {
                        let payload = SessionInteractiveError {
                            kind: "interactive_error",
                            request_id: request_id.clone(),
                            error: api_error_message(&error).to_string(),
                            server_time: Utc::now(),
                        };
                        return send_ws_payload(socket, &payload, session_id, "interactive_error")
                            .await;
                    }
                }
                spawn_interactive_output_poller(
                    state.clone(),
                    session_id,
                    terminal.id,
                    terminal.shim_session_id,
                    cursor,
                    agent_tx.clone(),
                    request_id,
                );
                true
            }
            Err(error) => {
                let payload = SessionInteractiveError {
                    kind: "interactive_error",
                    request_id,
                    error: api_error_message(&error).to_string(),
                    server_time: Utc::now(),
                };
                send_ws_payload(socket, &payload, session_id, "interactive_error").await
            }
        },
        Ok(SessionWsClientMessage::InteractiveInput {
            request_id,
            terminal_id,
            data,
        }) => match send_interactive_input_to_terminal(state, session_id, terminal_id, &data).await
        {
            Ok(()) => true,
            Err(error) => {
                let payload = SessionInteractiveError {
                    kind: "interactive_error",
                    request_id,
                    error: api_error_message(&error).to_string(),
                    server_time: Utc::now(),
                };
                send_ws_payload(socket, &payload, session_id, "interactive_error").await
            }
        },
        Ok(SessionWsClientMessage::InteractiveStop {
            request_id,
            terminal_id,
        }) => match stop_interactive_terminal(state, session_id, terminal_id, "stopped").await {
            Ok(terminal) => {
                let payload = SessionInteractiveStopped {
                    kind: "interactive_stopped",
                    request_id,
                    terminal_id,
                    status: terminal.status,
                    server_time: Utc::now(),
                };
                send_ws_payload(socket, &payload, session_id, "interactive_stopped").await
            }
            Err(error) => {
                let payload = SessionInteractiveError {
                    kind: "interactive_error",
                    request_id,
                    error: api_error_message(&error).to_string(),
                    server_time: Utc::now(),
                };
                send_ws_payload(socket, &payload, session_id, "interactive_error").await
            }
        },
        Err(error) => {
            tracing::warn!(%session_id, ?error, "invalid session websocket client message");
            let payload = serde_json::json!({
                "kind": "error",
                "error": format!("invalid websocket message: {error}"),
                "server_time": Utc::now(),
            });
            send_ws_payload(socket, &payload, session_id, "error").await
        }
    }
}

async fn send_ws_payload<T: Serialize>(
    socket: &mut WebSocket,
    payload: &T,
    session_id: Uuid,
    kind: &str,
) -> bool {
    let text = match serde_json::to_string(payload) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(?error, %session_id, kind, "failed to encode websocket payload");
            return false;
        }
    };

    if socket.send(Message::Text(text.into())).await.is_err() {
        return false;
    }

    true
}

async fn create_interactive_terminal(
    state: &AppState,
    session_id: Uuid,
    payload: InteractiveStartRequest,
) -> Result<InteractiveSession, ApiError> {
    let command = payload.command.trim().to_string();
    if command.is_empty() {
        return Err(bad_request("interactive command cannot be empty"));
    }
    if let Some(reason) = interactive_command_rejection_reason(&command) {
        return Err(bad_request(reason));
    }

    let shim_url = stage_shim_url(&state.db, session_id)
        .await?
        .ok_or_else(|| bad_request("session has no active stage"))?;
    let shim = start_shim_interactive_session(
        &state.http,
        &shim_url,
        ShimInteractiveCreateRequest {
            command: command.clone(),
            purpose: payload.purpose.clone(),
            timeout_seconds: payload.timeout_seconds.or(Some(900)),
            idle_timeout_seconds: payload.idle_timeout_seconds.or(Some(180)),
        },
    )
    .await?;
    let now = Utc::now();
    let terminal = sqlx::query_as::<_, InteractiveSession>(
        r#"
        INSERT INTO interactive_sessions
            (id, session_id, shim_session_id, command, purpose, status, created_at, updated_at, closed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL)
        RETURNING id, session_id, shim_session_id, command, purpose, status, created_at, updated_at, closed_at
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(session_id)
    .bind(shim.id)
    .bind(shim.command)
    .bind(shim.purpose)
    .bind(shim.status)
    .bind(shim.started_at)
    .bind(shim.updated_at)
    .fetch_one(&state.db)
    .await
    .map_err(internal_error)?;

    touch_session(&state.db, session_id).await?;
    push_event(
        &state.db,
        session_id,
        "interactive",
        &format!("Interactive terminal started: {}", terminal.command),
    )
    .await?;
    tracing::info!(
        %session_id,
        terminal_id = %terminal.id,
        shim_session_id = %terminal.shim_session_id,
        command = %terminal.command,
        created_at = %now,
        "interactive terminal recorded"
    );

    Ok(terminal)
}

async fn send_interactive_input_to_terminal(
    state: &AppState,
    session_id: Uuid,
    terminal_id: Uuid,
    data: &str,
) -> Result<(), ApiError> {
    if data.is_empty() {
        return Ok(());
    }
    let terminal = load_interactive_session(&state.db, session_id, terminal_id).await?;
    if terminal.status != "running" {
        return Err(bad_request(&format!(
            "interactive terminal is {}",
            terminal.status
        )));
    }
    let shim_url = stage_shim_url(&state.db, session_id)
        .await?
        .ok_or_else(|| bad_request("session has no active stage"))?;
    send_shim_interactive_input(
        &state.http,
        &shim_url,
        terminal.shim_session_id,
        ShimInteractiveInputRequest {
            data: data.to_string(),
        },
    )
    .await?;
    touch_session(&state.db, session_id).await?;

    Ok(())
}

async fn stop_interactive_terminal(
    state: &AppState,
    session_id: Uuid,
    terminal_id: Uuid,
    status: &str,
) -> Result<InteractiveSession, ApiError> {
    let terminal = load_interactive_session(&state.db, session_id, terminal_id).await?;
    if terminal.status == "running" {
        if let Some(shim_url) = stage_shim_url(&state.db, session_id).await? {
            if let Err(error) =
                stop_shim_interactive_session(&state.http, &shim_url, terminal.shim_session_id)
                    .await
            {
                tracing::warn!(
                    ?error,
                    %session_id,
                    %terminal_id,
                    "failed to stop shim interactive session"
                );
            }
        }
    }

    let terminal = update_interactive_status(&state.db, terminal_id, status).await?;
    push_event(
        &state.db,
        session_id,
        "interactive",
        &format!("Interactive terminal {status}: {}", terminal.command),
    )
    .await?;
    Ok(terminal)
}

async fn stop_session_interactive_terminals(
    state: &AppState,
    session_id: Uuid,
    status: &str,
) -> Result<(), ApiError> {
    let terminals = load_interactive_sessions(&state.db, session_id).await?;
    for terminal in terminals
        .into_iter()
        .filter(|terminal| terminal.status == "running")
    {
        if let Err(error) = stop_interactive_terminal(state, session_id, terminal.id, status).await
        {
            tracing::warn!(
                ?error,
                %session_id,
                terminal_id = %terminal.id,
                "failed to stop interactive terminal during session teardown"
            );
        }
    }
    Ok(())
}

fn spawn_interactive_output_poller(
    state: AppState,
    session_id: Uuid,
    terminal_id: Uuid,
    shim_session_id: Uuid,
    cursor: i64,
    tx: mpsc::UnboundedSender<SessionWsUpdate>,
    request_id: String,
) {
    tokio::spawn(async move {
        let Some(shim_url) = stage_shim_url(&state.db, session_id).await.ok().flatten() else {
            let _ = tx.send(SessionWsUpdate::InteractiveError(SessionInteractiveError {
                kind: "interactive_error",
                request_id,
                error: "session has no active stage".to_string(),
                server_time: Utc::now(),
            }));
            return;
        };
        let mut cursor = cursor.max(0) as u64;
        loop {
            let output = match fetch_shim_interactive_output(
                &state.http,
                &shim_url,
                shim_session_id,
                cursor,
            )
            .await
            {
                Ok(output) => output,
                Err(error) => {
                    let _ = tx.send(SessionWsUpdate::InteractiveError(SessionInteractiveError {
                        kind: "interactive_error",
                        request_id,
                        error: api_error_message(&error).to_string(),
                        server_time: Utc::now(),
                    }));
                    return;
                }
            };

            for frame in output.frames {
                cursor = frame.cursor;
                let db_cursor = match i64::try_from(frame.cursor) {
                    Ok(cursor) => cursor,
                    Err(_) => continue,
                };
                if let Err(error) =
                    record_interactive_frame(&state.db, terminal_id, db_cursor, &frame).await
                {
                    tracing::warn!(
                        ?error,
                        %session_id,
                        %terminal_id,
                        cursor = db_cursor,
                        "failed to record interactive transcript frame"
                    );
                }
                if tx
                    .send(SessionWsUpdate::InteractiveOutput(
                        SessionInteractiveOutput {
                            kind: "interactive_output",
                            terminal_id,
                            cursor: db_cursor,
                            stream: frame.stream,
                            data: frame.data,
                            time: frame.time,
                            server_time: Utc::now(),
                        },
                    ))
                    .is_err()
                {
                    return;
                }
            }
            cursor = cursor.max(output.cursor);

            if output.status != "running" {
                if let Err(error) =
                    update_interactive_status(&state.db, terminal_id, &output.status).await
                {
                    tracing::warn!(
                        ?error,
                        %session_id,
                        %terminal_id,
                        status = %output.status,
                        "failed to record terminal final status"
                    );
                }
                let _ = tx.send(SessionWsUpdate::InteractiveStopped(
                    SessionInteractiveStopped {
                        kind: "interactive_stopped",
                        request_id,
                        terminal_id,
                        status: output.status,
                        server_time: Utc::now(),
                    },
                ));
                return;
            }

            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });
}

async fn start_shim_interactive_session(
    http: &Client,
    shim_url: &str,
    payload: ShimInteractiveCreateRequest,
) -> Result<ShimInteractiveSessionResponse, ApiError> {
    let url = format!(
        "{}/mcp/interactive/sessions",
        shim_url.trim_end_matches('/')
    );
    let response = http
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;
    parse_shim_json_response(response, "stage Shim rejected interactive start").await
}

async fn send_shim_interactive_input(
    http: &Client,
    shim_url: &str,
    shim_session_id: Uuid,
    payload: ShimInteractiveInputRequest,
) -> Result<(), ApiError> {
    let url = format!(
        "{}/mcp/interactive/sessions/{}/input",
        shim_url.trim_end_matches('/'),
        shim_session_id
    );
    let response = http
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;
    if response.status().is_success() {
        Ok(())
    } else {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("failed to read response body: {error}"));
        Err(bad_gateway(&format!(
            "stage Shim rejected interactive input: {status}; {body}"
        )))
    }
}

async fn fetch_shim_interactive_output(
    http: &Client,
    shim_url: &str,
    shim_session_id: Uuid,
    cursor: u64,
) -> Result<ShimInteractiveOutputResponse, ApiError> {
    let url = format!(
        "{}/mcp/interactive/sessions/{}/output?cursor={}",
        shim_url.trim_end_matches('/'),
        shim_session_id,
        cursor
    );
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;
    parse_shim_json_response(response, "stage Shim rejected interactive output request").await
}

async fn stop_shim_interactive_session(
    http: &Client,
    shim_url: &str,
    shim_session_id: Uuid,
) -> Result<ShimInteractiveSessionResponse, ApiError> {
    let url = format!(
        "{}/mcp/interactive/sessions/{}",
        shim_url.trim_end_matches('/'),
        shim_session_id
    );
    let response = http
        .delete(url)
        .send()
        .await
        .map_err(|error| bad_gateway(&format!("failed to reach stage Shim: {error}")))?;
    parse_shim_json_response(response, "stage Shim rejected interactive stop").await
}

async fn parse_shim_json_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    context: &str,
) -> Result<T, ApiError> {
    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|error| format!("failed to read response body: {error}"));
        return Err(bad_gateway(&format!("{context}: {status}; {body}")));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| bad_gateway(&format!("invalid stage Shim response: {error}")))
}

fn interactive_command_rejection_reason(command: &str) -> Option<&'static str> {
    if command.chars().count() > 400 {
        return Some("interactive command was too long");
    }
    if let Some(reason) = agent_command_rejection_reason(command) {
        return Some(reason);
    }
    let normalized = command.to_ascii_lowercase();
    let blocked = [
        "nc -l",
        "netcat -l",
        "ncat -l",
        "socat",
        "multi/handler",
        "reverse_tcp",
        "bind_tcp",
        "python -m http.server",
        "php -s ",
    ];
    if blocked.iter().any(|needle| normalized.contains(needle)) {
        Some("blocked interactive listener or reverse-shell workflow")
    } else {
        None
    }
}

async fn recent_events(
    db: &PgPool,
    session_id: Uuid,
    limit: i64,
) -> Result<Vec<SessionEvent>, ApiError> {
    let mut events = sqlx::query_as::<_, SessionEvent>(
        r#"
        SELECT id, session_id, kind, message, created_at
        FROM session_events
        WHERE session_id = $1
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(session_id)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(internal_error)?;
    events.reverse();
    Ok(events)
}

async fn conversation_messages(
    db: &PgPool,
    session_id: Uuid,
) -> Result<Vec<ConversationMessage>, ApiError> {
    sqlx::query_as::<_, ConversationMessage>(
        r#"
        SELECT id, session_id, role, content, created_at
        FROM agent_conversation_messages
        WHERE session_id = $1
        ORDER BY created_at ASC
        "#,
    )
    .bind(session_id)
    .fetch_all(db)
    .await
    .map_err(internal_error)
}

async fn recent_conversation_messages(
    db: &PgPool,
    session_id: Uuid,
    limit: i64,
) -> Result<Vec<ConversationMessage>, ApiError> {
    let mut messages = sqlx::query_as::<_, ConversationMessage>(
        r#"
        SELECT id, session_id, role, content, created_at
        FROM agent_conversation_messages
        WHERE session_id = $1
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(session_id)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(internal_error)?;
    messages.reverse();
    Ok(messages)
}

async fn push_conversation_message(
    db: &PgPool,
    session_id: Uuid,
    role: &str,
    content: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        INSERT INTO agent_conversation_messages (id, session_id, role, content, created_at)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(session_id)
    .bind(role)
    .bind(content)
    .bind(Utc::now())
    .execute(db)
    .await
    .map_err(internal_error)?;

    Ok(())
}

async fn load_interactive_sessions(
    db: &PgPool,
    session_id: Uuid,
) -> Result<Vec<InteractiveSession>, ApiError> {
    sqlx::query_as::<_, InteractiveSession>(
        r#"
        SELECT id, session_id, shim_session_id, command, purpose, status, created_at, updated_at, closed_at
        FROM interactive_sessions
        WHERE session_id = $1
        ORDER BY created_at ASC
        "#,
    )
    .bind(session_id)
    .fetch_all(db)
    .await
    .map_err(internal_error)
}

async fn load_interactive_session(
    db: &PgPool,
    session_id: Uuid,
    terminal_id: Uuid,
) -> Result<InteractiveSession, ApiError> {
    sqlx::query_as::<_, InteractiveSession>(
        r#"
        SELECT id, session_id, shim_session_id, command, purpose, status, created_at, updated_at, closed_at
        FROM interactive_sessions
        WHERE id = $1 AND session_id = $2
        "#,
    )
    .bind(terminal_id)
    .bind(session_id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?
    .ok_or_else(|| not_found("interactive terminal not found"))
}

async fn ensure_interactive_session_belongs_to_session(
    db: &PgPool,
    session_id: Uuid,
    terminal_id: Uuid,
) -> Result<(), ApiError> {
    let exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM interactive_sessions WHERE id = $1 AND session_id = $2)",
    )
    .bind(terminal_id)
    .bind(session_id)
    .fetch_one(db)
    .await
    .map_err(internal_error)?;
    if exists {
        Ok(())
    } else {
        Err(not_found("interactive terminal not found"))
    }
}

async fn update_interactive_status(
    db: &PgPool,
    terminal_id: Uuid,
    status: &str,
) -> Result<InteractiveSession, ApiError> {
    let closed_at = if status == "running" {
        None
    } else {
        Some(Utc::now())
    };
    sqlx::query_as::<_, InteractiveSession>(
        r#"
        UPDATE interactive_sessions
        SET status = $1,
            updated_at = $2,
            closed_at = COALESCE($3, closed_at)
        WHERE id = $4
        RETURNING id, session_id, shim_session_id, command, purpose, status, created_at, updated_at, closed_at
        "#,
    )
    .bind(status)
    .bind(Utc::now())
    .bind(closed_at)
    .bind(terminal_id)
    .fetch_one(db)
    .await
    .map_err(internal_error)
}

async fn interactive_transcript_after(
    db: &PgPool,
    terminal_id: Uuid,
    after_cursor: i64,
    limit: i64,
) -> Result<Vec<InteractiveTranscriptChunk>, ApiError> {
    sqlx::query_as::<_, InteractiveTranscriptChunk>(
        r#"
        SELECT id, interactive_session_id, cursor, stream, data, created_at
        FROM interactive_transcript_chunks
        WHERE interactive_session_id = $1 AND cursor > $2
        ORDER BY cursor ASC
        LIMIT $3
        "#,
    )
    .bind(terminal_id)
    .bind(after_cursor)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(internal_error)
}

async fn recent_interactive_transcript_memory(
    db: &PgPool,
    session_id: Uuid,
    max_chars: usize,
) -> Result<String, ApiError> {
    let mut rows = sqlx::query_as::<_, InteractiveMemoryRow>(
        r#"
        SELECT interactive_sessions.command,
               interactive_sessions.status,
               interactive_transcript_chunks.cursor,
               interactive_transcript_chunks.stream,
               interactive_transcript_chunks.data,
               interactive_transcript_chunks.created_at
        FROM interactive_transcript_chunks
        JOIN interactive_sessions
          ON interactive_sessions.id = interactive_transcript_chunks.interactive_session_id
        WHERE interactive_sessions.session_id = $1
        ORDER BY interactive_transcript_chunks.created_at DESC,
                 interactive_transcript_chunks.cursor DESC
        LIMIT 80
        "#,
    )
    .bind(session_id)
    .fetch_all(db)
    .await
    .map_err(internal_error)?;
    rows.reverse();

    let memory = rows
        .iter()
        .map(|row| {
            format!(
                "{} [{}:{}:{}:{}] {}",
                row.created_at,
                row.command,
                row.status,
                row.stream,
                row.cursor,
                row.data.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if memory.trim().is_empty() {
        Ok(String::new())
    } else {
        Ok(truncate_chars(&memory, max_chars))
    }
}

async fn record_interactive_frame(
    db: &PgPool,
    terminal_id: Uuid,
    cursor: i64,
    frame: &ShimInteractiveFrame,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        INSERT INTO interactive_transcript_chunks
            (id, interactive_session_id, cursor, stream, data, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (interactive_session_id, cursor) DO NOTHING
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(terminal_id)
    .bind(cursor)
    .bind(&frame.stream)
    .bind(&frame.data)
    .bind(frame.time)
    .execute(db)
    .await
    .map_err(internal_error)?;

    Ok(())
}

async fn admin_list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Session>>, ApiError> {
    require_admin(&state.db, &headers).await?;
    Ok(Json(load_sessions(&state.db).await?))
}

async fn admin_list_stages(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Stage>>, ApiError> {
    require_admin(&state.db, &headers).await?;
    let stages = sqlx::query_as::<_, Stage>(
        r#"
        SELECT id, status, shim_url, last_health_at, stage_pid, stage_slot, tap_name, host_ip, guest_ip
        FROM stages
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(&state.db)
    .await
    .map_err(internal_error)?;

    Ok(Json(stages))
}

async fn admin_list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<User>>, ApiError> {
    require_admin(&state.db, &headers).await?;
    let users = sqlx::query_as::<_, User>(
        r#"
        SELECT id, email, role, created_at
        FROM users
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(&state.db)
    .await
    .map_err(internal_error)?;

    Ok(Json(users))
}

async fn admin_upsert_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<AdminUpsertUserRequest>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    require_admin(&state.db, &headers).await?;
    if !matches!(payload.role.as_str(), "admin" | "customer") {
        return Err(bad_request("role must be admin or customer"));
    }
    if !payload.email.contains('@') {
        return Err(bad_request("email is invalid"));
    }

    if payload.password.len() < 10 {
        return Err(bad_request("password must be at least 10 characters"));
    }
    let password_hash =
        aegis_orchestrator::auth::hash_password(&payload.password).map_err(internal_error)?;
    let user = sqlx::query_as::<_, User>(
        r#"
        INSERT INTO users (id, email, role, password_hash, created_at)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (email) DO UPDATE
        SET role = EXCLUDED.role,
            password_hash = EXCLUDED.password_hash
        RETURNING id, email, role, created_at
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(&payload.email)
    .bind(&payload.role)
    .bind(password_hash)
    .bind(Utc::now())
    .fetch_one(&state.db)
    .await
    .map_err(internal_error)?;
    Ok((StatusCode::CREATED, Json(user)))
}

async fn admin_terminate_stage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(stage_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    require_admin(&state.db, &headers).await?;
    let session_id = sqlx::query_scalar::<_, Uuid>("SELECT session_id FROM stages WHERE id = $1")
        .bind(stage_id)
        .fetch_optional(&state.db)
        .await
        .map_err(internal_error)?
        .ok_or_else(|| not_found("stage not found"))?;

    stop_session_interactive_terminals(&state, session_id, "terminated").await?;
    if let Some(shim_url) = stage_shim_url(&state.db, session_id).await? {
        if let Err(error) = disconnect_stage_tunnel(&state.http, &shim_url).await {
            tracing::warn!(?error, %stage_id, "failed to disconnect stage tunnel");
            push_event(
                &state.db,
                session_id,
                "tunnel",
                "Stage tunnel disconnect request failed during admin termination",
            )
            .await?;
        }
    }
    if let Some(pid) = stage_pid(&state.db, session_id).await? {
        terminate_stage_process(pid).await?;
    }
    if let Some(tap_name) = stage_tap_name(&state.db, session_id).await? {
        if let Err(error) = netd_request(
            &state.config,
            NetdRequest::TeardownStage {
                tap_name: tap_name.as_str(),
            },
        )
        .await
        {
            tracing::warn!(?error, %stage_id, tap_name, "failed to tear down stage network");
        }
    }

    sqlx::query("UPDATE stages SET status = 'destroyed' WHERE id = $1")
        .bind(stage_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    sqlx::query("UPDATE sessions SET status = 'terminated', updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(&state.db)
        .await
        .map_err(internal_error)?;
    push_event(&state.db, session_id, "admin", "Admin terminated stage").await?;

    Ok(StatusCode::NO_CONTENT)
}

async fn load_sessions(db: &PgPool) -> Result<Vec<Session>, ApiError> {
    let rows = sqlx::query_as::<_, SessionRow>(
        r#"
        SELECT id, owner_id, name, target_ip, status, created_at, updated_at
        FROM sessions
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(db)
    .await
    .map_err(internal_error)?;

    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        sessions.push(hydrate_session(db, row).await?);
    }
    Ok(sessions)
}

async fn load_sessions_for_user(db: &PgPool, user: &User) -> Result<Vec<Session>, ApiError> {
    if user.role == "admin" {
        return load_sessions(db).await;
    }

    let rows = sqlx::query_as::<_, SessionRow>(
        r#"
        SELECT id, owner_id, name, target_ip, status, created_at, updated_at
        FROM sessions
        WHERE owner_id = $1
        ORDER BY created_at DESC
        "#,
    )
    .bind(user.id)
    .fetch_all(db)
    .await
    .map_err(internal_error)?;

    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        sessions.push(hydrate_session(db, row).await?);
    }
    Ok(sessions)
}

async fn load_session(db: &PgPool, session_id: Uuid) -> Result<Session, ApiError> {
    let row = sqlx::query_as::<_, SessionRow>(
        r#"
        SELECT id, owner_id, name, target_ip, status, created_at, updated_at
        FROM sessions
        WHERE id = $1
        "#,
    )
    .bind(session_id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?
    .ok_or_else(|| not_found("session not found"))?;

    hydrate_session(db, row).await
}

async fn hydrate_session(db: &PgPool, row: SessionRow) -> Result<Session, ApiError> {
    let tunnel = sqlx::query_as::<_, ConnectionTunnel>(
        r#"
        SELECT id, kind, display_name, status, uploaded_at
        FROM connection_tunnels
        WHERE session_id = $1
        "#,
    )
    .bind(row.id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?;
    let stage = sqlx::query_as::<_, Stage>(
        r#"
        SELECT id, status, shim_url, last_health_at, stage_pid, stage_slot, tap_name, host_ip, guest_ip
        FROM stages
        WHERE session_id = $1
        "#,
    )
    .bind(row.id)
    .fetch_optional(db)
    .await
    .map_err(internal_error)?;

    Ok(Session {
        id: row.id,
        owner_id: row.owner_id,
        name: row.name,
        target_ip: row.target_ip,
        status: row.status,
        tunnel,
        stage,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

async fn ensure_session_exists(db: &PgPool, session_id: Uuid) -> Result<(), ApiError> {
    let exists =
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
            .bind(session_id)
            .fetch_one(db)
            .await
            .map_err(internal_error)?;

    if exists {
        Ok(())
    } else {
        Err(not_found("session not found"))
    }
}

async fn ensure_session_access(db: &PgPool, user: &User, session_id: Uuid) -> Result<(), ApiError> {
    if user.role == "admin" {
        return ensure_session_exists(db, session_id).await;
    }

    let exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1 AND owner_id = $2)",
    )
    .bind(session_id)
    .bind(user.id)
    .fetch_one(db)
    .await
    .map_err(internal_error)?;

    if exists {
        Ok(())
    } else {
        Err(not_found("session not found"))
    }
}

async fn current_user(db: &PgPool, headers: &HeaderMap) -> Result<User, ApiError> {
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(|| unauthorized("missing bearer token"))?;
    current_user_from_token(db, token).await
}

async fn current_user_from_token(db: &PgPool, token: &str) -> Result<User, ApiError> {
    let token_digest = token_hash(token);
    let user = sqlx::query_as::<_, User>(
        r#"
        SELECT users.id, users.email, users.role, users.created_at
        FROM auth_tokens
        JOIN users ON users.id = auth_tokens.user_id
        WHERE auth_tokens.token_hash = $1
          AND auth_tokens.expires_at > $2
        "#,
    )
    .bind(token_digest)
    .bind(Utc::now())
    .fetch_optional(db)
    .await
    .map_err(internal_error)?
    .ok_or_else(|| unauthorized("invalid or expired token"))?;

    Ok(user)
}

async fn require_admin(db: &PgPool, headers: &HeaderMap) -> Result<User, ApiError> {
    let user = current_user(db, headers).await?;
    if user.role == "admin" {
        Ok(user)
    } else {
        Err(forbidden("admin role required"))
    }
}

async fn push_event(
    db: &PgPool,
    session_id: Uuid,
    kind: &str,
    message: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        INSERT INTO session_events (id, session_id, kind, message, created_at)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(session_id)
    .bind(kind)
    .bind(message)
    .bind(Utc::now())
    .execute(db)
    .await
    .map_err(internal_error)?;

    Ok(())
}

async fn touch_session(db: &PgPool, session_id: Uuid) -> Result<(), ApiError> {
    sqlx::query("UPDATE sessions SET updated_at = $1 WHERE id = $2")
        .bind(Utc::now())
        .bind(session_id)
        .execute(db)
        .await
        .map_err(internal_error)?;

    Ok(())
}

fn bad_request(message: &str) -> ApiError {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorResponse {
            error: message.to_string(),
        }),
    )
}

fn unauthorized(message: &str) -> ApiError {
    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse {
            error: message.to_string(),
        }),
    )
}

fn forbidden(message: &str) -> ApiError {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse {
            error: message.to_string(),
        }),
    )
}

fn bad_gateway(message: &str) -> ApiError {
    tracing::warn!(error = message, "bad gateway response");
    (
        StatusCode::BAD_GATEWAY,
        Json(ErrorResponse {
            error: message.to_string(),
        }),
    )
}

fn api_error_message(error: &ApiError) -> &str {
    &error.1.0.error
}

fn not_found(message: &str) -> ApiError {
    (
        StatusCode::NOT_FOUND,
        Json(ErrorResponse {
            error: message.to_string(),
        }),
    )
}

fn internal_error(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "request failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse {
            error: "internal server error".to_string(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_balanced_llm_json_before_extra_text() {
        let content =
            r#"{"answer":"ok","commands":[]} extra text {"answer":"ignored","commands":[]}"#;
        let plan = parse_llm_plan(content).expect("valid first JSON object");

        assert_eq!(plan.answer, "ok");
        assert!(plan.commands.is_empty());
    }

    #[test]
    fn parses_markdown_fenced_llm_json() {
        let content = "```json\n{\"answer\":\"ok\",\"commands\":[]}\n```";
        let plan = parse_llm_plan(content).expect("valid fenced JSON object");

        assert_eq!(plan.answer, "ok");
        assert!(plan.commands.is_empty());
    }

    #[test]
    fn parses_markdown_fenced_llm_answer_json() {
        let content = "```json\n{\"answer\":\"Observed SSH on the target.\"}\n```";
        let answer = parse_llm_answer(content).expect("valid fenced answer JSON");

        assert_eq!(answer, "Observed SSH on the target.");
    }

    #[test]
    fn falls_back_to_no_command_answer_for_non_json_llm_text() {
        let plan = parse_llm_plan("I can summarize this, but I did not emit JSON.")
            .expect("fallback plan should be returned");

        assert!(plan.answer.contains("I can summarize this"));
        assert!(plan.commands.is_empty());
    }

    #[test]
    fn truncates_llm_plan_to_command_budget() {
        let content = r#"{"answer":"ok","commands":[{"command":"id","purpose":"one"},{"command":"hostname","purpose":"two"},{"command":"date -Is","purpose":"three"},{"command":"whoami","purpose":"four"}]}"#;
        let plan = parse_llm_plan(content).expect("valid JSON object");

        assert_eq!(plan.commands.len(), MAX_AGENT_PLAN_COMMANDS);
        assert_eq!(plan.commands[2].command, "date -Is");
    }

    #[test]
    fn rejects_pathological_repeated_shell_options() {
        let reason = agent_command_rejection_reason(
            "nmap -Pn -sV -max-hostgroup 64 -max-hostgroup 64 10.8.0.5",
        );

        assert_eq!(
            reason,
            Some("model-planned command repeated a shell option")
        );
    }

    #[test]
    fn rejects_overlong_model_commands() {
        let command = format!("echo {}", "x".repeat(260));

        assert_eq!(
            agent_command_rejection_reason(&command),
            Some("model-planned command was too long")
        );
    }

    #[test]
    fn parses_boolean_config_flags() {
        for value in ["1", "true", "TRUE", "yes", "y", "on", " On "] {
            assert!(parse_bool_flag(value), "{value} should be true");
        }

        for value in ["0", "false", "no", "n", "off", "", "anything-else"] {
            assert!(!parse_bool_flag(value), "{value} should be false");
        }
    }

    #[test]
    fn rewrites_first_openvpn_remote_host() {
        let profile =
            "client\nremote vpn.example.test 1337 udp\nremote backup.example.test 443 tcp\n";
        let rewritten = rewrite_first_openvpn_remote_host(profile, "203.0.113.10");

        assert!(rewritten.contains("remote 203.0.113.10 1337 udp"));
        assert!(rewritten.contains("remote backup.example.test 443 tcp"));
    }

    #[test]
    fn parses_openvpn_remote_line_proto_override() {
        let endpoint =
            parse_openvpn_remote("client\nproto udp\nremote vpn.example.test 443 tcp-client\n")
                .expect("remote endpoint");

        assert_eq!(endpoint.host, "vpn.example.test");
        assert_eq!(endpoint.port, "443");
        assert_eq!(endpoint.proto, "tcp-client");
    }

    #[test]
    fn sanitizes_openvpn_script_hooks_outside_inline_blocks() {
        let profile = "client\nscript-security 2\nup /etc/openvpn/update-resolv-conf\n<key>\nup should stay in key material\n</key>\ndown /etc/openvpn/update-resolv-conf\nremote vpn.example.test 1337 udp\n";
        let (sanitized, stripped) = sanitize_openvpn_profile_for_stage(profile);

        assert_eq!(stripped, 3);
        assert!(!sanitized.contains("script-security"));
        assert!(!sanitized.contains("/etc/openvpn/update-resolv-conf"));
        assert!(sanitized.contains("up should stay in key material"));
        assert!(sanitized.contains("pull-filter ignore \"block-outside-dns\""));
    }

    #[test]
    fn detects_builtin_tun_kernel_markers() {
        assert!(kernel_bytes_have_builtin_tun(b"...tun_chr_open..."));
        assert!(kernel_bytes_have_builtin_tun(b"...Universal TUN/TAP..."));
        assert!(!kernel_bytes_have_builtin_tun(b"...tun_dst_unclone..."));
    }

    #[test]
    fn wraps_agent_command_with_stage_timeout() {
        let command = bounded_agent_shell_command("curl -s 'http://10.0.0.5'", 30);

        assert!(command.starts_with("timeout --kill-after=2s 30s sh -lc "));
        assert!(command.contains("'\"'\"'http://10.0.0.5'\"'\"'"));
    }

    #[test]
    fn records_recent_completed_agent_commands_from_observations() {
        let event = SessionEvent {
            id: Uuid::nil(),
            session_id: Uuid::nil(),
            kind: "agent_observation".to_string(),
            message: "Command observation\ncommand: ip route show\npurpose: test\nstatus: completed\nexit_code: 0\n".to_string(),
            created_at: Utc::now(),
        };

        let completed = recent_completed_agent_commands(&[event]);

        assert!(completed.contains("ip route show"));
    }

    #[test]
    fn formats_agent_command_result_observation_with_limited_output() {
        let planned = AgentPlannedCommand {
            command: "nmap -Pn -sV 10.8.0.5".to_string(),
            purpose: "Inspect exposed services".to_string(),
        };
        let result = AgentCommandResponse {
            accepted: true,
            exit_code: Some(0),
            stdout: "open\n".repeat(1000),
            stderr: String::new(),
        };

        let event = format_agent_command_result_event(&planned, &result);

        assert!(event.contains("command: nmap -Pn -sV 10.8.0.5"));
        assert!(event.contains("status: completed"));
        assert!(event.len() < 5000);
    }

    #[test]
    fn builds_chat_style_llm_messages_with_prior_conversation() {
        let session = Session {
            id: Uuid::nil(),
            owner_id: Uuid::nil(),
            name: "assessment".to_string(),
            target_ip: Some("10.8.0.5".to_string()),
            status: "active".to_string(),
            tunnel: None,
            stage: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let conversation = vec![
            ConversationMessage {
                id: Uuid::nil(),
                session_id: Uuid::nil(),
                role: "user".to_string(),
                content: "What is exposed?".to_string(),
                created_at: Utc::now(),
            },
            ConversationMessage {
                id: Uuid::nil(),
                session_id: Uuid::nil(),
                role: "assistant".to_string(),
                content: "SSH appears reachable.".to_string(),
                created_at: Utc::now(),
            },
        ];

        let messages = agent_chat_messages(
            &session,
            &[],
            &conversation,
            "telnet banner showed SSH-2.0",
            "Check HTTP next.",
        );

        assert_eq!(messages[0].role, "system");
        assert!(messages.iter().any(|message| message.role == "assistant"
            && message.content.contains("SSH appears reachable")));
        assert!(
            messages
                .last()
                .expect("current task message")
                .content
                .contains("Check HTTP next.")
        );
        assert!(
            messages
                .iter()
                .any(|message| message.content.contains("telnet banner showed SSH-2.0"))
        );
    }

    #[test]
    fn rejects_interactive_listener_commands() {
        assert_eq!(
            interactive_command_rejection_reason("nc -l -p 4444"),
            Some("blocked by orchestrator agent policy")
        );
        assert_eq!(
            interactive_command_rejection_reason("msfconsole -q -x 'use exploit/multi/handler'"),
            Some("blocked interactive listener or reverse-shell workflow")
        );
    }
}
