//! # Editor Tooling Handlers
//!
//! Formatting (`tex-fmt`), linting (`chktex`), and `SyncTeX` bidirectional
//! coordinate lookups between the source editor and the compiled PDF.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::path::Path as FsPath;
use tokio::process::Command;

use super::extractors::ProjectDir;
use super::session_log;
use crate::artifacts::get_preview_paths;
use crate::config::read_cfg;
use crate::dto::{LintResponse, SynctexEditResponse, SynctexViewResponse};
use crate::errors::AppError;
use crate::state::AppState;
use crate::utils::{is_valid_entrypoint, safe_project_file};

/// Coordinate mapping request payload configuring `SyncTeX` navigation search queries.
#[derive(Deserialize)]
pub struct SynctexQuery {
    /// Operational mode. Typically `"edit"` (PDF-to-Source) or `"view"` (Source-to-PDF).
    mode: String,
    /// Compilation page number (1-based index) clicked inside the PDF.
    page: Option<u32>,
    /// Horizontal click coordinate (PDF points).
    x: Option<f32>,
    /// Vertical click coordinate (PDF points).
    y: Option<f32>,
    /// Editor cursor source line.
    line: Option<u32>,
    /// Editor cursor source column.
    col: Option<u32>,
    /// Editor target source path.
    path: Option<String>,
}

/// `POST /api/format/:name` — formats the project entrypoint with `tex-fmt`.
pub async fn handle_format(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<Response, AppError> {
    if !st.capabilities.format {
        return Err(AppError::DependencyMissing("tex-fmt"));
    }

    let _permit = st
        .tool_semaphore
        .try_acquire()
        .map_err(|_| AppError::BadRequest("Too many concurrent tool invocations".into()))?;

    let (cfg, _) = read_cfg(&st.root, &project.name).await;
    let cmd_str = cfg.format_command.unwrap_or_else(|| "tex-fmt".into());
    let parts: Vec<&str> = cmd_str.split_whitespace().collect();
    if parts.is_empty() {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }

    let program = parts[0];
    if program != "tex-fmt" {
        return Ok((
            StatusCode::BAD_REQUEST,
            "Only the 'tex-fmt' formatting utility is permitted for security reasons.",
        )
            .into_response());
    }

    let mut args: Vec<String> = parts[1..].iter().map(|s| (*s).to_string()).collect();
    if !args.iter_mut().any(|a| {
        let found = a.contains("{file}");
        if found {
            *a = a.replace("{file}", &cfg.entrypoint);
        }
        found
    }) {
        args.push(cfg.entrypoint);
    }

    let output = Command::new(program)
        .args(&args)
        .current_dir(&project.dir)
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let message = if stdout.trim().is_empty() {
                format!("Formatted successfully with '{program}'.")
            } else {
                format!("Formatted: {}", stdout.trim())
            };
            session_log(&st, &project.name, "ok", message).await;
            Ok(StatusCode::OK.into_response())
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = format!("Format command '{program}' failed: {}", stderr.trim());
            session_log(&st, &project.name, "err", message.clone()).await;
            Ok((StatusCode::BAD_REQUEST, message).into_response())
        }
        Err(e) => {
            let message = format!("Failed to execute format command '{program}': {e}");
            session_log(&st, &project.name, "err", message.clone()).await;
            Ok((StatusCode::BAD_REQUEST, message).into_response())
        }
    }
}

/// `POST /api/lint/:name` — lints the project entrypoint with `chktex`.
pub async fn handle_lint(
    State(st): State<AppState>,
    project: ProjectDir,
) -> Result<Response, AppError> {
    if !st.capabilities.lint {
        return Err(AppError::DependencyMissing("chktex"));
    }

    let _permit = st
        .tool_semaphore
        .try_acquire()
        .map_err(|_| AppError::BadRequest("Too many concurrent tool invocations".into()))?;

    let (cfg, _) = read_cfg(&st.root, &project.name).await;
    if !is_valid_entrypoint(&cfg.entrypoint) {
        return Ok((
            StatusCode::BAD_REQUEST,
            "Invalid entrypoint: must be a .tex file",
        )
            .into_response());
    }

    match Command::new("chktex")
        .arg(&cfg.entrypoint)
        .current_dir(&project.dir)
        .output()
        .await
    {
        Ok(output) => Ok(Json(LintResponse {
            ok: output.status.success(),
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
        .into_response()),
        Err(e) => Err(AppError::Internal(format!("Failed to execute chktex: {e}"))),
    }
}

/// `GET /api/synctex/:name` — resolves `SyncTeX` coordinates between source and PDF.
pub async fn handle_synctex(
    State(st): State<AppState>,
    project: ProjectDir,
    Query(query): Query<SynctexQuery>,
) -> Response {
    if !st.capabilities.synctex {
        return (
            StatusCode::NOT_FOUND,
            "SyncTeX is unavailable: synctex is not in PATH",
        )
            .into_response();
    }

    let (cfg, _) = read_cfg(&st.root, &project.name).await;
    let Some((pdf_path, synctex_path)) = get_preview_paths(&project.dir, &cfg.entrypoint).await
    else {
        return (StatusCode::NOT_FOUND, "PDF not found for SyncTeX").into_response();
    };
    if tokio::fs::metadata(&synctex_path).await.is_err() {
        return (
            StatusCode::NOT_FOUND,
            "SyncTeX data not found; rebuild the project",
        )
            .into_response();
    }

    match query.mode.as_str() {
        "edit" => synctex_edit(&project.dir, &pdf_path, &query).await,
        "view" => {
            let entry = query.path.clone().unwrap_or_else(|| cfg.entrypoint.clone());
            if safe_project_file(&project.dir, &entry).await.is_none() {
                return StatusCode::FORBIDDEN.into_response();
            }
            synctex_view(&project.dir, &pdf_path, &cfg.entrypoint, query).await
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn synctex_edit(project_dir: &FsPath, pdf_path: &FsPath, query: &SynctexQuery) -> Response {
    let output = Command::new("synctex")
        .args([
            "edit",
            "-o",
            &format!(
                "{}:{}:{}:{}",
                query.page.unwrap_or(1),
                query.x.unwrap_or(0.0),
                query.y.unwrap_or(0.0),
                pdf_path.display()
            ),
        ])
        .current_dir(project_dir)
        .output()
        .await;

    let Ok(output) = output else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return (StatusCode::BAD_REQUEST, error.trim().to_string()).into_response();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let file = synctex_value(&stdout, "Input:").unwrap_or_default();
    let line = synctex_num(&stdout, "Line:", 1);
    let column = synctex_num(&stdout, "Column:", 1);

    if file.is_empty() {
        return (StatusCode::NOT_FOUND, "SyncTeX source location not found").into_response();
    }

    let Some(file) = project_dir.join(&file).canonicalize().ok().and_then(|p| {
        p.strip_prefix(project_dir)
            .ok()
            .map(|p| p.to_string_lossy().to_string())
    }) else {
        return StatusCode::FORBIDDEN.into_response();
    };

    Json(SynctexEditResponse { file, line, column }).into_response()
}

async fn synctex_view(
    project_dir: &FsPath,
    pdf_path: &FsPath,
    entrypoint: &str,
    query: SynctexQuery,
) -> Response {
    let entry = query.path.unwrap_or_else(|| entrypoint.to_string());
    let output = Command::new("synctex")
        .args([
            "view",
            "-i",
            &format!("{}:{}:{}", query.line.unwrap_or(1), query.col.unwrap_or(1), entry),
            "-o",
            &pdf_path.to_string_lossy(),
        ])
        .current_dir(project_dir)
        .output()
        .await;

    let Ok(output) = output else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return (StatusCode::BAD_REQUEST, error.trim().to_string()).into_response();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let page = synctex_num(&stdout, "Page:", 1);
    let x = synctex_num(&stdout, "x:", 0.0);
    let y = synctex_num(&stdout, "y:", 0.0);

    Json(SynctexViewResponse { page, x, y }).into_response()
}

fn synctex_value(output: &str, prefix: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.strip_prefix(prefix)
            .map(|value| value.trim().to_string())
    })
}

fn synctex_num<T: std::str::FromStr + Copy>(output: &str, prefix: &str, default: T) -> T {
    synctex_value(output, prefix)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
