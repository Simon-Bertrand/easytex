//! # File & Config Handlers
//!
//! Reading and writing individual project source files and the project's
//! `EasyTex.toml` configuration, plus listing editable files.

use axum::{
    extract::{Query, State},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use std::path::Path as FsPath;

use super::extractors::ProjectDir;
use crate::config::{read_cfg, Config};
use crate::dto::{ConfigResponse, FileListResponse, FileResponse};
use crate::errors::{ok_json, AppError};
use crate::fs_safety;
use crate::state::AppState;
use crate::utils::{is_valid_entrypoint, MAX_CONFIG_SIZE};

/// Input raw TOML wrapper representing saving project configs.
#[derive(Deserialize)]
pub struct ConfigInput {
    /// Raw TOML settings string.
    pub raw: String,
}

/// Query parameters selecting a specific target project file relative path.
#[derive(Deserialize)]
pub struct FileQuery {
    /// Desired sandboxed file path.
    path: Option<String>,
}

/// Payload sent by editor save actions containing the new text payload buffer.
#[derive(Deserialize)]
pub struct FileInput {
    /// Textual document buffer to save.
    content: String,
    /// Custom relative path target.
    path: Option<String>,
}

/// Resolves the absolute sandboxed path of a project file (defaulting to the entrypoint).
async fn project_file_path(
    st: &AppState,
    name: &str,
    project_dir: &FsPath,
    path: Option<String>,
) -> Result<fs_safety::ProjectFile, AppError> {
    let (cfg, _) = read_cfg(&st.root, name).await;
    let relative_path = path.unwrap_or(cfg.entrypoint);
    fs_safety::resolve_project_file(project_dir, relative_path).await
}

/// `GET /api/file/:name` — reads a single project source file.
pub async fn handle_read_file(
    State(st): State<AppState>,
    project: ProjectDir,
    Query(query): Query<FileQuery>,
) -> Result<impl IntoResponse, AppError> {
    let file = project_file_path(&st, &project.name, &project.dir, query.path).await?;
    let content =
        fs_safety::read_text_limited(&file.absolute_path, st.config.max_read_file_size_bytes)
            .await?;
    Ok(Json(FileResponse {
        content,
        path: file.relative_path,
    }))
}

/// `POST /api/file/:name` — writes a single project source file.
pub async fn handle_write_file(
    State(st): State<AppState>,
    project: ProjectDir,
    Json(input): Json<FileInput>,
) -> Result<impl IntoResponse, AppError> {
    let file = project_file_path(&st, &project.name, &project.dir, input.path).await?;
    fs_safety::write_text_limited(
        &file.absolute_path,
        &input.content,
        st.config.max_edit_file_size_bytes,
    )
    .await?;
    Ok(ok_json())
}

/// `GET /api/files/:name` — lists all editable files within the project.
pub async fn handle_list_files(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    let files = fs_safety::list_project_files(project.dir, st.config.max_project_files).await?;
    Ok(Json(FileListResponse {
        files: files.files,
        complete: files.complete,
    }))
}

/// `GET /api/config/:name` — returns the raw `EasyTex.toml` content.
pub async fn handle_read_config(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<impl IntoResponse, AppError> {
    let (_, raw) = read_cfg(&st.root, &project.name).await;
    Ok(Json(ConfigResponse { raw }))
}

/// `POST /api/config/:name` — validates and persists a new `EasyTex.toml`.
pub async fn handle_write_config(
    State(_st): State<AppState>,
    project: ProjectDir,
    Json(input): Json<ConfigInput>,
) -> Result<impl IntoResponse, AppError> {
    if input.raw.len() > MAX_CONFIG_SIZE {
        return Err(AppError::PayloadTooLarge(format!(
            "Config file too large (max {MAX_CONFIG_SIZE} bytes)"
        )));
    }

    let cfg = toml::from_str::<Config>(&input.raw)
        .map_err(|_| AppError::BadRequest("Invalid TOML syntax".into()))?;

    if !is_valid_entrypoint(&cfg.entrypoint) {
        return Err(AppError::BadRequest(
            "Invalid entrypoint: must be a .tex file".into(),
        ));
    }
    if let Some(cmd) = &cfg.format_command {
        let parts: Vec<&str> = cmd.split_whitespace().collect();
        if !parts.is_empty() && parts[0] != "tex-fmt" {
            return Err(AppError::BadRequest(
                "Only the 'tex-fmt' formatting utility is permitted for security reasons".into(),
            ));
        }
    }

    let config_path = project.dir.join("EasyTex.toml");
    fs_safety::write_text_limited(&config_path, &input.raw, MAX_CONFIG_SIZE).await?;
    Ok(ok_json())
}
