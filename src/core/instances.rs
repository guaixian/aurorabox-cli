//! Multi-instance sing-box manager.
//!
//! Each instance runs its own sing-box process with a unique mixed port,
//! clash API port and cache file — letting you proxy through several
//! nodes at the same time (e.g. 10808/10809/10810 ...).

use serde::{Deserialize, Serialize};

/// A persisted instance definition (stored in instances.json)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    /// Unique name (used as identifier)
    pub name: String,
    /// Proxy server identifier to use as the outbound (empty = active/all)
    #[serde(default)]
    pub proxy_identifier: String,
    /// Subscription identifier (optional)
    #[serde(default)]
    pub subscription: Option<String>,
    /// Mixed inbound port (HTTP+SOCKS on the same port)
    pub mixed_port: u16,
    /// mode: rule | global
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: i64,
}

fn default_mode() -> String {
    "rule".to_string()
}

fn instances_path() -> String {
    format!("{}/instances.json", crate::core::config_dir())
}

/// Reserved ports / defaults
pub const DEFAULT_MIXED_PORT: u16 = 6789;
pub const FIRST_INSTANCE_PORT: u16 = 10808;

/// Load all instance definitions
pub fn load_instances() -> Vec<Instance> {
    match std::fs::read_to_string(instances_path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Save all instance definitions
pub fn save_instances(list: &[Instance]) -> anyhow::Result<()> {
    let path = instances_path();
    if let Some(parent) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(list)?)?;
    Ok(())
}

/// Find a free port starting from `start`, skipping used ports.
pub fn find_free_port(start: u16, used: &[u16]) -> u16 {
    let mut port = start;
    loop {
        let busy = used.contains(&port)
            || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
        if !busy {
            return port;
        }
        port = port.saturating_add(1);
        if port == 0 {
            return start;
        }
    }
}

/// Allocate the next free port for a new instance (10808+)
pub fn next_instance_port() -> u16 {
    let used: Vec<u16> = load_instances().iter().map(|i| i.mixed_port).collect();
    find_free_port(FIRST_INSTANCE_PORT, &used)
}

/// Derive the clash API port for an instance from its mixed port.
/// Falls back to port-hunting when the derived port is occupied.
pub fn api_port_for(mixed_port: u16) -> u16 {
    let derived = 9191 + (mixed_port % 1000);
    if std::net::TcpStream::connect(("127.0.0.1", derived)).is_err() {
        return derived;
    }
    find_free_port(19192, &[])
}

/// Add a new instance
pub fn add_instance(
    name: &str,
    proxy_identifier: &str,
    subscription: Option<&str>,
    mode: &str,
    port: Option<u16>,
) -> anyhow::Result<Instance> {
    let mut list = load_instances();

    // Basic validation
    let name = name.trim().to_string();
    if name.is_empty() {
        anyhow::bail!("instance name must not be empty");
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        anyhow::bail!("instance name may only contain letters, digits, '-' and '_'");
    }
    if list.iter().any(|i| i.name == name) {
        anyhow::bail!("instance '{}' already exists", name);
    }

    let mixed_port = match port {
        Some(p) => {
            if p == 0 {
                anyhow::bail!("port must be > 0");
            }
            if list.iter().any(|i| i.mixed_port == p) || p == DEFAULT_MIXED_PORT {
                anyhow::bail!("port {} is already in use by another instance", p);
            }
            p
        }
        None => next_instance_port(),
    };

    let inst = Instance {
        name,
        proxy_identifier: proxy_identifier.to_string(),
        subscription: subscription.map(|s| s.to_string()),
        mixed_port,
        mode: if mode == "global" { "global".into() } else { "rule".into() },
        enabled: true,
        created_at: chrono::Utc::now().timestamp(),
    };

    list.push(inst.clone());
    save_instances(&list)?;
    Ok(inst)
}

/// Remove an instance definition (stops it first if running)
pub fn remove_instance(name: &str) -> anyhow::Result<bool> {
    let mut list = load_instances();
    let before = list.len();
    list.retain(|i| i.name != name);
    if list.len() == before {
        return Ok(false);
    }
    save_instances(&list)?;

    // Stop if running
    let _ = crate::proxy::process::stop_instance(name);
    Ok(true)
}

/// Start an instance: generate config, launch sing-box, wait ready.
/// Returns (mixed_port, config_path).
pub async fn start_instance(name: &str) -> anyhow::Result<(u16, String)> {
    let list = load_instances();
    let inst = list
        .iter()
        .find(|i| i.name == name)
        .ok_or_else(|| anyhow::anyhow!("instance '{}' not found", name))?
        .clone();

    // Already running?
    if let Some(rec) = crate::proxy::pidfile::get(name) {
        log::info!("instance '{}' already running (pid {})", name, rec.pid);
        return Ok((rec.mixed_port, rec.config_path));
    }

    // Activate the requested proxy server (optional)
    if !inst.proxy_identifier.is_empty() {
        let db_path = crate::db::db_path();
        let conn = crate::db::open(&db_path)?;
        if crate::db::queries::get_proxy_server_by_identifier(&conn, &inst.proxy_identifier)?.is_some() {
            crate::db::queries::set_active_proxy_server(&conn, &inst.proxy_identifier)?;
        } else if crate::db::queries::get_proxy_group_by_identifier(&conn, &inst.proxy_identifier)?.is_some() {
            crate::db::queries::set_active_proxy_group(&conn, &inst.proxy_identifier)?;
        }
    }

    let tun = inst.mode == "tun";
    let api_port = api_port_for(inst.mixed_port);
    let config_path = crate::core::generate_and_write_config_full(
        &inst.mode,
        tun,
        inst.subscription.as_deref(),
        None,
        inst.mixed_port,
        api_port,
        false,
    )?;
    log::info!("[{}] config written to {}", name, config_path);

    // Launch sing-box for this instance
    crate::proxy::process::start_singbox_named(
        name,
        &config_path,
        if tun { crate::proxy::ProxyMode::Tun } else { crate::proxy::ProxyMode::Manual },
        inst.mixed_port,
        api_port,
        &inst.mode,
    )?;

    // Wait for readiness (unique clash API port per instance)
    if !crate::proxy::readiness::wait_ready_on(api_port, std::time::Duration::from_secs(15)).await {
        // Clean up failed start
        let _ = crate::proxy::process::stop_instance(name);
        anyhow::bail!("instance '{}' failed to become ready", name);
    }

    log::info!("[{}] running — mixed port {} (http/socks)", name, inst.mixed_port);
    Ok((inst.mixed_port, config_path))
}

/// Stop an instance. Returns true if it was running.
pub fn stop_instance(name: &str) -> anyhow::Result<bool> {
    crate::proxy::process::stop_instance(name)
}

/// Status of all instances (definitions + runtime state)
pub fn status_all() -> Vec<serde_json::Value> {
    let defs = load_instances();
    defs.iter()
        .map(|inst| {
            let running = crate::proxy::pidfile::get(&inst.name);
            let mut v = serde_json::to_value(inst).unwrap_or(serde_json::Value::Null);
            if let Some(obj) = v.as_object_mut() {
                obj.insert("running".to_string(), serde_json::json!(running.is_some()));
                if let Some(rec) = running {
                    obj.insert("pid".to_string(), serde_json::json!(rec.pid));
                    obj.insert("started_at".to_string(), serde_json::json!(rec.started_at));
                }
            }
            v
        })
        .collect()
}

/// Stop every running instance (used by the main stop path too? No —
/// `main` engine is stopped separately).
pub fn stop_all_instances() -> anyhow::Result<usize> {
    let running = crate::proxy::pidfile::list_running();
    let mut count = 0;
    for rec in running {
        if rec.name != "main" {
            if crate::proxy::process::stop_instance(&rec.name)? {
                count += 1;
            }
        }
    }
    Ok(count)
}
