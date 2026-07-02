//! # Compiled PDF Delivery Handler
//!
//! Streams the latest (or a specific historic) successful preview PDF for a
//! project, with optional attachment-download semantics.

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::path::{Path as FsPath, PathBuf};
use tracing::{debug, info, warn};

use crate::artifacts::{success_preview_by_run, valid_success_run};
use crate::config::read_cfg;
use crate::errors::AppError;
use crate::state::AppState;
use crate::utils::safe_path;

/// Query options configuring PDF file retrieval.
#[derive(Deserialize)]
pub struct PdfQuery {
    /// Optional field triggering full document file attachment download mode in browser headers.
    pub dl: Option<String>,
    /// Target specific compile run ID from history, falls back to the latest success if `None`.
    pub run: Option<String>,
}

/// Resolves the PDF path for a given run, or the latest success (using session cache if available).
async fn preview_pdf_path(
    project_dir: &FsPath,
    entrypoint: &str,
    run: Option<&str>,
    cached_run: Option<&str>,
) -> Option<PathBuf> {
    if let Some(run) = run {
        return success_preview_by_run(project_dir, entrypoint, run)
            .await
            .map(|p| p.pdf_path);
    }
    // Try cached run id first to avoid a full directory scan.
    if let Some(cached) = cached_run {
        if let Some(p) = success_preview_by_run(project_dir, entrypoint, cached).await {
            return Some(p.pdf_path);
        }
    }
    crate::artifacts::latest_success_preview(project_dir, entrypoint)
        .await
        .map(|p| p.pdf_path)
}

/// `GET /pdf/:name` — serves the compiled preview PDF for a project.
pub async fn handle_pdf(
    Path(name): Path<String>,
    Query(q): Query<PdfQuery>,
    State(st): State<AppState>,
) -> Response {
    let Some(proj) = safe_path(&st.root, &name) else {
        warn!("PDF request denied - invalid project path: {}", name);
        return StatusCode::BAD_REQUEST.into_response();
    };

    debug!("PDF request for project: {}", name);

    let (cfg, _) = read_cfg(&st.root, &name).await;
    let cached_run = if q.run.is_none() {
        let map = st.sessions.lock().await;
        map.get(&name)
            .and_then(|arc| arc.try_lock().ok())
            .and_then(|sess| sess.last_success_run.clone())
    } else {
        None
    };
    let Some(path) = preview_pdf_path(&proj, &cfg.entrypoint, q.run.as_deref(), cached_run.as_deref()).await else {
        let map = st.sessions.lock().await;
        if let Some(sess_arc) = map.get(&name) {
            let sess = sess_arc.lock().await;
            if sess.build.as_ref().is_some_and(|ctx| ctx.process.is_some()) {
                debug!("PDF request deferred - build in progress for: {}", name);
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
        }

        warn!("PDF not found for project: {}", name);
        return StatusCode::NOT_FOUND.into_response();
    };

    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => {
            info!("Serving PDF for {}: {:?}", name, path.file_name());
            f
        }
        Err(e) => {
            warn!("Failed to open PDF for {}: {}", name, e);
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    if let Ok(metadata) = file.metadata().await {
        if metadata.len() > st.config.max_pdf_size_bytes {
            return AppError::PayloadTooLarge(format!(
                "PDF too large ({} bytes, max {} bytes)",
                metadata.len(),
                st.config.max_pdf_size_bytes
            ))
            .into_response();
        }
    }

    let stream = tokio_util::io::ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let mut res = body.into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/pdf"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-store, must-revalidate"),
    );

    if q.dl.as_deref() == Some("1") {
        let suffix = q
            .run
            .as_deref()
            .filter(|run| valid_success_run(run))
            .map(|run| format!("-{run}"))
            .unwrap_or_default();
        let cd = format!("attachment; filename=\"{name}{suffix}.pdf\"");
        if let Ok(val) = header::HeaderValue::from_str(&cd) {
            headers.insert(header::CONTENT_DISPOSITION, val);
            info!("Downloading PDF for {}", name);
        }
    }

    res
}
