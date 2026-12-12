use axum::{
    body::Body,
    http::{Response, StatusCode, header},
    response::IntoResponse,
};

/// Embedded frontend assets (using rust-embed)
#[derive(rust_embed::RustEmbed)]
#[folder = "static/"]
struct FrontendAssets;

/// Serve a static file or fall back to the SPA index page
pub async fn serve_static(
    req: axum::http::Request<axum::body::Body>,
) -> impl IntoResponse {
    let path = req.uri().path();
    let path = path.trim_start_matches('/');

    let path = if path.is_empty() { "index.html" } else { path };

    match FrontendAssets::get(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let body = if path == "index.html" {
                inject_version(&content.data)
            } else {
                content.data.to_vec()
            };
            Response::builder()
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
                .header(header::PRAGMA, "no-cache")
                .header(header::EXPIRES, "0")
                .status(StatusCode::OK)
                .body(Body::from(body))
                .unwrap()
        }
        None => {
            // SPA fallback: serve index.html for any non-file routes
            if let Some(index) = FrontendAssets::get("index.html") {
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/html")
                    .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
                    .header(header::PRAGMA, "no-cache")
                    .header(header::EXPIRES, "0")
                    .status(StatusCode::OK)
                    .body(Body::from(inject_version(&index.data)))
                    .unwrap()
            } else {
                serve_placeholder()
            }
        }
    }
}

/// Inject the build version into the HTML so the UI can detect a stale cache
/// (cached HTML from an older binary vs. the running /api/version).
fn inject_version(html_bytes: &[u8]) -> Vec<u8> {
    let html = String::from_utf8_lossy(html_bytes);
    let tag = format!(
        "<script>window.__APP_VERSION__=\"{}\";</script>",
        env!("CARGO_PKG_VERSION")
    );
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + tag.len());
        out.push_str(&html[..pos]);
        out.push_str(&tag);
        out.push('\n');
        out.push_str(&html[pos..]);
        out.into_bytes()
    } else {
        html_bytes.to_vec()
    }
}

/// Serve a simple placeholder HTML when no frontend is embedded
fn serve_placeholder() -> Response<Body> {
    let html = r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <title>AuroraBox CLI</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif;
               background: #0f0f0f; color: #e0e0e0; display: flex; justify-content: center;
               align-items: center; min-height: 100vh; }
        a { color: #6c5ce7; }
    </style>
</head>
<body>
    <div style="text-align:center">
        <h1>⚡ AuroraBox CLI</h1>
        <p>API server is running (frontend not embedded).</p>
        <p><a href="/api/health">API Health</a> · <a href="/api/status">Engine Status</a></p>
    </div>
</body>
</html>"#;

    Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .status(StatusCode::OK)
        .body(Body::from(html))
        .unwrap()
}
