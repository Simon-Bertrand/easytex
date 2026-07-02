//! # Axum Route Handlers & Dashboard API Module
//!
//! This module forms the API gateway of `EasyTex`. It is split into focused
//! sub-modules, one per concern:
//!
//! * [`middleware`] — authentication, CSRF, write-guard, and admin middlewares.
//! * [`extractors`] — typed request extractors validating project names/dirs.
//! * [`projects`] — project lifecycle (list, create, delete, status, capabilities).
//! * [`builds`] — compilation triggers, cancellation, previews, and SSE streams.
//! * [`files`] — file and config read/write operations.
//! * [`editor`] — formatting, linting, and `SyncTeX` helpers.
//! * [`admin`] — administrative dashboard and metrics.
//! * [`pdf`] — compiled PDF delivery.
//! * [`static_files`] — embedded `SolidJS` dashboard asset delivery.
//!
//! The [`build_router`] function assembles all of these into a single typed
//! Axum [`Router`], wiring the appropriate middleware layers onto each route
//! group.

pub mod admin;
pub mod builds;
pub mod editor;
pub mod extractors;
pub mod files;
pub mod middleware;
pub mod pdf;
pub mod projects;
pub mod static_files;

use axum::{
    middleware as axum_middleware,
    routing::{get, post},
    Router,
};

use crate::events;
use crate::state::AppState;
use crate::utils::is_valid_project_name;

use middleware::{admin_auth_middleware, auth_middleware, csrf_middleware, write_guard_middleware};

/// Sends a log string to an existing session's SSE channel. No-ops if no session exists,
/// avoiding ghost sessions from operations on projects with no open editor.
pub(crate) async fn session_log(state: &AppState, name: &str, lvl: &str, message: impl Into<String>) {
    let map = state.sessions.lock().await;
    if let Some(arc) = map.get(name) {
        let _ = arc.lock().await.tx.send(events::log(lvl, message.into()));
    }
}

/// Returns the sorted list of valid project names present under the workspace root.
pub(crate) async fn project_names(st: &AppState) -> Vec<String> {
    let mut items = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&st.root).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let Ok(ft) = e.file_type().await else { continue };
            if !ft.is_dir() {
                continue;
            }
            if tokio::fs::metadata(e.path().join("EasyTex.toml")).await.is_err() {
                continue;
            }
            if let Some(n) = e.file_name().to_str().filter(|n| is_valid_project_name(n)) {
                items.push(n.to_string());
            }
        }
    }
    items.sort();
    items
}

/// Counts the number of recognized project directories under the workspace root.
pub(crate) async fn project_count(st: &AppState) -> usize {
    let mut count = 0;
    if let Ok(mut rd) = tokio::fs::read_dir(&st.root).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let Ok(ft) = e.file_type().await else { continue };
            if !ft.is_dir() {
                continue;
            }
            if tokio::fs::metadata(e.path().join("EasyTex.toml")).await.is_err() {
                continue;
            }
            if e.file_name().to_str().is_some_and(is_valid_project_name) {
                count += 1;
            }
        }
    }
    count
}

/// Builds the complete, typed Axum router for the `EasyTex` HTTP API.
///
/// Routes are grouped by the middleware they require:
///
/// * `public` — no authentication (health checks).
/// * `read_api` — bearer auth only (GET read endpoints + SSE).
/// * `lint_api` — auth + CSRF, but not the write-guard (linting does not mutate files).
/// * `write_api` — auth + CSRF + write-guard (all mutating endpoints).
/// * `admin` — admin bearer auth + CSRF (dashboard, metrics, session eviction).
///
/// The embedded `SolidJS` dashboard is served from the unauthenticated fallback.
pub fn build_router(state: AppState) -> Router {
    // Routes publiques (pas d'auth)
    let public = Router::new()
        .route("/health", get(|| async { "OK" }))
        .route("/ready", get(|| async { "OK" }));

    // Routes de lecture protégées (auth seulement)
    let read_api = Router::new()
        .route("/api/projects", get(projects::handle_list_projects))
        .route("/api/capabilities", get(projects::handle_capabilities))
        .route("/api/status/:name", get(projects::handle_status))
        .route("/api/preview/:name", get(builds::handle_preview))
        .route("/api/builds/:name", get(builds::handle_list_builds))
        .route("/api/config/:name", get(files::handle_read_config))
        .route("/api/file/:name", get(files::handle_read_file))
        .route("/api/files/:name", get(files::handle_list_files))
        .route("/api/synctex/:name", get(editor::handle_synctex))
        .route("/api/js/:name", get(|| async { axum::http::StatusCode::GONE }))
        .route("/pdf/:name", get(pdf::handle_pdf))
        .route("/events/:name", get(builds::sse_handler))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // Route lint (POST mais pas write_guard — ne mute pas les fichiers)
    let lint_api = Router::new()
        .route("/api/lint/:name", post(editor::handle_lint))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            csrf_middleware,
        ))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // Routes de mutation (auth + CSRF + write_guard)
    let write_api = Router::new()
        .route("/api/create/:name", post(projects::handle_create))
        .route("/api/delete/:name", post(projects::handle_delete))
        .route("/api/run/:name", post(builds::handle_run))
        .route("/api/cancel/:name", post(builds::handle_cancel))
        .route("/api/clean/:name", post(builds::handle_clean))
        .route("/api/format/:name", post(editor::handle_format))
        .route("/api/config/:name", post(files::handle_write_config))
        .route("/api/file/:name", post(files::handle_write_file))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            write_guard_middleware,
        ))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            csrf_middleware,
        ))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // Routes admin (admin_auth + CSRF pour les mutations)
    let admin = Router::new()
        .route("/admin", get(admin::admin_dashboard))
        .route("/api/admin/metrics", get(admin::admin_metrics))
        .route("/api/admin/kill/:name", post(admin::admin_kill))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            csrf_middleware,
        ))
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            admin_auth_middleware,
        ));

    Router::new()
        .merge(public)
        .merge(read_api)
        .merge(lint_api)
        .merge(write_api)
        .merge(admin)
        .fallback(static_files::static_handler)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::{watch, Mutex};
    use tower::ServiceExt;

    #[allow(clippy::unused_async)]
    async fn build_test_app() -> Router {
        let tmp = tempfile::TempDir::new().unwrap();
        let (shutdown_tx, _) = watch::channel(false);
        let state = crate::state::AppState {
            root: tmp.path().to_path_buf(),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            config: Arc::new(crate::config::GlobalConfig::default()),
            build_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            history: Arc::new(Mutex::new(vec![])),
            history_path: tmp.path().join("history.json"),
            capabilities: crate::capabilities::RuntimeCapabilities::detect(false),
            frontend_assets: Arc::new(crate::frontend_assets::FrontendAssets::load().unwrap()),
            cleanup_task: Arc::new(std::sync::OnceLock::new()),
            shutdown: Arc::new(shutdown_tx),
        };
        // Keep the temp dir alive for the lifetime of the test by leaking it; tests are short-lived.
        std::mem::forget(tmp);
        build_router(state)
    }

    #[tokio::test]
    async fn health_returns_ok() {
        let app = build_test_app().await;
        let res = app
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn list_projects_returns_json() {
        let app = build_test_app().await;
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/projects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn create_project_without_csrf_returns_403() {
        let app = build_test_app().await;
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/create/myproject")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn post_to_nonexistent_project_returns_404() {
        let app = build_test_app().await;
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/run/nonexistent")
                    .header("X-EasyTex-Request", "true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn static_assets_have_immutable_cache_header() {
        let app = build_test_app().await;
        let res = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().contains_key("etag"));
    }
}
