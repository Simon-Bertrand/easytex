//! # Project Lifecycle Handlers
//!
//! Listing, creating, deleting, status inspection, and capability reporting for
//! sandboxed LaTeX projects.

use axum::{extract::State, response::IntoResponse, Json};
use tracing::info;

use super::extractors::{ProjectDir, ValidProjectName};
use super::project_names;
use crate::dto::{ProjectStatusResponse, ProjectsResponse};
use crate::errors::{ok_json, AppError};
use crate::fs_safety;
use crate::state::{cancel_session, AppState};
use crate::utils::rand_hex_string;

/// `GET /api/projects` — lists every recognized project under the workspace root.
pub async fn handle_list_projects(
    State(st): State<AppState>,
) -> Result<impl IntoResponse, AppError> {
    let items = project_names(&st).await;
    info!("Listed {} projects", items.len());
    Ok(Json(ProjectsResponse { projects: items }))
}

/// `GET /api/capabilities` — reports detected host tooling capabilities.
pub async fn handle_capabilities(State(st): State<AppState>) -> Result<impl IntoResponse, AppError> {
    Ok(Json(st.capabilities.clone()))
}

/// `GET /api/status/:name` — reports whether a build is currently running.
pub async fn handle_status(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    let map = st.sessions.lock().await;
    let status = if let Some(sess_arc) = map.get(&project.name) {
        if let Ok(sess) = sess_arc.try_lock() {
            match sess.build.as_ref() {
                Some(ctx) if ctx.process.is_some() => "building",
                Some(_) => "queued",
                None => "idle",
            }
        } else {
            "locked"
        }
    } else {
        "idle"
    };
    Ok(Json(ProjectStatusResponse {
        status: status.to_string(),
    }))
}

/// `POST /api/create/:name` — scaffolds a new templated project directory.
pub async fn handle_create(
    State(st): State<AppState>,
    ValidProjectName(name): ValidProjectName,
) -> Result<impl IntoResponse, AppError> {
    let p = st.root.join(&name);
    if tokio::fs::metadata(&p).await.is_ok() {
        return Err(AppError::Conflict("Project already exists".into()));
    }
    let tmp = st
        .root
        .join(format!(".easytex-create-{}-{}", name, rand_hex_string(12)));
    if let Err(e) = tokio::fs::create_dir(&tmp).await {
        return Err(AppError::Internal(format!("Failed to create project: {e}")));
    }
    let files = [
        ("EasyTex.toml", "entrypoint = \"main.tex\"\n"),
        (
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nHello, LaTeX!\n\\end{document}",
        ),
    ];
    for (file, content) in files {
        if let Err(e) = fs_safety::write_text_limited(
            &tmp.join(file),
            content,
            st.config.max_edit_file_size_bytes,
        )
        .await
        {
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            return Err(AppError::Internal(format!("Failed to write {file}: {e:?}")));
        }
    }
    if let Err(e) = tokio::fs::rename(&tmp, &p).await {
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        return Err(AppError::Internal(format!(
            "Failed to finalize project: {e}"
        )));
    }
    Ok(ok_json())
}

/// `POST /api/delete/:name` — cancels the session and removes the project config.
pub async fn handle_delete(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    if let Some(sess_arc) = st.sessions.lock().await.remove(&project.name) {
        let mut sess = sess_arc.lock().await;
        cancel_session(&mut sess).await;
    }
    if let Err(e) = tokio::fs::remove_file(project.dir.join("EasyTex.toml")).await {
        return Err(AppError::Internal(format!("Failed to delete config: {e}")));
    }
    Ok(ok_json())
}
