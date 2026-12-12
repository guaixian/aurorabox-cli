//! OS-level system proxy management.
//!
//! When the engine runs in "system" mode we point the OS network proxy at the
//! local mixed inbound (HTTP + SOCKS on the same port) and restore it on stop.

/// Enable the system proxy pointing at 127.0.0.1:<port>.
pub fn enable(port: u16) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        return macos::set(port);
    }
    #[cfg(target_os = "linux")]
    {
        return linux::set(port);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = port;
        log::warn!("system proxy is not supported on this platform");
        Ok(())
    }
}

/// Disable the system proxy (restore direct connection).
pub fn disable() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        return macos::clear();
    }
    #[cfg(target_os = "linux")]
    {
        return linux::clear();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::process::Command;

    fn run(args: &[&str]) -> bool {
        match Command::new("networksetup").args(args).output() {
            Ok(o) => o.status.success(),
            Err(_) => false,
        }
    }

    fn services() -> Vec<String> {
        let out = match Command::new("networksetup")
            .arg("-listallnetworkservices")
            .output()
        {
            Ok(o) => o,
            Err(_) => return Vec::new(),
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut result = Vec::new();
        for line in text.lines().skip(1) {
            let svc = line.trim();
            if svc.is_empty() || svc.starts_with('*') {
                continue;
            }
            result.push(svc.to_string());
        }
        result
    }

    pub fn set(port: u16) -> anyhow::Result<()> {
        let port = port.to_string();
        let mut ok_any = false;
        for svc in services() {
            let p = &port;
            ok_any |= run(&["-setwebproxy", &svc, "127.0.0.1", p]);
            ok_any |= run(&["-setsecurewebproxy", &svc, "127.0.0.1", p]);
            ok_any |= run(&["-setsocksfirewallproxy", &svc, "127.0.0.1", p]);
            run(&["-setwebproxystate", &svc, "on"]);
            run(&["-setsecurewebproxystate", &svc, "on"]);
            run(&["-setsocksfirewallproxystate", &svc, "on"]);
            log::info!("system proxy enabled on network service '{}' (127.0.0.1:{})", svc, p);
        }
        if !ok_any {
            anyhow::bail!("failed to set macOS system proxy (networksetup)");
        }
        Ok(())
    }

    pub fn clear() -> anyhow::Result<()> {
        for svc in services() {
            run(&["-setwebproxystate", &svc, "off"]);
            run(&["-setsecurewebproxystate", &svc, "off"]);
            run(&["-setsocksfirewallproxystate", &svc, "off"]);
            log::info!("system proxy disabled on network service '{}'", svc);
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::process::Command;

    fn gsettings_available() -> bool {
        Command::new("gsettings")
            .args(["get", "org.gnome.system.proxy", "mode"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run(args: &[&str]) -> bool {
        Command::new("gsettings")
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn set(port: u16) -> anyhow::Result<()> {
        if !gsettings_available() {
            log::warn!("gsettings not available — skipping system proxy (use env vars or manual config)");
            return Ok(());
        }
        let port = port.to_string();
        let mut ok = true;
        ok &= run(&["set", "org.gnome.system.proxy", "mode", "manual"]);
        for schema in ["org.gnome.system.proxy.http", "org.gnome.system.proxy.https"] {
            ok &= run(&["set", schema, "host", "127.0.0.1"]);
            ok &= run(&["set", schema, "port", &port]);
        }
        ok &= run(&["set", "org.gnome.system.proxy.socks", "host", "127.0.0.1"]);
        ok &= run(&["set", "org.gnome.system.proxy.socks", "port", &port]);
        log::info!("system proxy enabled (gsettings, 127.0.0.1:{})", port);
        if !ok {
            anyhow::bail!("failed to set GNOME system proxy (gsettings)");
        }
        Ok(())
    }

    pub fn clear() -> anyhow::Result<()> {
        if gsettings_available() {
            run(&["set", "org.gnome.system.proxy", "mode", "none"]);
            log::info!("system proxy disabled (gsettings)");
        }
        Ok(())
    }
}
