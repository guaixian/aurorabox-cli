use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use lazy_static::lazy_static;

use super::ProxyMode;

lazy_static! {
    static ref PROCESS: Mutex<Option<ProcessState>> = Mutex::new(None);
    /// Child handles for named instances (multi-instance mode).
    /// Kept separate from PROCESS so the main engine handle is never
    /// overwritten by an instance (and vice versa).
    static ref INSTANCES: Mutex<HashMap<String, Child>> = Mutex::new(HashMap::new());
}

struct ProcessState {
    child: Child,
    mode: ProxyMode,
    pid: u32,
}

/// Start sing-box with the given config path and proxy mode.
/// Registers the process in the pidfile so other CLI/web invocations
/// can stop it later.
pub fn start_singbox(config_path: &str, mode: ProxyMode) -> anyhow::Result<()> {
    start_singbox_named("main", config_path, mode, 6789, 9191, "rule")
}

/// Start a named sing-box instance and register it in the pidfile.
pub fn start_singbox_named(
    name: &str,
    config_path: &str,
    mode: ProxyMode,
    mixed_port: u16,
    api_port: u16,
    mode_str: &str,
) -> anyhow::Result<()> {
    let singbox = crate::utils::sing_box::sing_box_path();

    log::info!("Launching sing-box: {} run -c {}", singbox, config_path);

    let mut child = Command::new(&singbox)
        .args(["run", "-c", config_path, "--disable-color"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to spawn sing-box: {}", e))?;

    let pid = child.id();
    log::info!("sing-box started with PID: {}", pid);

    // Take stdout/stderr before moving child into ProcessState
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Main engine child lives in PROCESS; named instances get their own map
    // so starting an instance never clobbers the main engine's handle.
    if name == "main" {
        let state = ProcessState {
            child,
            mode: mode.clone(),
            pid,
        };
        *PROCESS.lock().unwrap() = Some(state);
    } else {
        INSTANCES.lock().unwrap().insert(name.to_string(), child);
    }

    // Register in the pidfile so `aurorabox stop` from another process works
    super::pidfile::register(super::pidfile::InstanceRecord {
        name: name.to_string(),
        pid,
        config_path: config_path.to_string(),
        mixed_port,
        api_port,
        mode: mode_str.to_string(),
        started_at: chrono::Utc::now().timestamp(),
    });

    // Point the OS system proxy at the local mixed inbound (System mode).
    if name == "main" && mode == ProxyMode::System {
        if let Err(e) = super::system_proxy::enable(mixed_port) {
            log::warn!("failed to set system proxy: {}", e);
        }
    }

    // Start monitoring
    super::monitor::start_monitor(pid, stdout, stderr);

    Ok(())
}

/// Stop the running sing-box process.
/// Falls back to the pidfile (killing the registered process) when this
/// process itself doesn't own the sing-box child (e.g. separate CLI run).
pub fn stop_singbox() -> anyhow::Result<()> {
    let mut proc = PROCESS.lock().unwrap();

    if let Some(mut state) = proc.take() {
        log::info!("Stopping sing-box (PID: {})...", state.pid);

        // Try graceful shutdown first (SIGTERM on Unix, kill on Windows)
        #[cfg(unix)]
        {
            unsafe {
                libc::kill(state.pid as i32, libc::SIGTERM);
            }
            // Give it a moment to exit gracefully
            std::thread::sleep(std::time::Duration::from_millis(500));

            // Check if still alive, force kill
            match state.child.try_wait() {
                Ok(Some(status)) => {
                    log::info!("sing-box exited with status: {:?}", status);
                }
                _ => {
                    log::warn!("sing-box did not exit gracefully, sending SIGKILL");
                    let _ = state.child.kill();
                }
            }
        }

        #[cfg(not(unix))]
        {
            let _ = state.child.kill();
        }

        let _ = state.child.wait();

        // Restore the OS system proxy
        if state.mode == ProxyMode::System {
            if let Err(e) = super::system_proxy::disable() {
                log::warn!("failed to clear system proxy: {}", e);
            }
        }

        super::pidfile::unregister("main");
        log::info!("sing-box stopped");
    } else {
        // Not our child — check the pidfile for a registered instance
        drop(proc);
        let rec = super::pidfile::get("main");
        if let Some(rec) = rec {
            log::info!("Stopping registered sing-box '{}' (PID: {})...", rec.name, rec.pid);
            super::pidfile::kill_pid(rec.pid);
            super::pidfile::unregister("main");
            let _ = super::system_proxy::disable();
            log::info!("sing-box stopped");
        } else {
            log::info!("No running sing-box process found");
        }
    }

    Ok(())
}

/// Stop a named instance (multi-instance support). Returns true if something
/// was actually stopped.
pub fn stop_instance(name: &str) -> anyhow::Result<bool> {
    // Own child first: main engine in PROCESS, instances in INSTANCES map.
    if name == "main" {
        let mut proc = PROCESS.lock().unwrap();
        if let Some(mut state) = proc.take() {
            #[cfg(unix)]
            unsafe {
                libc::kill(state.pid as i32, libc::SIGTERM);
            }
            #[cfg(not(unix))]
            let _ = state.child.kill();
            let _ = state.child.wait();
            super::pidfile::unregister(name);
            return Ok(true);
        }
    } else {
        let child = INSTANCES.lock().unwrap().remove(name);
        if let Some(mut child) = child {
            let pid = child.id();
            log::info!("Stopping instance '{}' (PID: {})...", name, pid);
            #[cfg(unix)]
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            std::thread::sleep(std::time::Duration::from_millis(500));
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => { let _ = child.kill(); }
            }
            let _ = child.wait();
            super::pidfile::unregister(name);
            return Ok(true);
        }
    }

    // Not owned by this process — fall back to pidfile kill.
    match super::pidfile::get(name) {
        Some(rec) => {
            log::info!("Stopping instance '{}' (PID: {})...", name, rec.pid);
            let killed = super::pidfile::kill_pid(rec.pid);
            super::pidfile::unregister(name);
            if killed {
                log::info!("Instance '{}' stopped", name);
            } else {
                log::warn!("Instance '{}' process was already dead", name);
            }
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Reload sing-box config by sending SIGHUP
pub fn reload_singbox() -> anyhow::Result<()> {
    let proc = PROCESS.lock().unwrap();

    if let Some(ref state) = *proc {
        let pid = state.pid;
        log::info!("Reloading sing-box config (PID: {})...", pid);

        #[cfg(unix)]
        {
            unsafe {
                libc::kill(pid as i32, libc::SIGHUP);
            }
        }
        #[cfg(not(unix))]
        {
            // On Windows, we need to restart the process
            log::warn!("Reload not supported on Windows without restart");
        }

        log::info!("SIGHUP sent to sing-box");
    } else {
        log::warn!("No running sing-box process to reload");
    }

    Ok(())
}

/// Check if sing-box is currently running (in this process or via pidfile)
pub fn is_running() -> bool {
    {
        let proc = PROCESS.lock().unwrap();
        if let Some(ref state) = *proc {
            #[cfg(unix)]
            {
                if unsafe { libc::kill(state.pid as i32, 0) == 0 } {
                    return true;
                }
            }
            #[cfg(not(unix))]
            {
                return true;
            }
        }
    }
    // Fall back to the pidfile (daemon / other process started it)
    super::pidfile::get("main")
        .map(|r| super::pidfile::pid_alive(r.pid))
        .unwrap_or(false)
}

/// Set the OS system proxy to the given local port (used by CLI / web).
pub fn set_system_proxy(port: u16) -> anyhow::Result<()> {
    super::system_proxy::enable(port)
}

/// Restore the OS system proxy to direct connection.
pub fn clear_system_proxy() -> anyhow::Result<()> {
    super::system_proxy::disable()
}

/// Get the PID of the running sing-box process (if any)
pub fn get_pid() -> Option<u32> {
    let proc = PROCESS.lock().unwrap();
    if let Some(s) = proc.as_ref() {
        return Some(s.pid);
    }
    // Fall back to the pidfile
    super::pidfile::get("main").map(|r| r.pid)
}
