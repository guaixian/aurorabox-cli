pub mod auth;
pub mod handlers;
pub mod settings;
pub mod logbuf;
pub mod router;
pub mod static_files;

/// Start the web server on the given host and port
pub async fn start_web_server(host: &str, port: u16) -> anyhow::Result<()> {
    // Self-heal a stale system proxy (e.g. the previous process was killed
    // while the engine had set it, leaving traffic pointed at a dead port).
    if !crate::proxy::process::is_running() {
        if let Err(e) = crate::proxy::system_proxy::disable() {
            log::debug!("could not clear stale system proxy: {}", e);
        }
    }

    // Load settings and initialize web authentication.
    let s = settings::load();
    auth::init(&s);
    auth::override_with_env();

    // Attach log tailers for engines that survived a web restart, so their
    // logs keep flowing into the UI buffer.
    for rec in crate::proxy::pidfile::list_running() {
        if crate::proxy::pidfile::pid_alive(rec.pid) {
            let path = crate::proxy::process::engine_log_path(&rec.name);
            crate::proxy::monitor::start_monitor_file(rec.pid, &path);
        }
    }

    // Auto-start the engine if requested in settings.
    if s.auto_start && !crate::proxy::process::is_running() {
        let s2 = s.clone();
        tokio::spawn(async move {
            log::info!("auto_start: launching engine (mode={}, port={})", s2.mode, s2.port);
            let tun = s2.mode == "tun";
            let config_path = match crate::core::generate_and_write_config_full(
                &s2.mode, tun, None, None, s2.port, 9191, s2.allow_lan,
            ) {
                Ok(p) => p,
                Err(e) => { log::error!("auto_start: config failed: {}", e); return; }
            };
            let mode = if tun {
                crate::proxy::ProxyMode::Tun
            } else if s2.system_proxy {
                crate::proxy::ProxyMode::System
            } else {
                crate::proxy::ProxyMode::Manual
            };
            let _ = crate::proxy::manager::transition(
                crate::proxy::manager::Intent::Start { mode: s2.mode.clone() },
            );
            if let Err(e) = crate::proxy::process::start_singbox_named(
                "main", &config_path, mode, s2.port, 9191, &s2.mode,
            ) {
                log::error!("auto_start: spawn failed: {}", e);
                let _ = crate::proxy::manager::transition(
                    crate::proxy::manager::Intent::Fail { reason: e.to_string() },
                );
                return;
            }
            if crate::proxy::readiness::wait_ready(std::time::Duration::from_secs(20)).await {
                let _ = crate::proxy::manager::transition(crate::proxy::manager::Intent::MarkRunning);
                if let Some(mut rec) = crate::proxy::pidfile::get("main") {
                    rec.config_path = config_path.clone();
                    crate::proxy::pidfile::register(rec);
                }
                log::info!("auto_start: engine is running");
            } else {
                log::error!("auto_start: engine failed to become ready");
            }
        });
    }

    let app = router::create_router();
    let addr = format!("{}:{}", host, port);

    log::info!("Starting web server on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}
