//! Pidfile-based sing-box process management.
//!
//! Tracks running sing-box instances on disk so `aurorabox stop` /
//! `aurorabox status` work across separate CLI invocations and daemons.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// A tracked sing-box instance
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstanceRecord {
    /// Instance name ("main" for the default engine)
    pub name: String,
    /// sing-box process pid
    pub pid: u32,
    /// Path of the config.json used to launch it
    pub config_path: String,
    /// Mixed inbound HTTP/SOCKS port
    pub mixed_port: u16,
    /// clash API port
    pub api_port: u16,
    /// mode string: rule / global / tun
    pub mode: String,
    /// unix timestamp of start
    pub started_at: i64,
}

fn state_dir() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("aurorabox").join("run")
}

fn state_file() -> PathBuf {
    state_dir().join("instances.json")
}

/// Read all tracked instances (drops records whose pid is dead)
pub fn list_running() -> Vec<InstanceRecord> {
    let content = match std::fs::read_to_string(state_file()) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let map: BTreeMap<String, InstanceRecord> = match serde_json::from_str(&content) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };

    let mut alive = Vec::new();
    let mut changed = false;
    for (name, rec) in map.iter() {
        if pid_alive(rec.pid) {
            alive.push(rec.clone());
        } else {
            changed = true;
            log::debug!("Dropping dead instance record: {} (pid {})", name, rec.pid);
        }
    }

    if changed {
        let filtered: BTreeMap<String, InstanceRecord> = map
            .iter()
            .filter(|(_, r)| pid_alive(r.pid))
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        save_map(&filtered);
    }

    alive
}

/// Get a specific instance record by name
pub fn get(name: &str) -> Option<InstanceRecord> {
    list_running().into_iter().find(|r| r.name == name)
}

/// Register a running instance
pub fn register(rec: InstanceRecord) {
    let mut map = read_map();
    map.insert(rec.name.clone(), rec);
    save_map(&map);
}

/// Unregister an instance by name
pub fn unregister(name: &str) {
    let mut map = read_map();
    if map.remove(name).is_some() {
        save_map(&map);
    }
}

/// Check whether a pid is alive
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        // On Windows, tasklist-based check
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid)])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
}

/// Send SIGTERM to a pid and wait up to ~3s for it to die, then SIGKILL.
pub fn kill_pid(pid: u32) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        for _ in 0..30 {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        !pid_alive(pid)
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

fn read_map() -> BTreeMap<String, InstanceRecord> {
    std::fs::read_to_string(state_file())
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

fn save_map(map: &BTreeMap<String, InstanceRecord>) {
    let dir = state_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(map) {
        let _ = std::fs::write(state_file(), json);
    }
}
