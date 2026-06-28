//! # Embedded Frontend Asset Handlers
//!
//! Serves the pre-compiled, in-memory `SolidJS` dashboard. Unknown paths fall
//! back to `index.html` to support client-side (SPA) routing.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;

use crate::frontend_assets::FRONTEND_DIST_HASH;
use crate::state::AppState;

/// Builds a static-asset response with content type, validator, and cache headers.
///
/// Fingerprinted assets are served `immutable`; the SPA shell (`index.html`) is
/// served `no-cache` so clients always revalidate against the current `ETag`.
fn asset_response(mime: &'static str, immutable: bool, body: Bytes) -> Response {
    let cache_control = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let etag = format!("\"{FRONTEND_DIST_HASH}\"");

    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ETAG, etag)
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Unified Axum asset handler serving pre-compiled web GUI files from memory.
///
/// Matches target paths dynamically and routes file requests to the embedded
/// asset lookup. Defaults to serving the index page on any unknown path to
/// support Single-Page Application (SPA) routing.
pub async fn static_handler(State(st): State<AppState>, req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');

    if path.is_empty() {
        return serve_index(&st);
    }

    if let Some(file) = st.frontend_assets.get(path) {
        let extension = path
            .rsplit('.')
            .next()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let mime = match extension.as_str() {
            "js" | "mjs" => "application/javascript",
            "css" => "text/css",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "html" => "text/html",
            _ => "application/octet-stream",
        };
        let immutable = extension != "html";
        return asset_response(mime, immutable, file);
    }

    serve_index(&st)
}

/// Serves the decompressed `index.html` SPA shell as a `text/html` response.
pub fn serve_index(st: &AppState) -> Response {
    let Some(file) = st.frontend_assets.get("index.html") else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    asset_response("text/html", false, file)
}
