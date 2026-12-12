use axum::{
    Json,
    extract::Query,
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

// ============================================================
// Request/Response types
// ============================================================

#[derive(Deserialize)]
pub struct StartRequest {
    pub mode: Option<String>,
    pub subscription: Option<String>,
    pub path: Option<String>,
    /// Mixed port override (multi-instance)
    pub port: Option<u16>,
    /// Whether to point the OS system proxy at the engine (default true)
    pub system_proxy: Option<bool>,
    #[serde(rename = "_app")]
    pub _app: Option<bool>,
}

#[derive(Deserialize)]
pub struct SubscriptionRequest {
    pub url: String,
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct ProxyRequest {
    pub proxy_type: String,
    pub name: String,
    pub server: String,
    pub port: u16,
    pub password: Option<String>,
    pub method: Option<String>,
    pub username: Option<String>,
    pub uuid: Option<String>,
    pub plugin: Option<String>,
    pub plugin_opts: Option<String>,
    pub opts: Option<String>,
}

#[derive(Deserialize)]
pub struct GroupRequest {
    pub name: String,
    pub group_type: Option<String>,
}

#[derive(Deserialize)]
pub struct DeleteById {
    pub id: i64,
}

#[derive(Serialize)]
pub struct StatusResponse {
    /// State string for compatibility: Idle/Starting/Running/Stopping/Failed
    #[serde(rename = "type")]
    pub state: String,
    /// Lowercase kind — the frontend checks `state.kind === "running"` etc.
    pub kind: String,
    pub mode: Option<String>,
    pub pid: Option<u32>,
    pub epoch: u64,
    /// Failure reason when kind == "failed"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Since timestamp for running/starting states
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

#[derive(Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

// ============================================================
// Health check
// ============================================================

pub async fn health_check() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

// ============================================================
// Engine control
// ============================================================

pub async fn get_status() -> Json<StatusResponse> {
    let state = crate::proxy::manager::snapshot();
    let (mut mode, epoch, mut since, mut reason) = match &state {
        crate::proxy::manager::EngineState::Running { mode, epoch, since } => (Some(mode.clone()), *epoch, Some(*since), None),
        crate::proxy::manager::EngineState::Starting { mode, epoch, since } => (Some(mode.clone()), *epoch, Some(*since), None),
        crate::proxy::manager::EngineState::Idle { epoch } => (None, *epoch, None, None),
        crate::proxy::manager::EngineState::Stopping { epoch, since } => (None, *epoch, Some(*since), None),
        crate::proxy::manager::EngineState::Failed { epoch, reason: r, .. } => (None, *epoch, None, Some(r.clone())),
    };
    let pid = crate::proxy::process::get_pid();

    let mut state_str = match state {
        crate::proxy::manager::EngineState::Idle { .. } => "Idle",
        crate::proxy::manager::EngineState::Starting { .. } => "Starting",
        crate::proxy::manager::EngineState::Running { .. } => "Running",
        crate::proxy::manager::EngineState::Stopping { .. } => "Stopping",
        crate::proxy::manager::EngineState::Failed { .. } => "Failed",
    };

    // The in-memory state machine is per-process. When the web server was
    // restarted while an engine (daemon) keeps running, trust the pidfile.
    if matches!(state_str, "Idle" | "Stopping") && crate::proxy::process::is_running() {
        state_str = "Running";
        if mode.is_none() {
            mode = crate::proxy::pidfile::get("main").map(|r| r.mode);
        }
        if since.is_none() {
            since = crate::proxy::pidfile::get("main").map(|r| r.started_at);
        }
        reason = None;
    }

    let kind = state_str.to_lowercase();

    Json(StatusResponse {
        state: state_str.to_string(),
        kind,
        mode,
        pid,
        epoch,
        reason,
        since,
    })
}

/// GET /api/system — runtime capability info (root privileges, platform)
pub async fn get_system_info() -> Json<serde_json::Value> {
    #[cfg(unix)]
    let is_root = unsafe { libc::geteuid() == 0 };
    #[cfg(not(unix))]
    let is_root = true;
    Json(serde_json::json!({
        "is_root": is_root,
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "tun_requires_root": true,
    }))
}

pub async fn post_start(
    Json(req): Json<StartRequest>,
) -> Result<Json<StatusResponse>, (StatusCode, Json<ErrorResponse>)> {
    // Convert mode: "TunProxy"|"SystemProxy"|"ManualProxy" → "tun"|"system"|"manual"
    let raw_mode = req.mode.unwrap_or_else(|| "SystemProxy".to_string());
    let mode = raw_mode
        .replace("Proxy", "")
        .to_lowercase(); // "TunProxy" → "tun", "SystemProxy" → "system"
    let tun = mode == "tun";

    // TUN needs root (CAP_NET_ADMIN / /dev/net/tun / utun).
    #[cfg(unix)]
    if tun && unsafe { libc::geteuid() != 0 } {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "TUN_REQUIRES_ROOT".to_string(),
            }),
        ));
    }

    // If an engine is already running (this process or another one via
    // pidfile), stop it first so /api/start behaves as a restart.
    if crate::proxy::process::is_running() {
        log::info!("Engine already running — restarting via /api/start");
        let _ = crate::proxy::process::stop_singbox();
        let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkIdle);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    }

    // Load UI settings (allow_lan etc.)
    let allow_lan = crate::service::settings::load().allow_lan;

    // If the app already generated config at a path, use it
    let mixed_port = req.port.unwrap_or(6789);
    let config_path = if let Some(ref p) = req.path {
        if std::path::Path::new(p).exists() {
            p.clone()
        } else {
            // Generate config (respect requested mixed port; clash API stays 9191)
            crate::core::generate_and_write_config_full(
                &mode, tun, req.subscription.as_deref(), None, mixed_port, 9191, allow_lan,
            )
            .map_err(|e| {
                (StatusCode::INTERNAL_SERVER_ERROR,
                 Json(ErrorResponse { error: e.to_string() }))
            })?
        }
    } else {
        crate::core::generate_and_write_config_full(
            &mode, tun, req.subscription.as_deref(), None, mixed_port, 9191, allow_lan,
        )
        .map_err(|e| {
            (StatusCode::INTERNAL_SERVER_ERROR,
             Json(ErrorResponse { error: e.to_string() }))
        })?
    };

    // Pre-start port check: refuse to start when the mixed port or clash API
    // port is occupied by a foreign process.
    // The frontend parses PORT_OCCUPIED_CANNOT_START:<port>.
    if let Some(conflict) = check_mixed_port_conflict(mixed_port)
        .or_else(|| check_mixed_port_conflict(9191))
    {
        return Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: format!("PORT_OCCUPIED_CANNOT_START:{}", conflict),
            }),
        ));
    }

    // Transition state first (before launching sing-box)
    crate::proxy::manager::transition(crate::proxy::manager::Intent::Start {
        mode: mode.clone(),
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;

    // Start sing-box. Non-TUN modes also point the OS system proxy at the
    // engine unless explicitly disabled.
    let use_sysproxy = req.system_proxy.unwrap_or(true);
    let proxy_mode = if tun {
        crate::proxy::ProxyMode::Tun
    } else if use_sysproxy {
        crate::proxy::ProxyMode::System
    } else {
        crate::proxy::ProxyMode::Manual
    };

    if let Err(e) = crate::proxy::process::start_singbox_named(
        "main", &config_path, proxy_mode, mixed_port, 9191, &mode,
    ) {
        let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::Fail {
            reason: e.to_string(),
        });
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        ));
    }

    // Wait briefly for readiness
    if crate::proxy::readiness::wait_ready(std::time::Duration::from_secs(10)).await {
        let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkRunning);
    }

    Ok(get_status().await)
}

/// Check whether the mixed port is occupied by a process that isn't ours.
/// Returns Some(pid) of the conflicting foreign process, or None if free/ours.
fn check_mixed_port_conflict(port: u16) -> Option<u32> {
    // If our own engine (or a pidfile-registered instance) is listening, that's fine
    if crate::proxy::process::get_pid().is_some() {
        return None;
    }
    // Probe: if nothing listens, we're clear
    if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        return None;
    }
    // Something is listening — find who via lsof (best effort)
    let out = std::process::Command::new("lsof")
        .args([
            "-t", "-i", &format!("tcp:{}", port), "-s", &format!("tcp:listen"),
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()
        .and_then(|l| l.trim().parse::<u32>().ok())
}

pub async fn post_stop() -> Result<Json<StatusResponse>, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::process::stop_singbox().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;

    let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkIdle);

    Ok(get_status().await)
}

pub async fn post_reload() -> Result<Json<StatusResponse>, (StatusCode, Json<ErrorResponse>)> {
    // sing-box has no SIGHUP hot-reload: implement reload as stop → start
    // using the mode/port of the last running engine.
    let was_running = crate::proxy::process::is_running();
    let mode = match crate::proxy::manager::snapshot() {
        crate::proxy::manager::EngineState::Running { mode, .. }
        | crate::proxy::manager::EngineState::Starting { mode, .. } => mode,
        _ => "rule".to_string(),
    };
    if !was_running {
        return Ok(get_status().await);
    }

    let _ = crate::proxy::process::stop_singbox();
    let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkIdle);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;

    let tun = mode == "tun";
    let mixed_port: u16 = crate::proxy::pidfile::get("main")
        .map(|r| r.mixed_port)
        .unwrap_or(6789);
    let config_path = crate::core::generate_and_write_config_full(
        &mode, tun, None, None, mixed_port, 9191, crate::service::settings::load().allow_lan,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() })))?;

    let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::Start { mode: mode.clone() });
    crate::proxy::process::start_singbox(&config_path, crate::proxy::ProxyMode::System).map_err(|e| {
        let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::Fail { reason: e.to_string() });
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }))
    })?;

    if crate::proxy::readiness::wait_ready(std::time::Duration::from_secs(10)).await {
        let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkRunning);
    }
    Ok(get_status().await)
}

pub async fn post_generate_config(
    Json(req): Json<StartRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let mode = req.mode.unwrap_or_else(|| "rule".to_string());
    let tun = mode == "tun" || mode == "nic";

    let config = crate::core::generate_config(&mode, tun, req.subscription.as_deref())
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e.to_string() }),
            )
        })?;

    Ok(Json(config))
}

// ============================================================
// Subscriptions
// ============================================================

pub async fn list_subscriptions() -> Result<Json<Vec<crate::db::models::Subscription>>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    let subs = crate::db::queries::get_all_subscriptions(&conn).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(subs))
}

pub async fn add_subscription(
    Json(req): Json<SubscriptionRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    let name = req.name.unwrap_or_else(|| "unnamed".to_string());
    let identifier = uuid::Uuid::new_v4().to_string();
    crate::db::queries::insert_subscription(&conn, &identifier, &req.url, &name).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(serde_json::json!({ "status": "ok", "identifier": identifier })))
}

pub async fn delete_subscription(
    Query(params): Query<DeleteById>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    crate::db::queries::delete_subscription(&conn, params.id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

// ============================================================
// Proxy servers
// ============================================================

pub async fn list_proxies() -> Result<Json<Vec<crate::db::models::ProxyServer>>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    let servers = crate::db::queries::get_all_proxy_servers(&conn).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(servers))
}

pub async fn add_proxy(
    Json(req): Json<ProxyRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;

    let now = chrono::Utc::now().timestamp();
    let identifier = uuid::Uuid::new_v4().to_string();

    let server = crate::db::models::ProxyServer {
        id: 0,
        identifier,
        name: req.name,
        server_address: req.server,
        server_port: req.port as i64,
        password: req.password.unwrap_or_default(),
        encryption_method: req.method.unwrap_or_else(|| "aes-256-gcm".to_string()),
        plugin: req.plugin.unwrap_or_default(),
        plugin_opts: req.plugin_opts.unwrap_or_default(),
        is_active: 0,
        created_at: now,
        updated_at: now,
        proxy_type: req.proxy_type,
        username: req.username.unwrap_or_default(),
        vless_uuid: req.uuid.unwrap_or_default(),
        vless_opts: req.opts.unwrap_or_default(),
    };

    crate::db::queries::insert_proxy_server(&conn, &server).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

pub async fn delete_proxy(
    Query(params): Query<DeleteById>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    crate::db::queries::delete_proxy_server(&conn, params.id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

#[derive(Deserialize)]
pub struct ActivateProxyRequest {
    pub identifier: String,
}

/// POST /api/proxies/activate — set the given proxy server (or group) as active
pub async fn activate_proxy(
    Json(req): Json<ActivateProxyRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
    ))?;
    if req.identifier.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse { error: "identifier required".to_string() })));
    }
    if let Ok(Some(_)) = crate::db::queries::get_proxy_server_by_identifier(&conn, &req.identifier) {
        crate::db::queries::set_active_proxy_server(&conn, &req.identifier).map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
        ))?;
        return Ok(Json(serde_json::json!({ "status": "ok", "type": "server" })));
    }
    if let Ok(Some(_)) = crate::db::queries::get_proxy_group_by_identifier(&conn, &req.identifier) {
        crate::db::queries::set_active_proxy_group(&conn, &req.identifier).map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
        ))?;
        return Ok(Json(serde_json::json!({ "status": "ok", "type": "group" })));
    }
    Err((StatusCode::NOT_FOUND, Json(ErrorResponse { error: "proxy server or group not found".to_string() })))
}

#[derive(Deserialize)]
pub struct ImportRequest {
    /// Raw share-link text (one or many links, optionally base64-encoded)
    pub text: String,
}

/// POST /api/proxies/import — parse share links server-side and store them.
/// Returns the imported nodes.
pub async fn import_proxies(
    Json(req): Json<ImportRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    if req.text.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse { error: "text required".to_string() })));
    }

    let parsed = crate::utils::proxy_parser::parse_share_links(&req.text);
    if parsed.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse {
            error: "未识别到任何节点链接（支持 ss/socks5/http/vless/trojan/hysteria2(hy2)/vmess，或 base64 订阅内容）".to_string(),
        })));
    }

    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
    ))?;
    let now = chrono::Utc::now().timestamp();
    let mut imported = Vec::new();
    let mut failed = 0usize;

    for p in &parsed {
        let identifier = uuid::Uuid::new_v4().to_string();
        let server = crate::db::models::ProxyServer {
            id: 0,
            identifier: identifier.clone(),
            name: p.name.clone(),
            server_address: p.server.clone(),
            server_port: p.port as i64,
            password: p.password.clone(),
            encryption_method: if p.method.is_empty() { "auto".to_string() } else { p.method.clone() },
            plugin: p.plugin.clone(),
            plugin_opts: p.plugin_opts.clone(),
            is_active: 0,
            created_at: now,
            updated_at: now,
            proxy_type: p.proxy_type.clone(),
            username: p.username.clone(),
            vless_uuid: p.vless_uuid.clone(),
            vless_opts: p.vless_opts.clone(),
        };
        match crate::db::queries::insert_proxy_server(&conn, &server) {
            Ok(_) => {
                imported.push(serde_json::json!({
                    "identifier": identifier,
                    "name": p.name,
                    "proxy_type": p.proxy_type,
                    "server": p.server,
                    "port": p.port,
                }));
            }
            Err(_) => failed += 1,
        }
    }

    Ok(Json(serde_json::json!({
        "status": "ok",
        "imported": imported.len(),
        "failed": failed,
        "proxies": imported,
    })))
}

// ============================================================
// Proxy groups
// ============================================================

pub async fn list_groups() -> Result<Json<Vec<crate::db::models::ProxyGroup>>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    let groups = crate::db::queries::get_all_proxy_groups(&conn).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(groups))
}

pub async fn add_group(
    Json(req): Json<GroupRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    let group_type = req.group_type.unwrap_or_else(|| "fixed".to_string());
    let identifier = crate::db::queries::insert_proxy_group(&conn, &req.name, &group_type)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e.to_string() }),
            )
        })?;
    Ok(Json(serde_json::json!({ "status": "ok", "identifier": identifier })))
}

pub async fn delete_group(
    Query(params): Query<DeleteById>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    crate::db::queries::delete_proxy_group(&conn, params.id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        )
    })?;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

// ============================================================
// Multi-instance management
// ============================================================

#[derive(Deserialize)]
pub struct InstanceRequest {
    pub name: String,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub subscription: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

/// GET /api/instances — list instances with runtime status
pub async fn list_instances() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "instances": crate::core::instances::status_all() }))
}

/// POST /api/instances — add instance definition
pub async fn add_instance(
    Json(req): Json<InstanceRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let inst = crate::core::instances::add_instance(
        &req.name,
        req.proxy.as_deref().unwrap_or(""),
        req.subscription.as_deref(),
        req.mode.as_deref().unwrap_or("rule"),
        req.port,
    )
    .map_err(|e| {
        (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e.to_string() }))
    })?;

    Ok(Json(serde_json::json!({ "status": "ok", "instance": inst })))
}

/// DELETE /api/instances?name=xxx — remove definition (stops if running)
pub async fn delete_instance(
    Query(params): Query<InstanceNameQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let removed = crate::core::instances::remove_instance(&params.name).map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }))
    })?;
    if removed {
        Ok(Json(serde_json::json!({ "status": "ok" })))
    } else {
        Err((StatusCode::NOT_FOUND, Json(ErrorResponse { error: "instance not found".to_string() })))
    }
}

/// POST /api/instances/start {"name": "..."} — start the sing-box for the instance
pub async fn start_instance(
    Json(req): Json<InstanceNameBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let (port, config_path) = crate::core::instances::start_instance(&req.name).await.map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }))
    })?;
    Ok(Json(serde_json::json!({
        "status": "ok",
        "name": req.name,
        "mixed_port": port,
        "config_path": config_path,
    })))
}

/// POST /api/instances/stop {"name": "..."}
pub async fn stop_instance(
    Json(req): Json<InstanceNameBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let was_running = crate::core::instances::stop_instance(&req.name).map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }))
    })?;
    Ok(Json(serde_json::json!({ "status": "ok", "was_running": was_running })))
}

#[derive(Deserialize)]
pub struct InstanceNameQuery {
    pub name: String,
}

#[derive(Deserialize)]
pub struct InstanceNameBody {
    pub name: String,
}

// ============================================================
// UI settings
// ============================================================

pub async fn get_settings() -> Json<serde_json::Value> {
    let s = crate::service::settings::load();
    // Never expose the password hash.
    Json(serde_json::json!({
        "auto_start": s.auto_start,
        "mode": s.mode,
        "port": s.port,
        "allow_lan": s.allow_lan,
        "system_proxy": s.system_proxy,
        "test_url": s.test_url,
        "web_auth": s.web_auth,
        "web_user": s.web_user,
        "web_password_set": !s.web_password_hash.is_empty(),
    }))
}

#[derive(Deserialize)]
pub struct SettingsPayload {
    #[serde(default)]
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub allow_lan: Option<bool>,
    #[serde(default)]
    pub system_proxy: Option<bool>,
    #[serde(default)]
    pub test_url: Option<String>,
    #[serde(default)]
    pub web_auth: Option<bool>,
    #[serde(default)]
    pub web_user: Option<String>,
    /// Plaintext password; ignored when empty (means "unchanged").
    #[serde(default)]
    pub web_password: Option<String>,
}

pub async fn save_settings(
    Json(req): Json<SettingsPayload>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let mut s = crate::service::settings::load();
    if let Some(v) = req.auto_start { s.auto_start = v; }
    if let Some(v) = req.mode { s.mode = v; }
    if let Some(v) = req.port { s.port = v; }
    if let Some(v) = req.allow_lan { s.allow_lan = v; }
    if let Some(v) = req.system_proxy { s.system_proxy = v; }
    if let Some(v) = req.test_url { s.test_url = v; }
    if let Some(v) = req.web_auth { s.web_auth = v; }
    if let Some(v) = req.web_user {
        if !v.trim().is_empty() { s.web_user = v.trim().to_string(); }
    }
    if let Some(pw) = req.web_password {
        if !pw.is_empty() {
            s.web_password_hash = crate::service::auth::hash_password(&pw);
        }
    }
    crate::service::settings::save(&s).map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }))
    })?;
    // Apply auth changes immediately.
    crate::service::auth::init(&s);
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// POST /api/login — exchange credentials for a bearer token.
pub async fn login(
    Json(req): Json<LoginRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    if crate::service::auth::verify(&req.username, &req.password) {
        let token = crate::service::auth::issue_token();
        Ok(Json(serde_json::json!({ "status": "ok", "token": token })))
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse { error: "INVALID_CREDENTIALS".to_string() }),
        ))
    }
}

/// POST /api/logout — revoke the current bearer token.
pub async fn logout(
    headers: axum::http::HeaderMap,
) -> Json<serde_json::Value> {
    if let Some(tok) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        crate::service::auth::revoke(tok.trim());
    }
    Json(serde_json::json!({ "status": "ok" }))
}

/// POST /api/system/proxy/clear — immediately restore the OS system proxy.
pub async fn clear_system_proxy_api() -> Json<serde_json::Value> {
    match crate::proxy::system_proxy::disable() {
        Ok(()) => Json(serde_json::json!({ "status": "ok" })),
        Err(e) => Json(serde_json::json!({ "status": "error", "error": e.to_string() })),
    }
}

/// POST /api/system/proxy/apply {port} — immediately point the OS proxy at a port.
pub async fn apply_system_proxy_api(
    Json(req): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let port = req.get("port").and_then(|v| v.as_u64()).unwrap_or(6789) as u16;
    match crate::proxy::system_proxy::enable(port) {
        Ok(()) => Json(serde_json::json!({ "status": "ok", "port": port })),
        Err(e) => Json(serde_json::json!({ "status": "error", "error": e.to_string() })),
    }
}

// ============================================================
// Local proxy connectivity tests
// ============================================================

#[derive(Deserialize)]
pub struct LocalTestRequest {
    pub port: u16,
    #[serde(default)]
    pub target: Option<String>,
}

/// GET /api/test/ports — local forwarding ports to test
/// (main engine + running instances).
pub async fn list_test_ports() -> Json<serde_json::Value> {
    let mut out = Vec::new();
    let main_port = crate::proxy::pidfile::get("main")
        .map(|r| r.mixed_port)
        .unwrap_or(6789);
    out.push(serde_json::json!({
        "name": "主引擎",
        "kind": "main",
        "port": main_port,
        "running": crate::proxy::process::is_running(),
    }));
    for rec in crate::proxy::pidfile::list_running() {
        if rec.name == "main" { continue; }
        out.push(serde_json::json!({
            "name": rec.name,
            "kind": "instance",
            "port": rec.mixed_port,
            "running": true,
        }));
    }
    Json(serde_json::json!({ "ports": out }))
}

fn build_test_client(proxy_url: &str) -> reqwest::Result<reqwest::Client> {
    let proxy = reqwest::Proxy::all(proxy_url)?;
    reqwest::Client::builder()
        .proxy(proxy)
        .timeout(std::time::Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

async fn run_test(client: reqwest::Client, target: &str) -> serde_json::Value {
    let start = std::time::Instant::now();
    match client.get(target).send().await {
        Ok(resp) => {
            let ms = start.elapsed().as_millis() as u64;
            let status = resp.status().as_u16();
            let ok = (200..400).contains(&status);
            serde_json::json!({
                "ok": ok,
                "status": status,
                "ms": ms,
                "error": if ok { serde_json::Value::Null } else { serde_json::Value::String(format!("HTTP {}", status)) },
            })
        }
        Err(e) => {
            let ms = start.elapsed().as_millis() as u64;
            let msg = if e.is_timeout() { "超时".to_string() } else if e.is_connect() { "连接失败".to_string() } else { e.to_string() };
            serde_json::json!({ "ok": false, "status": 0, "ms": ms, "error": msg })
        }
    }
}

/// POST /api/test/local — test HTTP and SOCKS5 through a local port.
pub async fn test_local_proxy(
    Json(req): Json<LocalTestRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    if req.port == 0 {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse { error: "port required".to_string() })));
    }
    let target = req
        .target
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .unwrap_or_else(|| "https://www.gstatic.com/generate_204".to_string());

    let port = req.port;
    let http_result = match build_test_client(&format!("http://127.0.0.1:{}", port)) {
        Ok(c) => run_test(c, &target).await,
        Err(e) => serde_json::json!({ "ok": false, "status": 0, "ms": 0, "error": e.to_string() }),
    };
    let socks_result = match build_test_client(&format!("socks5h://127.0.0.1:{}", port)) {
        Ok(c) => run_test(c, &target).await,
        Err(e) => serde_json::json!({ "ok": false, "status": 0, "ms": 0, "error": e.to_string() }),
    };

    Ok(Json(serde_json::json!({
        "port": port,
        "target": target,
        "http": http_result,
        "socks": socks_result,
    })))
}

// ============================================================
// Logs and traffic
// ============================================================

pub async fn get_logs() -> Json<serde_json::Value> {
    let state = crate::proxy::manager::snapshot();
    let running = crate::proxy::process::is_running();
    let header = format!("[{}] engine={:?} running={}\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S"),
        state, running);
    Json(serde_json::json!({ "logs": format!("{}{}", header, crate::service::logbuf::dump()) }))
}

lazy_static::lazy_static! {
    /// Last cumulative (up, down) totals + sample time, for rate calculation.
    static ref TRAFFIC_PREV: std::sync::Mutex<(u64, u64, std::time::Instant)> =
        std::sync::Mutex::new((0, 0, std::time::Instant::now()));
}

pub async fn get_traffic() -> Json<serde_json::Value> {
    // The clash API exposes cumulative totals; derive the per-second rate by
    // diffing consecutive samples.
    match fetch_clash_connections(9191, "aurorabox-cli-9191").await {
        Some((up_total, down_total)) => {
            let mut prev = TRAFFIC_PREV.lock().unwrap();
            let now = std::time::Instant::now();
            let dt = now.duration_since(prev.2).as_secs_f64().max(0.2);
            let first = prev.0 == 0 && prev.1 == 0;
            let du = up_total.saturating_sub(prev.0) as f64 / dt;
            let dd = down_total.saturating_sub(prev.1) as f64 / dt;
            *prev = (up_total, down_total, now);
            if first {
                return Json(serde_json::json!({
                    "up": 0, "down": 0,
                    "upload_bytes": up_total, "download_bytes": down_total,
                }));
            }
            Json(serde_json::json!({
                "up": du as u64,
                "down": dd as u64,
                "upload_bytes": up_total,
                "download_bytes": down_total,
            }))
        }
        None => Json(serde_json::json!({
            "up": 0, "down": 0, "upload_bytes": 0, "download_bytes": 0,
        })),
    }
}

async fn fetch_clash_connections(api_port: u16, secret: &str) -> Option<(u64, u64)> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(1500))
        .build()
        .ok()?;
    let resp = client
        .get(format!("http://127.0.0.1:{}/connections", api_port))
        .header("Authorization", format!("Bearer {}", secret))
        .send()
        .await
        .ok()?;
    let v: serde_json::Value = resp.json().await.ok()?;
    let up = v.get("uploadTotal").and_then(|x| x.as_u64()).unwrap_or(0);
    let down = v.get("downloadTotal").and_then(|x| x.as_u64()).unwrap_or(0);
    Some((up, down))
}

// ============================================================
// Additional endpoints for full frontend compatibility
// ============================================================

pub async fn clear_error() -> Json<serde_json::Value> {
    let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::ClearFailure);
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn get_version() -> Json<serde_json::Value> {
    let version = crate::utils::sing_box::get_singbox_version().unwrap_or_else(|_| "unknown".to_string());
    Json(serde_json::json!({
        "version": version,
        "cli_version": env!("CARGO_PKG_VERSION"),
    }))
}

pub async fn get_paths() -> Json<serde_json::Value> {
    let config_dir = crate::core::config_dir();
    Json(serde_json::json!({
        "config_dir": config_dir,
        "data_dir": config_dir,
        "log_dir": config_dir,
    }))
}

pub async fn fetch_subscription(
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let url = req.get("url").and_then(|v| v.as_str()).unwrap_or("");
    if url.is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse { error: "url required".to_string() })));
    }
    // Fetch the subscription config via HTTP
    match reqwest::get(url).await {
        Ok(resp) => match resp.text().await {
            Ok(body) => {
                // Store in DB
                let db_path = crate::db::db_path();
                let conn = crate::db::open(&db_path).map_err(|e| (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e.to_string() }),
                ))?;
                let identifier = uuid::Uuid::new_v4().to_string();
                let name = url.split('/').last().unwrap_or("subscription");
                crate::db::queries::insert_subscription(&conn, &identifier, url, name).map_err(|e| (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e.to_string() }),
                ))?;
                crate::db::queries::update_subscription_config(&conn, &identifier, &body).map_err(|e| (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e.to_string() }),
                ))?;
                Ok(Json(serde_json::json!({ "status": "ok", "identifier": identifier, "config": body })))
            }
            Err(e) => Err((StatusCode::BAD_GATEWAY, Json(ErrorResponse { error: e.to_string() }))),
        },
        Err(e) => Err((StatusCode::BAD_GATEWAY, Json(ErrorResponse { error: e.to_string() }))),
    }
}

#[derive(Deserialize)]
pub struct ProxyTestRequest {
    /// Only test these proxy identifiers; omit to test all.
    #[serde(default)]
    pub identifiers: Option<Vec<String>>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Temporarily launched sing-box used for node tests when the main engine
/// is not running. Killed and cleaned up on drop.
struct TestEngine {
    child: std::process::Child,
    api_port: u16,
    secret: String,
    config_path: String,
}

impl Drop for TestEngine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.config_path);
        log::info!("test engine stopped (api port {})", self.api_port);
    }
}

fn start_test_engine(valid: &[serde_json::Value]) -> anyhow::Result<TestEngine> {
    let singbox = crate::utils::sing_box::sing_box_path();
    if singbox == "sing-box" && !std::path::Path::new(&singbox).exists() {
        // try PATH lookup
    }
    let mixed_port = crate::core::instances::find_free_port(39100, &[]);
    let api_port = crate::core::instances::find_free_port(39200, &[mixed_port]);
    let secret = "aurorabox-test";

    let mut outbounds: Vec<serde_json::Value> = valid.to_vec();
    outbounds.push(serde_json::json!({"type":"direct","tag":"direct"}));

    let config = serde_json::json!({
        "log": { "level": "warn", "timestamp": true },
        "dns": {
            "servers": [{ "tag": "system", "type": "udp", "server": "223.5.5.5", "server_port": 53 }],
            "final": "system"
        },
        "inbounds": [{ "type": "mixed", "tag": "mixed-in", "listen": "127.0.0.1", "listen_port": mixed_port }],
        "outbounds": outbounds,
        "route": {
            "final": "direct",
            "auto_detect_interface": true,
            "default_domain_resolver": "system"
        },
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{}", api_port),
                "secret": secret
            }
        }
    });

    let config_path = format!("{}/test-engine-{}.json", crate::core::config_dir(), std::process::id());
    std::fs::create_dir_all(crate::core::config_dir())?;
    std::fs::write(&config_path, serde_json::to_string_pretty(&config)?)?;

    let mut child = std::process::Command::new(&singbox)
        .args(["run", "-c", &config_path, "--disable-color"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("无法启动测试引擎（请先安装 sing-box: aurorabox install）: {}", e))?;

    // Wait for the clash API to come up
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", api_port)).is_ok() {
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&config_path);
            anyhow::bail!("测试引擎启动超时");
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }

    Ok(TestEngine { child, api_port, secret: secret.to_string(), config_path })
}

/// POST /api/proxies/test — per-node latency/connectivity test.
/// Works standalone: if the main engine is running its clash API is used,
/// otherwise a temporary single-purpose sing-box is launched and destroyed.
pub async fn test_proxies(
    Json(req): Json<ProxyTestRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let url = req
        .url
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .unwrap_or_else(|| "https://www.gstatic.com/generate_204".to_string());
    let timeout_ms = req.timeout_ms.unwrap_or(5000).clamp(1000, 15000);

    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
    ))?;
    let mut servers = crate::db::queries::get_all_proxy_servers(&conn).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() }),
    ))?;
    if let Some(ids) = &req.identifiers {
        servers.retain(|s| ids.iter().any(|id| id == &s.identifier));
    }

    // Build outbounds and pre-classify invalid nodes
    let mut valid: Vec<(String, String, serde_json::Value)> = Vec::new(); // (identifier, tag, outbound)
    let mut invalid_results: Vec<serde_json::Value> = Vec::new();
    for server in &servers {
        let tag = format!(
            "{}-{}",
            server.proxy_type,
            &server.identifier[..server.identifier.len().min(8)]
        );
        match crate::core::outbound::build_outbound(server) {
            Ok(ob) => match crate::core::merger::servers::validate_outbound(&ob) {
                Ok(()) => valid.push((server.identifier.clone(), tag, ob)),
                Err(reason) => invalid_results.push(serde_json::json!({
                    "identifier": server.identifier, "tag": tag, "ok": false, "error": reason,
                })),
            },
            Err(e) => invalid_results.push(serde_json::json!({
                "identifier": server.identifier, "tag": tag, "ok": false, "error": e.to_string(),
            })),
        }
    }

    if valid.is_empty() {
        return Ok(Json(serde_json::json!({
            "results": invalid_results,
            "tested": invalid_results.len(),
            "url": url,
            "timeout_ms": timeout_ms,
        })));
    }

    // Engine endpoint: main engine if running, else a temporary one
    let main_running = crate::proxy::process::is_running();
    let _test_engine;
    let (api_port, secret): (u16, String) = if main_running {
        (9191, "aurorabox-cli-9191".to_string())
    } else {
        let obs: Vec<serde_json::Value> = valid.iter().map(|(_, _, ob)| ob.clone()).collect();
        match start_test_engine(&obs) {
            Ok(te) => {
                let api_port = te.api_port;
                let secret = te.secret.clone();
                _test_engine = te;
                (api_port, secret)
            }
            Err(e) => {
                return Err((StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() })));
            }
        }
    };

    let mut set = tokio::task::JoinSet::new();
    for (identifier, tag, _) in &valid {
        let identifier = identifier.clone();
        let tag = tag.clone();
        let url = url.clone();
        let secret = secret.clone();
        set.spawn(async move {
            let result = delay_test(api_port, &secret, &tag, &url, timeout_ms).await;
            (identifier, tag, result)
        });
    }

    let mut results = invalid_results;
    while let Some(joined) = set.join_next().await {
        if let Ok((identifier, tag, result)) = joined {
            match result {
                Ok(ms) => results.push(serde_json::json!({
                    "identifier": identifier, "tag": tag, "ok": true, "delay_ms": ms,
                })),
                Err(e) => results.push(serde_json::json!({
                    "identifier": identifier, "tag": tag, "ok": false, "error": e,
                })),
            }
        }
    }

    Ok(Json(serde_json::json!({
        "results": results,
        "tested": results.len(),
        "url": url,
        "timeout_ms": timeout_ms,
        "used_temp_engine": !main_running,
    })))
}

async fn delay_test(api_port: u16, secret: &str, tag: &str, url: &str, timeout_ms: u64) -> Result<u64, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms + 1500))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(format!(
            "http://127.0.0.1:{}/proxies/{}/delay",
            api_port,
            urlencoding::encode(tag)
        ))
        .query(&[
            ("timeout", timeout_ms.to_string()),
            ("url", url.to_string()),
        ])
        .header("Authorization", format!("Bearer {}", secret))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() { "超时".to_string() } else { e.to_string() }
        })?;
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    if let Some(d) = body.get("delay").and_then(|v| v.as_u64()) {
        Ok(d)
    } else {
        let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("测速失败");
        let friendly = match msg {
            "Resource not found" => "节点未加载（配置无效，已跳过）",
            m if m.contains("An error occurred in the delay test") => "连接失败/超时",
            m => m,
        };
        Err(friendly.to_string())
    }
}

pub async fn port_check() -> Json<serde_json::Value> {
    let port: u16 = 6789;
    let available = std::net::TcpStream::connect(("127.0.0.1", port)).is_err();
    Json(serde_json::json!({
        "available": available,
        "port": port,
        "pids": [],
        "port_occupied": !available,
    }))
}

pub async fn kill_orphans() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "success": true, "port_released": true }))
}

pub async fn get_lan_ip() -> Json<serde_json::Value> {
    let ip = local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string());
    Json(serde_json::json!({ "ip": ip }))
}

pub async fn ping_google() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": false, "note": "Not implemented" }))
}

pub async fn check_captive() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": 0 }))
}

pub async fn captive_url() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "url": "" }))
}

#[derive(Deserialize)]
pub struct OpenUrlRequest {
    pub url: Option<String>,
}

pub async fn open_url(Json(req): Json<OpenUrlRequest>) -> Json<serde_json::Value> {
    if let Some(url) = req.url {
        let _ = webbrowser::open(&url);
    }
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn get_optimal_dns() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "server": "119.29.29.29" }))
}

pub async fn start_chain(
    Json(_req): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "port": 0, "note": "Chain proxy not supported in web mode" }))
}

pub async fn stop_chain() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn pending_deep_link() -> Json<serde_json::Value> {
    Json(serde_json::json!(null))
}

pub async fn verify_deep_link(
    Json(_req): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "valid": false }))
}

pub async fn engine_probe() -> Json<serde_json::Value> {
    let found = crate::utils::sing_box::sing_box_path();
    let exists = std::path::Path::new(&found).exists() || which_singbox(&found);
    let version = if exists {
        crate::utils::sing_box::get_singbox_version().unwrap_or_else(|_| "unknown".into())
    } else {
        "not installed".to_string()
    };
    Json(serde_json::json!({ "status": if exists { "ok" } else { "missing" }, "path": found, "version": version }))
}

fn which_singbox(path: &str) -> bool {
    if std::path::Path::new(path).exists() {
        return true;
    }
    std::env::var("PATH")
        .map(|p| p.split(':').any(|d| std::path::Path::new(d).join(path).exists()))
        .unwrap_or(false)
}

pub async fn engine_install() -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    // Already installed? Verify the binary actually runs.
    let current = crate::utils::sing_box::sing_box_path();
    if which_singbox(&current) {
        return Ok(Json(serde_json::json!({ "status": "ok", "already": true, "path": current })));
    }

    // Download into the cache dir. Use an environment-overridable mirror
    // (helps in CN networks): SING_BOX_DOWNLOAD_URL_TEMPLATE=.../{platform}.tar.gz
    let target_dir = {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".to_string());
        format!("{}/.local/share/aurorabox/bin", home)
    };
    let version = std::env::var("SING_BOX_VERSION").unwrap_or_else(|_| "1.13.13".to_string());

    // Run the (blocking) download on a worker thread so we don't stall the runtime
    let result = tokio::task::spawn_blocking(move || {
        crate::utils::sing_box::download_singbox(&version, &target_dir)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() })))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: format!("sing-box download failed: {}", e) })))?;

    let _ = result;
    let installed = crate::utils::sing_box::sing_box_path();
    Ok(Json(serde_json::json!({ "status": "ok", "path": installed })))
}

#[derive(Deserialize)]
pub struct ConfigPathQuery {
    pub path: Option<String>,
}

pub async fn get_config_file(
    Query(q): axum::extract::Query<ConfigPathQuery>,
) -> Result<String, (StatusCode, Json<ErrorResponse>)> {
    let path = q.path.unwrap_or_default();
    let config_dir = crate::core::config_dir();
    // Prevent directory traversal
    let canonical_base = std::fs::canonicalize(&config_dir).unwrap_or_else(|_| std::path::PathBuf::from(&config_dir));
    let full_path = std::path::Path::new(&config_dir).join(path.trim_start_matches('/'));
    let resolved = std::fs::canonicalize(&full_path);
    match resolved {
        Ok(p) if p.starts_with(&canonical_base) && p.exists() => {
            std::fs::read_to_string(&p).map_err(|e| (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse { error: e.to_string() }),
            ))
        }
        _ => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { error: "File not found".to_string() }),
        )),
    }
}

pub async fn set_theme() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

#[derive(Deserialize)]
pub struct DbQuery {
    pub sql: String,
    pub bindings: Option<Vec<serde_json::Value>>,
}

/// Convert JSON values into rusqlite params (dynamic binding).
/// Supports NULL / bool / int / float / string; everything else falls
/// back to its JSON string representation.
fn json_bindings(req: &DbQuery) -> Vec<rusqlite::types::Value> {
    req.bindings
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|v| match v {
            serde_json::Value::Null => rusqlite::types::Value::Null,
            serde_json::Value::Bool(b) => rusqlite::types::Value::Integer(if *b { 1 } else { 0 }),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    rusqlite::types::Value::Integer(i)
                } else if let Some(f) = n.as_f64() {
                    rusqlite::types::Value::Real(f)
                } else {
                    rusqlite::types::Value::Text(n.to_string())
                }
            }
            serde_json::Value::String(s) => rusqlite::types::Value::Text(s.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        })
        .collect()
}

pub async fn db_execute(
    Json(req): Json<DbQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse { error: e.to_string() }),
    ))?;
    let params = json_bindings(&req);
    let sql_upper = req.sql.trim().to_uppercase();
    // SELECT queries need query_map, not execute
    if sql_upper.starts_with("SELECT") || sql_upper.starts_with("PRAGMA") || sql_upper.starts_with("EXPLAIN") {
        let mut stmt = conn.prepare(&req.sql).map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        ))?;
        let count = stmt.query_map(rusqlite::params_from_iter(params), |_| Ok(())).map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        ))?.count();
        Ok(Json(serde_json::json!({ "rowsAffected": count, "lastInsertId": 0 })))
    } else {
        let rows_affected = conn.execute(&req.sql, rusqlite::params_from_iter(params)).map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e.to_string() }),
        ))?;
        let last_insert_id = conn.last_insert_rowid();
        Ok(Json(serde_json::json!({ "rowsAffected": rows_affected, "lastInsertId": last_insert_id })))
    }
}

pub async fn db_select(
    Json(req): Json<DbQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let db_path = crate::db::db_path();
    let conn = crate::db::open(&db_path).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse { error: e.to_string() }),
    ))?;
    let params = json_bindings(&req);
    let mut stmt = conn.prepare(&req.sql).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse { error: e.to_string() }),
    ))?;

    // Get column names
    let col_count = stmt.column_count();
    let col_names: Vec<String> = (0..col_count)
        .map(|i| stmt.column_name(i).unwrap_or("?").to_string())
        .collect();

    let rows: Vec<serde_json::Value> = stmt.query_map(rusqlite::params_from_iter(params), |row| {
        let mut map = serde_json::Map::new();
        for (i, name) in col_names.iter().enumerate() {
            // Try different types
            if let Ok(v) = row.get::<_, i64>(i) {
                map.insert(name.clone(), serde_json::Value::Number(v.into()));
            } else if let Ok(v) = row.get::<_, f64>(i) {
                if let Some(n) = serde_json::Number::from_f64(v) {
                    map.insert(name.clone(), serde_json::Value::Number(n));
                }
            } else if let Ok(v) = row.get::<_, String>(i) {
                map.insert(name.clone(), serde_json::Value::String(v));
            } else {
                let v: Option<String> = row.get(i).ok().flatten();
                if let Some(s) = v {
                    map.insert(name.clone(), serde_json::Value::String(s));
                } else {
                    map.insert(name.clone(), serde_json::Value::Null);
                }
            }
        }
        Ok(serde_json::Value::Object(map))
    }).map_err(|e| (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse { error: e.to_string() }),
    ))?
    .filter_map(|r| r.ok())
    .collect();
    Ok(Json(serde_json::json!(rows)))
}
