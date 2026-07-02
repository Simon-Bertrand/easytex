//! # Build & Preview Handlers
//!
//! Compilation triggers (manual builds, cancellation, clean), preview/artifact
//! listing, and the Server-Sent Events stream (with its incremental file
//! watcher) used to push live compile logs to the dashboard.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    Json,
};
use notify::{RecursiveMode, Watcher};
use std::{path::Path as FsPath, time::Duration};
use tracing::{debug, info, trace, warn};

use super::extractors::ProjectDir;
use super::session_log;
use crate::artifacts::{latest_success_preview, success_preview_by_run, success_previews};
use crate::builder::run_build;
use crate::config::read_cfg;
use crate::dto::{BuildArtifactResponse, PreviewResponse};
use crate::errors::{ok_json, AppError};
use crate::events;
use crate::state::{cancel_build, get_or_create_session, AppState, BuildPriority};
use crate::utils::safe_path;

/// Extensions list monitored by the notify-watcher loop to trigger incremental builds.
const WATCH_EXTENSIONS: &[&str] = &[
    "tex", "toml", "bib", "sty", "cls", "png", "jpg", "pdf", "tikz", "eps", "svg",
];

/// Simple extension check mapping paths to allowed categories.
fn extension_matches(path: &FsPath, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| allowed.contains(&s.to_ascii_lowercase().as_str()))
}

/// `POST /api/run/:name` — triggers a manual compilation of the project.
pub async fn handle_run(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    info!("Build requested for {}", project.name);
    run_build(st, project.name, BuildPriority::Manual, "Manual Build").await;
    Ok(StatusCode::OK)
}

/// `POST /api/cancel/:name` — cancels an in-flight compilation, if any.
pub async fn handle_cancel(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    let map = st.sessions.lock().await;
    if let Some(arc) = map.get(&project.name) {
        let mut sess = arc.lock().await;
        cancel_build(&mut sess).await;
        let _ = sess.tx.send(events::status("Idle"));
        let _ = sess.tx.send(events::log("err", "Build cancelled by user."));
    }
    Ok(ok_json())
}

/// `POST /api/clean/:name` — removes the project's `build/` directory.
pub async fn handle_clean(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    {
        let map = st.sessions.lock().await;
        if let Some(arc) = map.get(&project.name) {
            let mut sess = arc.lock().await;
            cancel_build(&mut sess).await;
            let _ = sess.tx.send(events::status("Idle"));
        }
    }
    if let Err(e) = tokio::fs::remove_dir_all(project.dir.join("build")).await {
        debug!("Clean skipped or failed for {}: {}", project.name, e);
    }
    session_log(&st, &project.name, "ok", "Cleaned build directory.").await;
    Ok(ok_json())
}

/// `GET /api/preview/:name` — returns metadata about the latest successful PDF.
pub async fn handle_preview(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<Response, AppError> {
    let (cfg, _) = read_cfg(&st.root, &project.name).await;
    let cached_run = {
        let map = st.sessions.lock().await;
        map.get(&project.name)
            .and_then(|arc| arc.try_lock().ok())
            .and_then(|sess| sess.last_success_run.clone())
    };
    let preview = if let Some(run) = cached_run.as_deref() {
        success_preview_by_run(&project.dir, &cfg.entrypoint, run)
            .await
            .or(latest_success_preview(&project.dir, &cfg.entrypoint).await)
    } else {
        latest_success_preview(&project.dir, &cfg.entrypoint).await
    };
    let Some(preview) = preview else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let size = tokio::fs::metadata(&preview.pdf_path)
        .await
        .map_or(0, |m| m.len());

    Ok(Json(PreviewResponse {
        run: preview.run,
        built_at_ms: preview.built_at_ms,
        pdf_size_bytes: size,
    })
    .into_response())
}

/// `GET /api/builds/:name` — lists all successful historic build artifacts.
pub async fn handle_list_builds(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    let (cfg, _) = read_cfg(&st.root, &project.name).await;
    let previews = success_previews(&project.dir, &cfg.entrypoint).await;
    let mut builds = Vec::with_capacity(previews.len());
    for preview in previews {
        let size = tokio::fs::metadata(&preview.pdf_path)
            .await
            .map_or(0, |m| m.len());
        builds.push(BuildArtifactResponse {
            run: preview.run,
            built_at_ms: preview.built_at_ms,
            pdf_size_bytes: size,
        });
    }

    Ok(Json(builds))
}

/// Installs a filesystem watcher on the project and spawns the rebuild loop.
///
/// Returns `Err(Response)` with a 500 if the OS watcher cannot be created or registered.
async fn setup_watcher(
    st: &AppState,
    sess: &mut crate::state::Session,
    name: &str,
) -> Result<(), Response> {
    let proj_dir = st
        .root
        .join(name)
        .canonicalize()
        .unwrap_or_else(|_| st.root.join(name));
    let (cfg, _) = read_cfg(&st.root, name).await;
    let has_preview = latest_success_preview(&proj_dir, &cfg.entrypoint)
        .await
        .is_some();

    let (tx_ev, mut rx_ev) = tokio::sync::mpsc::channel(100);
    let name_watcher = name.to_string();
    let proj_dir_c = proj_dir.clone();
    let tx_ev_c = tx_ev.clone();
    let sess_tx_c = sess.tx.clone();

    let watcher =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(ev) => {
                for path in ev.paths {
                    if path.components().any(|c| c.as_os_str() == "build") {
                        continue;
                    }
                    if extension_matches(&path, WATCH_EXTENSIONS) {
                        trace!("File modified: {:?}", path);
                        info!(
                            "Watcher [{}]: Modification detected in {:?}",
                            name_watcher,
                            path.file_name().unwrap_or_default()
                        );
                        if let Ok(abs_path) = path.canonicalize() {
                            if let Ok(rel_path) = abs_path.strip_prefix(&proj_dir_c) {
                                let rel_str = rel_path.to_string_lossy().to_string();
                                debug!("Broadcasting file_changed for {rel_str}");
                                let _ = sess_tx_c.send(events::file_changed(rel_str));
                            }
                        }
                        let _ = tx_ev_c.try_send(());
                        break;
                    }
                }
            }
            Err(e) => warn!("File watcher error for {name_watcher}: {e}"),
        });

    let Ok(mut w) = watcher else {
        warn!("Failed to create file watcher for {name}");
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };
    if let Err(e) = w.watch(&proj_dir, RecursiveMode::Recursive) {
        warn!("Failed to watch {}: {e}", proj_dir.display());
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    sess.watcher = Some(Box::new(w));

    let st_c = st.clone();
    let name_c = name.to_string();
    sess.watcher_task = Some(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if has_preview {
            info!("Skipping initial build for {name_c} — recent preview exists");
        } else {
            info!("Initial build triggered for {name_c}");
            run_build(st_c.clone(), name_c.clone(), BuildPriority::Auto, "Initial Build").await;
        }
        while rx_ev.recv().await.is_some() {
            tokio::time::sleep(Duration::from_millis(300)).await;
            while rx_ev.try_recv().is_ok() {}
            info!("Auto-build triggered for {name_c}");
            run_build(st_c.clone(), name_c.clone(), BuildPriority::Auto, "Auto-Build").await;
        }
    }));
    Ok(())
}

/// `GET /events/:name` — Server-Sent Events stream of live compile logs.
///
/// Lazily installs a filesystem watcher on first connection, which triggers an
/// initial build and subsequent debounced incremental rebuilds on file changes.
pub async fn sse_handler(Path(name): Path<String>, State(st): State<AppState>) -> Response {
    if safe_path(&st.root, &name).is_none() {
        warn!("SSE connection rejected - invalid project: {name}");
        return StatusCode::BAD_REQUEST.into_response();
    }

    info!("SSE connection established for project: {name}");

    let sess_arc = get_or_create_session(&st, &name).await;
    let mut sess = sess_arc.lock().await;

    if sess.watcher.is_none() {
        debug!("Setting up file watcher for {name}");
        if let Err(resp) = setup_watcher(&st, &mut sess, &name).await {
            return resp;
        }
    }

    let tx = sess.tx.clone();
    drop(sess);

    let mut rx = tx.subscribe();
    let mut shutdown_rx = st.shutdown.subscribe();
    let stream = async_stream::stream! {
        debug!("SSE stream started for {}", name);
        loop {
            tokio::select! {
                result = rx.recv() => match result {
                    Ok(msg) => yield Ok::<Event, std::convert::Infallible>(Event::default().data(msg)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        warn!("SSE message lag detected for {}", name);
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        info!("SSE stream closed for {}", name);
                        break;
                    },
                },
                _ = shutdown_rx.changed() => {
                    info!("SSE stream closing due to server shutdown for {}", name);
                    break;
                },
            }
        }
    };

    Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response()
}
