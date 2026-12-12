//! Supervisor "core": the stable process that the OS init system (systemd,
//! supervisor, launchd) should manage. It launches and watches the main web
//! service (`aurorabox web`), so the main binary can be replaced by an
//! in-place update while the core keeps running.
//!
//! Flow:
//!   supervisor -> `aurorabox core` -> `aurorabox web --host .. --port ..`
//!
//! When the web service exits (crash, or self-update asked for a restart),
//! the core relaunches it with the new binary. The core binary itself is
//! never replaced at runtime.

use std::process::Stdio;
use std::time::{Duration, Instant};

pub const UNDER_CORE_ENV: &str = "AURORABOX_UNDER_CORE";

/// True when the current process was spawned by the core supervisor.
pub fn running_under_core() -> bool {
    std::env::var(UNDER_CORE_ENV)
        .map(|v| v == "1")
        .unwrap_or(false)
}

pub fn run_core(host: &str, port: u16) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    rt.block_on(async move {
        let port_str = port.to_string();
        let mut backoff = 1u64;

        loop {
            log::info!("core: launching main service ({} web --host {} --port {})", exe.display(), host, port);
            let child = tokio::process::Command::new(&exe)
                .arg("web")
                .arg("--host")
                .arg(host)
                .arg("--port")
                .arg(&port_str)
                .env(UNDER_CORE_ENV, "1")
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .spawn();

            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    log::error!("core: failed to launch main service: {}", e);
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(10);
                    continue;
                }
            };

            let started = Instant::now();
            tokio::select! {
                status = child.wait() => {
                    match status {
                        Ok(s) => log::warn!("core: main service exited: {:?}", s),
                        Err(e) => log::error!("core: waiting on main service failed: {}", e),
                    }
                }
                _ = shutdown_signal() => {
                    log::info!("core: received shutdown signal, stopping main service");
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Ok(());
                }
            }

            if started.elapsed() >= Duration::from_secs(60) {
                backoff = 1;
            }
            log::info!("core: restarting main service in {}s", backoff);
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(10);
        }
    })
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        let mut hup = signal(SignalKind::hangup()).ok();
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(h) = hup.as_mut() {
                    let _ = h.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
