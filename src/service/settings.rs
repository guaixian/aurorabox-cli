use serde::{Deserialize, Serialize};

/// UI-level persisted settings (independent of the database).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub allow_lan: bool,
    #[serde(default = "default_true")]
    pub system_proxy: bool,
    #[serde(default = "default_test_url")]
    pub test_url: String,
    #[serde(default)]
    pub web_auth: bool,
    #[serde(default)]
    pub web_user: String,
    #[serde(default)]
    pub web_password_hash: String,
}

fn default_mode() -> String {
    "rule".to_string()
}
fn default_port() -> u16 {
    6789
}
fn default_true() -> bool {
    true
}
fn default_test_url() -> String {
    "https://www.gstatic.com/generate_204".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto_start: false,
            mode: default_mode(),
            port: default_port(),
            allow_lan: false,
            system_proxy: true,
            test_url: default_test_url(),
            web_auth: false,
            web_user: "admin".to_string(),
            web_password_hash: String::new(),
        }
    }
}

fn path() -> String {
    format!("{}/settings.json", crate::core::config_dir())
}

pub fn load() -> Settings {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(settings: &Settings) -> anyhow::Result<()> {
    let p = path();
    if let Some(parent) = std::path::Path::new(&p).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&p, serde_json::to_string_pretty(settings)?)?;
    Ok(())
}
