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
            Response::builder()
                .header(header::CONTENT_TYPE, mime.as_ref())
                .status(StatusCode::OK)
                .body(Body::from(content.data.to_vec()))
                .unwrap()
        }
        None => {
            // SPA fallback: serve index.html for any non-file routes
            if let Some(index) = FrontendAssets::get("index.html") {
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/html")
                    .status(StatusCode::OK)
                    .body(Body::from(index.data.to_vec()))
                    .unwrap()
            } else {
                serve_placeholder()
            }
        }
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
