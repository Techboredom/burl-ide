use axum::body::Body;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "../../web/dist"]
struct WebAssets;

pub async fn static_handler(uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    let path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(content) = WebAssets::get(path) {
        let mime = if path == "site.webmanifest" {
            "application/manifest+json".to_string()
        } else {
            mime_guess::from_path(path).first_or_octet_stream().to_string()
        };
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime);
        if path == "sw.js" {
            builder = builder
                .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
                .header("Service-Worker-Allowed", "/");
        } else if path == "index.html" || path == "site.webmanifest" {
            builder = builder.header(header::CACHE_CONTROL, "no-cache");
        } else if path.starts_with("assets/") {
            builder = builder.header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
        }
        return builder
            .body(Body::from(content.data.into_owned()))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    // SPA fallback for client-side routes (but never swallow /api/*)
    if !path.starts_with("api/") {
        if let Some(index) = WebAssets::get("index.html") {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Body::from(index.data.into_owned()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    }

    (StatusCode::NOT_FOUND, "Not Found").into_response()
}
