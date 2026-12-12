//! Web UI authentication: optional username/password login with bearer tokens.

use std::collections::HashMap;
use std::sync::Mutex;

use lazy_static::lazy_static;

use crate::service::settings::Settings;

#[derive(Default)]
struct AuthInner {
    enabled: bool,
    user: String,
    pass_hash: String,
    /// token -> expiry (unix seconds)
    tokens: HashMap<String, i64>,
}

lazy_static! {
    static ref AUTH: Mutex<AuthInner> = Mutex::new(AuthInner::default());
}

const TOKEN_TTL_SECS: i64 = 7 * 24 * 3600;

pub fn hash_password(pw: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(pw.as_bytes());
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn init(settings: &Settings) {
    let mut inner = AUTH.lock().unwrap();
    inner.enabled = settings.web_auth && !settings.web_password_hash.is_empty();
    inner.user = settings.web_user.clone();
    inner.pass_hash = settings.web_password_hash.clone();
    inner.tokens.clear();
    if inner.enabled {
        log::info!("web auth enabled for user '{}'", inner.user);
    } else {
        log::info!("web auth disabled (no credentials configured)");
    }
}

pub fn override_with_env() {
    let user = std::env::var("AURORABOX_WEB_USER").ok();
    let pass = std::env::var("AURORABOX_WEB_PASSWORD").ok();
    if let Some(pass) = pass {
        let mut inner = AUTH.lock().unwrap();
        inner.enabled = true;
        inner.user = user.unwrap_or_else(|| "admin".to_string());
        inner.pass_hash = hash_password(&pass);
        inner.tokens.clear();
        log::info!("web auth enabled via environment for user '{}'", inner.user);
    }
}

pub fn enabled() -> bool {
    AUTH.lock().unwrap().enabled
}

pub fn verify(username: &str, password: &str) -> bool {
    let inner = AUTH.lock().unwrap();
    if !inner.enabled {
        return true;
    }
    inner.user == username && inner.pass_hash == hash_password(password)
}

pub fn issue_token() -> String {
    let token = uuid::Uuid::new_v4().to_string();
    let mut inner = AUTH.lock().unwrap();
    if inner.enabled {
        let now = chrono::Utc::now().timestamp();
        inner.tokens.retain(|_, exp| *exp > now);
        inner.tokens.insert(token.clone(), now + TOKEN_TTL_SECS);
    }
    token
}

pub fn revoke(token: &str) {
    AUTH.lock().unwrap().tokens.remove(token);
}

pub fn check_token(token: &str) -> bool {
    let inner = AUTH.lock().unwrap();
    if !inner.enabled {
        return true;
    }
    let now = chrono::Utc::now().timestamp();
    matches!(inner.tokens.get(token), Some(exp) if *exp > now)
}

/// Axum middleware: protect /api/* when auth is enabled.
pub async fn middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let path = req.uri().path().to_string();
    let exempt = path == "/api/login" || path == "/api/logout" || path == "/api/health";

    if !enabled() || exempt {
        return next.run(req).await;
    }

    let token = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
        .or_else(|| {
            // also accept ?token= for convenience
            req.uri().query().and_then(|q| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix("token=").map(|t| t.to_string()))
            })
        });

    if let Some(tok) = token {
        if check_token(&tok) {
            return next.run(req).await;
        }
    }

    (
        axum::http::StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({ "error": "UNAUTHORIZED" })),
    )
        .into_response()
}
