use std::path::PathBuf;

/// Embedded sing-box binary (populated by build.rs).
/// Empty slice means sing-box was not downloaded during build.
static EMBEDDED_SING_BOX: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/sing-box"));

/// Resolve the sing-box binary path.
///
/// 1. If embedded binary exists, extract to cache dir and use that
/// 2. Check SING_BOX_PATH environment variable
/// 3. Check "sing-box" in PATH
pub fn sing_box_path() -> String {
    // A manually updated (downloaded) binary takes precedence over the
    // embedded one when the marker file is present.
    let cached = cached_singbox_path();
    if cached.exists() && prefer_cached_marker().exists() {
        log::debug!("Using manually updated sing-box: {}", cached.display());
        return cached.to_string_lossy().to_string();
    }

    // Use embedded binary if available
    if EMBEDDED_SING_BOX.len() > 1024 {
        let cached = cached_singbox_path();
        if !cached.exists() {
            if let Err(e) = extract_embedded(&cached) {
                log::warn!("Failed to extract embedded sing-box: {}", e);
            }
        }
        if cached.exists() {
            log::debug!("Using embedded sing-box: {}", cached.display());
            return cached.to_string_lossy().to_string();
        }
    }

    // Check cached path (from `aurorabox install`)
    let cached = cached_singbox_path();
    if cached.exists() {
        log::debug!("Using cached sing-box: {}", cached.display());
        return cached.to_string_lossy().to_string();
    }

    // Check environment variable
    if let Ok(path) = std::env::var("SING_BOX_PATH") {
        if std::path::Path::new(&path).exists() {
            log::debug!("Using sing-box from SING_BOX_PATH: {}", path);
            return path;
        }
    }

    // Check PATH
    if which_exists("sing-box") {
        log::debug!("Using sing-box from PATH");
        return "sing-box".to_string();
    }

    // Last resort
    log::error!("sing-box not found. The embedded binary may have failed to extract.");
    "sing-box".to_string()
}

/// Marker that makes the cached binary take precedence over the embedded one.
pub fn prefer_cached_marker() -> PathBuf {
    cached_singbox_path().with_file_name(".prefer-cached")
}

/// Remember that the cached binary was manually updated.
pub fn set_prefer_cached() {
    let marker = prefer_cached_marker();
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, b"1");
}

/// Path where the embedded sing-box binary is cached
pub fn cached_singbox_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());

    let mut path = PathBuf::from(home);
    path.push(".local");
    path.push("share");
    path.push("aurorabox");
    path.push("bin");
    path.push("sing-box");

    #[cfg(target_os = "windows")]
    path.set_extension("exe");

    path
}

/// Extract the embedded sing-box binary to the cache directory
fn extract_embedded(dest: &std::path::Path) -> anyhow::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    log::info!(
        "Extracting embedded sing-box ({:.1} MB)...",
        EMBEDDED_SING_BOX.len() as f64 / 1_048_576.0
    );

    std::fs::write(dest, EMBEDDED_SING_BOX)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dest)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(dest, perms)?;
    }

    log::info!("sing-box extracted to: {}", dest.display());
    Ok(())
}

/// Check if a command exists in PATH
fn which_exists(cmd: &str) -> bool {
    std::env::var("PATH")
        .map(|path| {
            path.split(':')
                .any(|dir| std::path::Path::new(dir).join(cmd).exists())
        })
        .unwrap_or(false)
}

/// Get the sing-box version string
pub fn get_singbox_version() -> anyhow::Result<String> {
    let path = sing_box_path();
    let output = std::process::Command::new(&path)
        .arg("version")
        .output()
        .map_err(|e| anyhow::anyhow!("Failed to run sing-box version: {}", e))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Ok("sing-box (version unknown)".to_string())
    }
}

/// Download sing-box from GitHub releases (fallback when not embedded at build time).
/// Respects standard proxy env vars (http_proxy/https_proxy/all_proxy) via curl.
pub fn download_singbox(version: &str, target_dir: &str) -> anyhow::Result<()> {
    // Already embedded — just extract from binary
    if EMBEDDED_SING_BOX.len() > 1024 {
        let cached = cached_singbox_path();
        if !cached.exists() {
            extract_embedded(&cached)?;
        }
        log::info!("sing-box is bundled — no download needed");
        return Ok(());
    }

    // Not embedded — shell out to curl+tar (available everywhere, zero new deps)
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    let platform = "linux-amd64";
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let platform = "linux-arm64";
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    let platform = "darwin-amd64";
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let platform = "darwin-arm64";
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
    )))]
    let platform = "linux-amd64";

    let url_template = std::env::var("SING_BOX_DOWNLOAD_URL_TEMPLATE")
        .unwrap_or_else(|_| "https://github.com/SagerNet/sing-box/releases/download/v{version}/sing-box-{version}-{platform}.tar.gz".to_string());
    let url = url_template
        .replace("{version}", version)
        .replace("{platform}", platform);

    std::fs::create_dir_all(target_dir)?;
    log::info!("Downloading sing-box v{version} from {url}");

    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "curl -fL --connect-timeout 20 '{url}' -o /tmp/sing-box.tar.gz && \
             tar xzf /tmp/sing-box.tar.gz -C '{target_dir}' && \
             mv '{target_dir}/'*/sing-box '{target_dir}/sing-box' 2>/dev/null; \
             chmod +x '{target_dir}/sing-box' 2>/dev/null; \
             rm -f /tmp/sing-box.tar.gz; \
             rm -rf '{target_dir}/'sing-box-*",
            url = url, target_dir = target_dir
        ))
        .status()
        .map_err(|e| anyhow::anyhow!("curl|tar failed: {e}"))?;

    if !status.success() {
        anyhow::bail!(
            "Failed to download sing-box v{version}. \
             Set https_proxy (e.g. a local proxy on 10808) or place the binary manually at \
             {}/sing-box",
            cached_singbox_path().parent().map(|p| p.display().to_string()).unwrap_or_default()
        );
    }

    let dest = std::path::Path::new(target_dir).join("sing-box");
    if dest.exists() {
        log::info!("sing-box v{version} installed to {}", dest.display());
        Ok(())
    } else {
        anyhow::bail!("sing-box binary not found after extraction");
    }
}
