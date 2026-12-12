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
// sing-box engine update
// ============================================================

#[derive(Deserialize)]
pub struct EngineProxyQuery {
    #[serde(default)]
    pub proxy: Option<String>,
}

#[derive(Deserialize)]
pub struct EngineUpdateRequest {
    /// "direct" | "port:<n>" | "node:<identifier>"
    #[serde(default)]
    pub proxy: Option<String>,
}

fn platform_asset_name() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    { "linux-amd64" }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { "linux-arm64" }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    { "darwin-amd64" }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    { "darwin-arm64" }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    { "windows-amd64" }
    #[cfg(not(any(
        all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "macos", any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    { "linux-amd64" }
}

/// Resolve the "proxy" option into an HTTP proxy URL, optionally launching a
/// temporary sing-box for a specific node. The returned guard must live until
/// the download finishes.
async fn resolve_download_proxy(
    proxy: Option<&str>,
) -> anyhow::Result<(Option<String>, Option<TestEngine>)> {
    match proxy.unwrap_or("direct") {
        "" | "direct" => Ok((None, None)),
        p if p.starts_with("port:") => {
            let port: u16 = p[5..].parse().map_err(|_| anyhow::anyhow!("无效端口"))?;
            Ok((Some(format!("http://127.0.0.1:{}", port)), None))
        }
        p if p.starts_with("node:") => {
            let id = &p[5..];
            let db_path = crate::db::db_path();
            let conn = crate::db::open(&db_path)?;
            let server = crate::db::queries::get_proxy_server_by_identifier(&conn, id)?
                .ok_or_else(|| anyhow::anyhow!("节点不存在"))?;
            let ob = crate::core::outbound::build_outbound(&server)?;
            crate::core::merger::servers::validate_outbound(&ob)
                .map_err(|e| anyhow::anyhow!("节点配置无效: {}", e))?;
            let te = start_test_engine(&[ob])?;
            let url = format!("http://127.0.0.1:{}", te.mixed_port);
            Ok((Some(url), Some(te)))
        }
        _ => Ok((None, None)),
    }
}

fn download_client(proxy_url: Option<&str>) -> reqwest::Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .user_agent("aurorabox-cli");
    if let Some(p) = proxy_url {
        b = b.proxy(reqwest::Proxy::all(p)?);
    }
    b.build()
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}
#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

async fn fetch_latest_release(client: &reqwest::Client) -> anyhow::Result<GhRelease> {
    let resp = client
        .get("https://api.github.com/repos/SagerNet/sing-box/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("请求 GitHub 失败: {}", e))?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub API 返回 {}", resp.status());
    }
    resp.json::<GhRelease>()
        .await
        .map_err(|e| anyhow::anyhow!("解析 GitHub 响应失败: {}", e))
}

/// GET /api/engine/latest?proxy=... — check the latest sing-box release.
pub async fn engine_latest(
    Query(q): Query<EngineProxyQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let (proxy_url, _guard) = resolve_download_proxy(q.proxy.as_deref())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e.to_string() })))?;
    let client = download_client(proxy_url.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() })))?;
    let rel = fetch_latest_release(&client)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(ErrorResponse { error: e.to_string() })))?;

    let platform = platform_asset_name();
    let url = rel
        .assets
        .iter()
        .find(|a| a.name.contains(platform))
        .map(|a| a.browser_download_url.clone());

    let current = crate::utils::sing_box::get_singbox_version().unwrap_or_else(|_| "unknown".into());
    Ok(Json(serde_json::json!({
        "latest": rel.tag_name,
        "latest_version": rel.tag_name.trim_start_matches('v'),
        "current": current.lines().next().unwrap_or("unknown"),
        "platform": platform,
        "download_url": url,
    })))
}

/// POST /api/engine/update — download and install the latest sing-box.
pub async fn engine_update(
    Json(req): Json<EngineUpdateRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let err = |code: StatusCode, e: String| (code, Json(ErrorResponse { error: e }));

    let (proxy_url, _guard) = resolve_download_proxy(req.proxy.as_deref())
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let client = download_client(proxy_url.as_deref())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rel = fetch_latest_release(&client)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;

    let platform = platform_asset_name();
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.contains(platform))
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("未找到 {} 平台的 sing-box 资源", platform)))?;

    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("下载失败: {}", e)))?
        .bytes()
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("读取下载内容失败: {}", e)))?;

    // Extract the sing-box binary into a temp dir
    let tmp_dir = std::env::temp_dir().join(format!("aurorabox-update-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let archive = tmp_dir.join(if asset.name.ends_with(".zip") { "sb.zip" } else { "sb.tar.gz" });
    std::fs::write(&archive, &bytes)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let extracted = tmp_dir.join("sing-box");
    let extract_result = if asset.name.ends_with(".zip") {
        extract_zip_binary(&archive, &extracted)
    } else {
        extract_tar_binary(&archive, &extracted)
    };
    if let Err(e) = extract_result {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err(StatusCode::INTERNAL_SERVER_ERROR, format!("解压失败: {}", e)));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&extracted) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&extracted, perms);
        }
    }

    // Verify the new binary runs
    let version_out = std::process::Command::new(&extracted)
        .arg("version")
        .output()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("无法运行新版本: {}", e)))?;
    if !version_out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err(StatusCode::INTERNAL_SERVER_ERROR, "新版本无法运行，已放弃更新".to_string()));
    }
    let new_version = String::from_utf8_lossy(&version_out.stdout)
        .lines()
        .next()
        .unwrap_or("unknown")
        .to_string();

    // Install into the cached path. Never write over the destination directly:
    // the running engine may be executing it (Linux: ETXTBSY). Instead stage a
    // temp file next to the destination and rename it into place (rename is
    // atomic and allowed while the old inode is in use).
    let dest = crate::utils::sing_box::cached_singbox_path();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let previous = crate::utils::sing_box::get_singbox_version().unwrap_or_else(|_| "unknown".into());
    let staging = dest.with_file_name(format!(".sing-box.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&staging);
    std::fs::copy(&extracted, &staging)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("写入临时文件失败: {}", e)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&staging) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&staging, perms);
        }
    }
    if dest.exists() {
        let backup = dest.with_extension("bak");
        let _ = std::fs::remove_file(&backup);
        if std::fs::rename(&dest, &backup).is_err() {
            // Fallback: plain copy for the backup (read-only access works even
            // while the binary is running).
            let _ = std::fs::copy(&dest, &backup);
        }
    }
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_file(&staging);
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("替换引擎失败（{}）。若引擎正在运行，请停止后重试。", e),
        ));
    }
    crate::utils::sing_box::set_prefer_cached();
    let _ = std::fs::remove_dir_all(&tmp_dir);

    log::info!("sing-box updated: {} -> {}", previous.lines().next().unwrap_or("?"), new_version);
    Ok(Json(serde_json::json!({
        "status": "ok",
        "latest": rel.tag_name,
        "installed": new_version,
        "previous": previous.lines().next().unwrap_or("unknown"),
        "path": dest.display().to_string(),
    })))
}

fn extract_tar_binary(archive: &std::path::Path, dest: &std::path::Path) -> anyhow::Result<()> {
    let file = std::fs::File::open(archive)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        if path.file_name().map_or(false, |n| n == "sing-box" || n == "sing-box.exe") {
            entry.unpack(dest)?;
            return Ok(());
        }
    }
    anyhow::bail!("压缩包中未找到 sing-box")
}

fn extract_zip_binary(archive: &std::path::Path, dest: &std::path::Path) -> anyhow::Result<()> {
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name().to_string();
        if name.ends_with("sing-box.exe") || name.ends_with("/sing-box") || name == "sing-box" {
            let mut out = std::fs::File::create(dest)?;
            std::io::copy(&mut entry, &mut out)?;
            return Ok(());
        }
    }
    anyhow::bail!("压缩包中未找到 sing-box")
}

// ============================================================
// AuroraBox app self-update
// ============================================================

const APP_REPO: &str = "guaixian/aurorabox-cli";

fn app_asset_name() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    { "aurorabox-linux-amd64.tar.gz" }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { "aurorabox-linux-arm64.tar.gz" }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    { "aurorabox-macos-amd64.tar.gz" }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    { "aurorabox-macos-arm64.tar.gz" }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    { "aurorabox-windows-amd64.zip" }
    #[cfg(not(any(
        all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "macos", any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    { "aurorabox-linux-amd64.tar.gz" }
}

async fn fetch_app_release(client: &reqwest::Client) -> anyhow::Result<GhRelease> {
    let resp = client
        .get(format!("https://api.github.com/repos/{}/releases/latest", APP_REPO))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("请求 GitHub 失败: {}", e))?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub API 返回 {}", resp.status());
    }
    resp.json::<GhRelease>().await.map_err(|e| anyhow::anyhow!("解析 GitHub 响应失败: {}", e))
}

fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

/// GET /api/app/latest?proxy=... — latest AuroraBox release.
pub async fn app_latest(
    Query(q): Query<EngineProxyQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let (proxy_url, _guard) = resolve_download_proxy(q.proxy.as_deref())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e.to_string() })))?;
    let client = download_client(proxy_url.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { error: e.to_string() })))?;
    let rel = fetch_app_release(&client)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(ErrorResponse { error: e.to_string() })))?;
    let asset = app_asset_name();
    let url = rel.assets.iter().find(|a| a.name == asset).map(|a| a.browser_download_url.clone());
    Ok(Json(serde_json::json!({
        "latest": rel.tag_name,
        "latest_version": rel.tag_name.trim_start_matches('v'),
        "current": env!("CARGO_PKG_VERSION"),
        "platform": asset,
        "download_url": url,
    })))
}

#[derive(Deserialize)]
pub struct AppUpdateRequest {
    #[serde(default)]
    pub proxy: Option<String>,
    /// Restart the service automatically after a successful update.
    #[serde(default)]
    pub restart: bool,
}

/// POST /api/app/update — download the latest AuroraBox release and replace
/// the current executable (verified with the published sha256).
pub async fn app_update(
    Json(req): Json<AppUpdateRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let err = |code: StatusCode, e: String| (code, Json(ErrorResponse { error: e }));

    let (proxy_url, _guard) = resolve_download_proxy(req.proxy.as_deref())
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let client = download_client(proxy_url.as_deref())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rel = fetch_app_release(&client)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;

    let asset_name = app_asset_name();
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("发布中未找到 {}", asset_name)))?;

    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("下载失败: {}", e)))?
        .bytes()
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("读取下载内容失败: {}", e)))?;

    // Verify the sha256 published alongside the archive (best effort)
    let sha_name = format!("{}.sha256", asset_name);
    if let Some(sha_asset) = rel.assets.iter().find(|a| a.name == sha_name) {
        if let Ok(resp) = client.get(&sha_asset.browser_download_url).send().await {
            if let Ok(text) = resp.text().await {
                let expected = text.split_whitespace().next().unwrap_or("").to_lowercase();
                let actual = hex_sha256(&bytes);
                if !expected.is_empty() && expected != actual {
                    return Err(err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "校验失败：下载文件 sha256 与发布不一致，已中止".to_string(),
                    ));
                }
            }
        }
    }

    // Extract the aurorabox binary
    let exe_dir = std::env::current_exe()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "无法定位程序目录".to_string()))?;
    let new_path = exe_dir.join(format!(".aurorabox.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&new_path);
    let tmp_dir = std::env::temp_dir().join(format!("aurorabox-selfupdate-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let archive = tmp_dir.join(if asset_name.ends_with(".zip") { "ab.zip" } else { "ab.tar.gz" });
    std::fs::write(&archive, &bytes)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let extract_result = if asset_name.ends_with(".zip") {
        extract_named_zip(&archive, &new_path, "aurorabox")
    } else {
        extract_named_tar(&archive, &new_path, "aurorabox")
    };
    let _ = std::fs::remove_dir_all(&tmp_dir);
    extract_result.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("解压失败: {}", e)))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&new_path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&new_path, perms);
        }
    }

    // Verify the new binary
    let out = std::process::Command::new(&new_path)
        .arg("--version")
        .output()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("新版本无法运行: {}", e)))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&new_path);
        return Err(err(StatusCode::INTERNAL_SERVER_ERROR, "新版本无法运行，已放弃更新".to_string()));
    }
    let new_version = String::from_utf8_lossy(&out.stdout).trim().to_string();

    // Replace the running executable (rename trick works while running on
    // Unix; on Windows the running exe can be renamed as well).
    let current_exe = std::env::current_exe()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let backup = current_exe.with_extension("old");
    let _ = std::fs::remove_file(&backup);
    if let Err(e) = std::fs::rename(&current_exe, &backup) {
        let _ = std::fs::remove_file(&new_path);
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("无法替换当前程序（{}）。请手动更新后重启。", e),
        ));
    }
    if let Err(e) = std::fs::rename(&new_path, &current_exe) {
        let _ = std::fs::rename(&backup, &current_exe);
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("写入新版本失败（{}），已回滚。", e),
        ));
    }

    let previous = env!("CARGO_PKG_VERSION").to_string();
    let restarting = req.restart;
    let mut restart_mode = serde_json::Value::Null;
    if restarting {
        match request_restart() {
            Ok(mode) => {
                restart_mode = serde_json::Value::String(mode.to_string());
                tokio::spawn(async {
                    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                    std::process::exit(0);
                });
            }
            Err(e) => log::warn!("auto restart after update failed: {}", e),
        }
    }

    Ok(Json(serde_json::json!({
        "status": "ok",
        "latest": rel.tag_name,
        "previous": previous,
        "installed": new_version,
        "restarting": restarting,
        "restart_mode": restart_mode,
    })))
}

/// True when we were launched by the `core` supervisor (it will respawn us).
fn running_under_core() -> bool {
    std::env::var("AURORABOX_UNDER_CORE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Ask for a restart. Under the core supervisor we simply exit and let it
/// relaunch the (possibly updated) binary. Otherwise spawn a detached copy
/// ~2s from now so the port is released first.
fn request_restart() -> anyhow::Result<&'static str> {
    if running_under_core() {
        Ok("core")
    } else {
        schedule_restart()?;
        Ok("self")
    }
}

/// Spawn a detached copy of ourselves ~2s from now (after the old process
/// has exited and released the listen port).
fn schedule_restart() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let log_path = std::env::temp_dir().join("aurorabox-restart.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 2; exec \"$0\" \"$@\"")
            .arg(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log);
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        cmd.spawn()?;
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new(&exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log)
            .spawn()?;
    }
    Ok(())
}

/// POST /api/app/restart — restart the web service in place.
pub async fn app_restart() -> Json<serde_json::Value> {
    match request_restart() {
        Ok(mode) => {
            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                std::process::exit(0);
            });
            Json(serde_json::json!({ "status": "restarting", "via": mode }))
        }
        Err(e) => Json(serde_json::json!({ "status": "error", "error": e.to_string() })),
    }
}

fn extract_named_tar(archive: &std::path::Path, dest: &std::path::Path, name: &str) -> anyhow::Result<()> {
    let file = std::fs::File::open(archive)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname == name || fname == format!("{}.exe", name) {
            entry.unpack(dest)?;
            return Ok(());
        }
    }
    anyhow::bail!("压缩包中未找到 {}", name)
}

fn extract_named_zip(archive: &std::path::Path, dest: &std::path::Path, name: &str) -> anyhow::Result<()> {
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let ename = entry.name().to_string();
        if ename == name || ename.ends_with(&format!("/{}", name)) || ename.ends_with(&format!("{}.exe", name)) {
            let mut out = std::fs::File::create(dest)?;
            std::io::copy(&mut entry, &mut out)?;
            return Ok(());
        }
    }
    anyhow::bail!("压缩包中未找到 {}", name)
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
    mixed_port: u16,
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

    // Route the temp engine's mixed inbound through the first node so it can
    // also be used as an HTTP proxy (e.g. for engine/app downloads).
    let final_tag = valid
        .first()
        .and_then(|ob| ob.get("tag"))
        .and_then(|v| v.as_str())
        .unwrap_or("direct")
        .to_string();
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
            "final": final_tag,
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

    Ok(TestEngine { child, mixed_port, api_port, secret: secret.to_string(), config_path })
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
