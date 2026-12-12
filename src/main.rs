use clap::Parser;

mod supervisor;

use aurorabox_cli::{cli, core, db, proxy, utils};
#[cfg(feature = "web-server")]
use aurorabox_cli::service;

use cli::Commands;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let cli = cli::Cli::parse();

    match cli.command {
        Commands::Core { host, port } => {
            supervisor::run_core(&host, port)?;
        }

        Commands::Web { port, host } => {
            #[cfg(feature = "web-server")]
            {
                let rt = tokio::runtime::Runtime::new()?;
                rt.block_on(async {
                    service::start_web_server(&host, port).await
                })?;
            }
            #[cfg(not(feature = "web-server"))]
            {
                log::error!("Web server feature is not enabled. Rebuild with --features web-server");
                std::process::exit(1);
            }
        }

        Commands::Start {
            mode,
            subscription,
            proxy_ids,
            config_dir,
            web_server,
            port,
            daemon,
            no_system_proxy,
        } => {
            // Daemonize BEFORE creating the tokio runtime: fork() in a
            // process that already has async-executor threads would leave
            // the child with a broken runtime (only the calling thread
            // survives fork). We fork early, then run everything in the child.
            if daemon {
                #[cfg(unix)]
                {
                    // Pre-register the daemon intent so the parent knows the
                    // child is working (memory state isn't shared across fork).
                    proxy::pidfile::register(proxy::pidfile::InstanceRecord {
                        name: "main".to_string(),
                        pid: std::process::id(),
                        config_path: String::new(),
                        mixed_port: 6789,
                        api_port: 9191,
                        mode: mode.to_mode_str().to_string(),
                        started_at: chrono::Utc::now().timestamp(),
                    });

                    let pid = unsafe { libc::fork() };
                    if pid < 0 {
                        anyhow::bail!("fork failed");
                    }
                    if pid > 0 {
                        // Parent: poll the pidfile — the child replaces the
                        // placeholder record's config_path with the real one
                        // once sing-box is up. Also verify the API port opens.
                        let mut ok = false;
                        for _ in 0..50 {
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            if let Some(rec) = proxy::pidfile::get("main") {
                                if !rec.config_path.is_empty() {
                                    ok = true;
                                    break;
                                }
                            }
                        }
                        // Also probe the clash API port as confirmation
                        if ok {
                            for _ in 0..20 {
                                if std::net::TcpStream::connect(("127.0.0.1", 9191)).is_ok() {
                                    println!("Daemon started (sing-box running in background)");
                                    println!("Proxy: http://127.0.0.1:6789 / socks5://127.0.0.1:6789");
                                    std::process::exit(0);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(250));
                            }
                            println!("Daemon started");
                            std::process::exit(0);
                        } else {
                            eprintln!("Daemon failed to become ready in time. Run `aurorabox status` for details.");
                            std::process::exit(1);
                        }
                    }
                    // Child: detach from terminal
                    unsafe { libc::setsid() };
                    log::info!("Daemonized (PID: {})", std::process::id());
                }
                #[cfg(not(unix))]
                {
                    log::warn!("--daemon not supported on this platform, running in foreground");
                }
            }

            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
                let proxy_mode = if no_system_proxy {
                    proxy::ProxyMode::Manual
                } else {
                    proxy::ProxyMode::from(mode.clone())
                };

                // If an engine is already running (e.g. started earlier as a
                // daemon), stop it first so `start` acts as a restart.
                if proxy::process::is_running() {
                    log::info!("Engine already running — restarting");
                    let _ = proxy::process::stop_singbox();
                    let _ = proxy::manager::transition(proxy::manager::Intent::MarkIdle);
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }

                if !proxy_ids.is_empty() {
                    set_active_proxies(&proxy_ids)?;
                }

                log::info!("Generating config for mode: {:?}", mode);
                let tun = mode.is_tun();
                let config_path = core::generate_and_write_config(
                    &mode.to_mode_str(),
                    tun,
                    subscription.as_deref(),
                    config_dir.as_deref(),
                )?;
                log::info!("Config written to: {}", config_path);

                proxy::manager::transition(proxy::manager::Intent::Start {
                    mode: mode.to_mode_str().to_string(),
                })?;

                log::info!("Starting sing-box...");
                proxy::process::start_singbox(&config_path, proxy_mode)?;

                log::info!("Waiting for engine to be ready...");
                if proxy::readiness::wait_ready(std::time::Duration::from_secs(20)).await {
                    proxy::manager::transition(proxy::manager::Intent::MarkRunning)?;
                    log::info!("Engine is running!");

                    // Update the pidfile record with the real config path so a
                    // daemonizing parent (polling the pidfile) sees readiness.
                    if let Some(mut rec) = proxy::pidfile::get("main") {
                        rec.config_path = config_path.clone();
                        rec.pid = proxy::process::get_pid().unwrap_or(rec.pid);
                        proxy::pidfile::register(rec);
                    }

                    // Save state for restart
                    save_start_state(&mode, &subscription, &proxy_ids);

                    if web_server {
                        #[cfg(feature = "web-server")]
                        {
                            log::info!("Starting web server on port {}...", port);
                            let host = "127.0.0.1".to_string();
                            service::start_web_server(&host, port).await?;
                        }
                        #[cfg(not(feature = "web-server"))]
                        {
                            log::error!("Web server feature not enabled");
                        }
                    } else {
                        proxy::monitor::wait_for_exit().await;
                    }
                } else {
                    log::error!("Engine failed to become ready within timeout");
                    proxy::manager::transition(proxy::manager::Intent::Fail {
                        reason: "Readiness timeout".to_string(),
                    })?;
                    if daemon {
                        // Parent is polling for success — signal failure via exit
                        std::process::exit(1);
                    }
                }
                Ok::<_, anyhow::Error>(())
            })?;
        }

        Commands::Stop => {
            log::info!("Stopping sing-box...");
            proxy::process::stop_singbox()?;
            proxy::manager::transition(proxy::manager::Intent::MarkIdle)?;
            log::info!("Engine stopped");
        }

        Commands::Restart => {
            if let Some(state) = load_start_state() {
                log::info!("Restarting with mode={:?} proxy={:?}", state.mode, state.proxy_ids);
                // A restart is a one-shot CLI command, but sing-box must keep
                // running afterwards. Daemonize so the child owns the
                // sing-box stdout/stderr pipes (otherwise SIGPIPE kills it).
                if daemonize_engine() {
                    return Ok(());
                }
                let rt = tokio::runtime::Runtime::new()?;
                rt.block_on(async {
                    let _ = proxy::process::stop_singbox();
                    let _ = proxy::manager::transition(proxy::manager::Intent::MarkIdle);
                    std::thread::sleep(std::time::Duration::from_millis(500));

                    let proxy_mode = proxy::ProxyMode::from(state.mode.clone());
                    if !state.proxy_ids.is_empty() {
                        set_active_proxies(&state.proxy_ids)?;
                    }
                    let tun = state.mode.is_tun();
                    let mode_str = state.mode.to_mode_str().to_string();
                    let sub = state.subscription.as_deref();
                    let config_path = core::generate_and_write_config(&mode_str, tun, sub, None)?;
                    proxy::manager::transition(proxy::manager::Intent::Start { mode: mode_str.clone() })?;
                    proxy::process::start_singbox(&config_path, proxy_mode)?;
                    if proxy::readiness::wait_ready(std::time::Duration::from_secs(20)).await {
                        proxy::manager::transition(proxy::manager::Intent::MarkRunning)?;
                        mark_main_ready(&config_path, &mode_str);
                        log::info!("Engine restarted");
                        proxy::monitor::wait_for_exit().await;
                    } else {
                        log::error!("Engine failed to become ready");
                        proxy::manager::transition(proxy::manager::Intent::Fail {
                            reason: "Readiness timeout".to_string(),
                        })?;
                        std::process::exit(1);
                    }
                    Ok::<_, anyhow::Error>(())
                })?;
            } else {
                log::error!("No previous state found. Use `start` first.");
            }
        }

        Commands::Reload => {
            // sing-box has no SIGHUP hot reload: restart. Daemonize so the
            // engine outlives this one-shot CLI invocation.
            if daemonize_engine() {
                return Ok(());
            }
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
                let saved = load_start_state();
                let (mode_str, tun, sub, proxy_ids) = match &saved {
                    Some(s) => (
                        s.mode.to_mode_str().to_string(),
                        s.mode.is_tun(),
                        s.subscription.clone(),
                        s.proxy_ids.clone(),
                    ),
                    None => ("rule".to_string(), false, None, Vec::new()),
                };
                if saved.is_none() && !proxy::process::is_running() {
                    log::error!("No running engine and no saved state. Use `start` first.");
                    std::process::exit(1);
                }

                let _ = proxy::process::stop_singbox();
                let _ = proxy::manager::transition(proxy::manager::Intent::MarkIdle);
                std::thread::sleep(std::time::Duration::from_millis(500));

                if !proxy_ids.is_empty() {
                    let _ = set_active_proxies(&proxy_ids);
                }
                let config_path = core::generate_and_write_config(&mode_str, tun, sub.as_deref(), None)?;
                proxy::manager::transition(proxy::manager::Intent::Start { mode: mode_str.clone() })?;
                proxy::process::start_singbox(&config_path, proxy::ProxyMode::System)?;
                if proxy::readiness::wait_ready(std::time::Duration::from_secs(20)).await {
                    proxy::manager::transition(proxy::manager::Intent::MarkRunning)?;
                    mark_main_ready(&config_path, &mode_str);
                    log::info!("Config reloaded (engine restarted)");
                    proxy::monitor::wait_for_exit().await;
                } else {
                    log::error!("Engine failed to become ready after reload");
                    std::process::exit(1);
                }
                Ok::<_, anyhow::Error>(())
            })?;
        }

        Commands::Status => {
            // The in-memory state machine is per-process; when the engine runs
            // as a daemon (or was started by the web UI), fall back to pidfile.
            let in_mem = proxy::manager::snapshot();
            let engine_running = proxy::process::is_running();
            if engine_running && !matches!(in_mem, proxy::manager::EngineState::Running { .. }) {
                let rec = proxy::pidfile::get("main");
                let mode = rec.as_ref().map(|r| r.mode.clone()).unwrap_or_else(|| "rule".into());
                let since = rec.as_ref().map(|r| r.started_at).unwrap_or(0);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "state": "running",
                        "mode": mode,
                        "pid": proxy::process::get_pid(),
                        "since": since,
                    }))?
                );
            } else {
                println!("{}", serde_json::to_string_pretty(&in_mem)?);
            }

            // Also show registered instances (multi-instance + daemon fallback)
            let running = proxy::pidfile::list_running();
            if !running.is_empty() {
                println!("\nRunning instances:");
                for rec in &running {
                    println!(
                        "  {} pid={} mode={} mixed=127.0.0.1:{}",
                        rec.name, rec.pid, rec.mode, rec.mixed_port
                    );
                }
            }
        }

        Commands::Add { source } => {
            handle_add(source)?;
        }

        Commands::Import { links, file } => {
            handle_import(&links, file.as_deref())?;
        }

        Commands::List { target } => {
            handle_list(target)?;
        }

        Commands::Remove { target } => {
            handle_remove(target)?;
        }

        Commands::Generate {
            mode,
            subscription,
            output,
        } => {
            let config = core::generate_config(
                &mode.to_mode_str(),
                false,
                subscription.as_deref(),
            )?;
            let json = serde_json::to_string_pretty(&config)?;

            if let Some(path) = output {
                std::fs::write(&path, json)?;
                log::info!("Config written to: {}", path);
            } else {
                println!("{}", json);
            }
        }

        Commands::Install { version, dir } => {
            let target_dir = dir.unwrap_or_else(|| {
                let home = dirs_fallback();
                format!("{}/.local/share/aurorabox/bin", home)
            });
            let ver = version.unwrap_or_else(|| "1.13.13".to_string());
            log::info!("Downloading sing-box v{} to {}", ver, target_dir);
            utils::sing_box::download_singbox(&ver, &target_dir)?;
            log::info!("sing-box installed successfully!");
        }

        Commands::Instances { action } => {
            handle_instances(action)?;
        }
    }

    Ok(())
}

fn handle_instances(action: cli::InstanceAction) -> anyhow::Result<()> {
    match action {
        cli::InstanceAction::Add { name, proxy, subscription, mode, port } => {
            let inst = core::instances::add_instance(
                &name,
                proxy.as_deref().unwrap_or(""),
                subscription.as_deref(),
                &mode,
                port,
            )?;
            println!(
                "Instance '{}' created (mode: {}, mixed port: {})",
                inst.name, inst.mode, inst.mixed_port
            );
            println!("Start it with: aurorabox instances start {}", inst.name);
        }
        cli::InstanceAction::Remove { name } => {
            if core::instances::remove_instance(&name)? {
                println!("Instance '{}' removed", name);
            } else {
                anyhow::bail!("Instance '{}' not found", name);
            }
        }
        cli::InstanceAction::List => {
            let status = core::instances::status_all();
            if status.is_empty() {
                println!("No instances defined. Add one with: aurorabox instances add <name> --proxy <id>");
            } else {
                for inst in &status {
                    let name = inst.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                    let port = inst.get("mixed_port").and_then(|v| v.as_u64()).unwrap_or(0);
                    let mode = inst.get("mode").and_then(|v| v.as_str()).unwrap_or("rule");
                    let running = inst.get("running").and_then(|v| v.as_bool()).unwrap_or(false);
                    let pid = inst.get("pid").and_then(|v| v.as_u64()).unwrap_or(0);
                    println!(
                        "{} [{}] {} mode={} port=127.0.0.1:{}{}",
                        name,
                        if running { "RUNNING" } else { "STOPPED " },
                        if running { format!("pid={}", pid) } else { String::new() },
                        mode,
                        port,
                        if running { "  (http/socks)" } else { "" }
                    );
                }
            }
        }
        cli::InstanceAction::Start { name, daemon } => {
            if daemon {
                #[cfg(unix)]
                {
                    let pid = unsafe { libc::fork() };
                    if pid < 0 {
                        anyhow::bail!("fork failed");
                    }
                    if pid > 0 {
                        // Parent polls for the instance to be ready
                        for _ in 0..40 {
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            if proxy::pidfile::get(&name).is_some() {
                                println!("Instance '{}' started in background", name);
                                std::process::exit(0);
                            }
                        }
                        eprintln!("Instance '{}' failed to start in time", name);
                        std::process::exit(1);
                    }
                    unsafe { libc::setsid() };
                }
            }
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
                let (port, _cfg) = core::instances::start_instance(&name).await?;
                println!(
                    "Instance '{}' running — proxy: http://127.0.0.1:{} / socks5://127.0.0.1:{}",
                    name, port, port
                );
                Ok::<_, anyhow::Error>(())
            })?;
            // Keep foreground alive monitoring the instance
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if proxy::pidfile::get(&name).is_none() {
                    println!("Instance '{}' has exited", name);
                    break;
                }
            }
        }
        cli::InstanceAction::Stop { name } => {
            if core::instances::stop_instance(&name)? {
                println!("Instance '{}' stopped", name);
            } else {
                println!("Instance '{}' was not running", name);
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn daemonize_engine() -> bool {
    // Placeholder lets the parent detect child progress via the pidfile.
    proxy::pidfile::register(proxy::pidfile::InstanceRecord {
        name: "main".to_string(),
        pid: std::process::id(),
        config_path: String::new(),
        mixed_port: 6789,
        api_port: 9191,
        mode: "rule".to_string(),
        started_at: chrono::Utc::now().timestamp(),
    });

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        log::error!("fork failed — continuing in foreground");
        return false;
    }
    if pid > 0 {
        // Parent: wait until the child reports a running engine.
        for _ in 0..80 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if let Some(rec) = proxy::pidfile::get("main") {
                if !rec.config_path.is_empty() && proxy::pidfile::pid_alive(rec.pid) {
                    if std::net::TcpStream::connect(("127.0.0.1", rec.api_port)).is_ok() {
                        println!("Engine running in background (pid {}) — proxy 127.0.0.1:{}", rec.pid, rec.mixed_port);
                        std::process::exit(0);
                    }
                }
            }
        }
        eprintln!("Engine did not become ready in time. Run `aurorabox status` for details.");
        std::process::exit(1);
    }
    // Child: detach and keep the pipes alive for the sing-box process.
    unsafe { libc::setsid() };
    false
}

#[cfg(not(unix))]
fn daemonize_engine() -> bool {
    false
}

fn mark_main_ready(config_path: &str, mode_str: &str) {
    if let Some(mut rec) = proxy::pidfile::get("main") {
        rec.config_path = config_path.to_string();
        rec.mode = mode_str.to_string();
        if let Some(pid) = proxy::process::get_pid() {
            rec.pid = pid;
        }
        proxy::pidfile::register(rec);
    }
}

fn dirs_fallback() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string())
}

fn handle_add(source: cli::AddSource) -> anyhow::Result<()> {
    let db_path = db::db_path();
    let conn = db::open(&db_path)?;

    match source {
        cli::AddSource::Subscription { url, name } => {
            let name = name.unwrap_or_else(|| {
                url::Url::parse(&url)
                    .map(|u| u.host_str().unwrap_or("unknown").to_string())
                    .unwrap_or_else(|_| "unknown".to_string())
            });
            let identifier = uuid::Uuid::new_v4().to_string();
            db::queries::insert_subscription(&conn, &identifier, &url, &name)?;
            log::info!("Subscription added: {} ({})", name, identifier);
        }
        cli::AddSource::Proxy { proto } => {
            let server = db::models::ProxyServer::from_protocol(proto)?;
            db::queries::insert_proxy_server(&conn, &server)?;
            log::info!("Proxy server added: {}", server.name);
        }
    }

    Ok(())
}

fn handle_list(target: cli::ListTarget) -> anyhow::Result<()> {
    let db_path = db::db_path();
    let conn = db::open(&db_path)?;

    match target {
        cli::ListTarget::Subscriptions => {
            let subs = db::queries::get_all_subscriptions(&conn)?;
            if subs.is_empty() {
                println!("No subscriptions found.");
            } else {
                for sub in &subs {
                    println!(
                        "[{}] {} - {} (traffic: {}/{})",
                        sub.id, sub.name.as_deref().unwrap_or("N/A"),
                        sub.subscription_url.as_deref().unwrap_or("N/A"),
                        sub.used_traffic, sub.total_traffic
                    );
                }
            }
        }
        cli::ListTarget::Proxies => {
            let servers = db::queries::get_all_proxy_servers(&conn)?;
            if servers.is_empty() {
                println!("No proxy servers found.");
            } else {
                for s in &servers {
                    let active = if s.is_active != 0 { " [ACTIVE]" } else { "" };
                    println!(
                        "[{}] {} - {}://{}:{}{}  id={}",
                        s.id, s.name, s.proxy_type, s.server_address, s.server_port, active,
                        &s.identifier[..s.identifier.len().min(12)]
                    );
                }
            }
        }
        cli::ListTarget::Groups => {
            let groups = db::queries::get_all_proxy_groups(&conn)?;
            if groups.is_empty() {
                println!("No proxy groups found.");
            } else {
                for g in &groups {
                    let active = if g.is_active != 0 { " [ACTIVE]" } else { "" };
                    println!(
                        "[{}] {} - type: {}{}",
                        g.id, g.name, g.group_type, active
                    );
                }
            }
        }
    }

    Ok(())
}

fn handle_import(links: &[String], file: Option<&str>) -> anyhow::Result<()> {
    let text = if let Some(path) = file {
        std::fs::read_to_string(path)?
    } else if !links.is_empty() {
        links.join("\n")
    } else {
        // Read from stdin
        let mut input = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
        input
    };

    if text.trim().is_empty() {
        anyhow::bail!("No share links provided. Use --file, pass links as arguments, or pipe from stdin.");
    }

    let parsed = utils::proxy_parser::parse_share_links(&text);
    if parsed.is_empty() {
        anyhow::bail!("No valid proxy links found in input.");
    }

    let db_path = db::db_path();
    let conn = db::open(&db_path)?;
    let now = chrono::Utc::now().timestamp();
    let mut count = 0;

    for p in &parsed {
        let identifier = uuid::Uuid::new_v4().to_string();
        let server = db::models::ProxyServer {
            id: 0,
            identifier: identifier.clone(),
            name: p.name.clone(),
            server_address: p.server.clone(),
            server_port: p.port as i64,
            password: p.password.clone(),
            encryption_method: if p.method.is_empty() {
                "auto".to_string()
            } else {
                p.method.clone()
            },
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

        match db::queries::insert_proxy_server(&conn, &server) {
            Ok(_) => {
                log::info!(
                    "Imported: [{}] {} - {}://{}:{}",
                    p.proxy_type,
                    p.name,
                    p.proxy_type,
                    p.server,
                    p.port
                );
                count += 1;
            }
            Err(e) => {
                log::warn!("Failed to import {}: {}", p.name, e);
            }
        }
    }

    log::info!("Successfully imported {} proxy servers", count);
    println!("Imported {} proxy servers", count);

    Ok(())
}

fn set_active_proxies(ids: &[String]) -> anyhow::Result<()> {
    let db_path = db::db_path();
    let conn = db::open(&db_path)?;

    for id in ids {
        // Try as a proxy server first
        if let Ok(Some(_server)) = db::queries::get_proxy_server_by_identifier(&conn, id) {
            db::queries::set_active_proxy_server(&conn, id)?;
            log::info!("Activated proxy server: {}", id);
        } else if let Ok(Some(_group)) = db::queries::get_proxy_group_by_identifier(&conn, id) {
            db::queries::set_active_proxy_group(&conn, id)?;
            log::info!("Activated proxy group: {}", id);
        } else {
            log::warn!("No proxy server or group found with identifier: {}", id);
        }
    }

    Ok(())
}

fn handle_remove(target: cli::RemoveTarget) -> anyhow::Result<()> {
    let db_path = db::db_path();
    let conn = db::open(&db_path)?;

    match target {
        cli::RemoveTarget::Subscription { id } => {
            db::queries::delete_subscription(&conn, id)?;
            log::info!("Subscription {} removed", id);
        }
        cli::RemoveTarget::Proxy { id } => {
            db::queries::delete_proxy_server(&conn, id)?;
            log::info!("Proxy server {} removed", id);
        }
        cli::RemoveTarget::Group { id } => {
            db::queries::delete_proxy_group(&conn, id)?;
            log::info!("Proxy group {} removed", id);
        }
    }

    Ok(())
}

// ── daemon state persist for restart ──

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct StartState {
    mode: cli::ProxyModeArg,
    subscription: Option<String>,
    proxy_ids: Vec<String>,
}

fn state_path() -> String {
    format!("{}/start-state.json", core::config_dir())
}

fn save_start_state(mode: &cli::ProxyModeArg, subscription: &Option<String>, proxy_ids: &[String]) {
    let state = StartState {
        mode: mode.clone(),
        subscription: subscription.clone(),
        proxy_ids: proxy_ids.to_vec(),
    };
    if let Ok(json) = serde_json::to_string(&state) {
        let _ = std::fs::write(state_path(), json);
    }
}

fn load_start_state() -> Option<StartState> {
    let json = std::fs::read_to_string(state_path()).ok()?;
    serde_json::from_str(&json).ok()
}
