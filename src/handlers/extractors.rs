//! # Custom Axum Extractors Module
//!
//! Typed request extractors centralizing project-name validation and project
//! existence checks, so individual handlers no longer need to call
//! `safe_path` / `is_valid_project_name` themselves.

use axum::{
    async_trait,
    extract::{FromRequestParts, Path},
    http::request::Parts,
};
use std::path::PathBuf;

use crate::{errors::AppError, state::AppState, utils::safe_path};

/// Extracts and validates a project name (without checking that `EasyTex.toml` exists).
///
/// Used for `/api/create/:name`, where the project does not yet exist.
pub struct ValidProjectName(pub String);

#[async_trait]
impl FromRequestParts<AppState> for ValidProjectName {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let Path(name) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| AppError::BadRequest("Missing project name".into()))?;
        if safe_path(&state.root, &name).is_none() {
            return Err(AppError::BadRequest("Invalid project name".into()));
        }
        Ok(ValidProjectName(name))
    }
}

/// Extracts the directory of an existing project (verifying `EasyTex.toml` is present).
///
/// Used for the majority of `/api/:cmd/:name` routes that operate on a project
/// that must already exist.
pub struct ProjectDir {
    pub name: String,
    pub dir: PathBuf,
}

#[async_trait]
impl FromRequestParts<AppState> for ProjectDir {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let Path(name) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| AppError::BadRequest("Missing project name".into()))?;
        let dir = safe_path(&state.root, &name)
            .ok_or_else(|| AppError::BadRequest("Invalid project name".into()))?;
        if tokio::fs::metadata(dir.join("EasyTex.toml")).await.is_err() {
            return Err(AppError::NotFound("Project not found".into()));
        }
        Ok(ProjectDir { name, dir })
    }
}
