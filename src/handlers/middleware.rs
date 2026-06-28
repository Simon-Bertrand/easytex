//! # Axum Middleware Module
//!
//! Contains the cross-cutting request guards applied to route groups by
//! [`crate::handlers::build_router`]: bearer authentication, CSRF protection,
//! read-only write-guarding, and administrative authentication.

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::errors::AppError;
use crate::state::AppState;

/// Middleware: rejects requests lacking a valid bearer token when auth is required.
pub async fn auth_middleware(State(st): State<AppState>, request: Request, next: Next) -> Response {
    if !protected_authorized(request.headers(), &st) {
        return unauthorized();
    }
    next.run(request).await
}

/// Middleware: requires the `X-EasyTex-Request` header on mutating `POST` requests.
pub async fn csrf_middleware(request: Request, next: Next) -> Response {
    if request.method() == Method::POST && !has_csrf_header(request.headers()) {
        return csrf_error();
    }
    next.run(request).await
}

/// Middleware: blocks mutating requests when the server runs in read-only mode.
pub async fn write_guard_middleware(
    State(st): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if st.config.read_only {
        return AppError::ReadOnly.into_response();
    }
    next.run(request).await
}

/// Middleware: requires a valid admin bearer token for `/admin` routes.
pub async fn admin_auth_middleware(
    State(st): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if !admin_authorized(request.headers(), &st) {
        return unauthorized();
    }
    next.run(request).await
}

/// Authorizes admin-level operations by verifying the Bearer token in headers.
fn admin_authorized(headers: &HeaderMap, state: &AppState) -> bool {
    bearer_authorized(headers, state)
}

fn bearer_authorized(headers: &HeaderMap, state: &AppState) -> bool {
    let Some(token) = state.config.admin_token.as_deref() else {
        return !state.config.require_auth;
    };
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|v| v == token)
}

fn auth_required(state: &AppState) -> bool {
    state.config.require_auth || state.config.admin_token.is_some()
}

fn protected_authorized(headers: &HeaderMap, state: &AppState) -> bool {
    !auth_required(state) || bearer_authorized(headers, state)
}

/// Verifies that mutative browser-originated requests came from the `EasyTex` UI client.
fn has_csrf_header(headers: &HeaderMap) -> bool {
    headers
        .get("X-EasyTex-Request")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| v == "true")
}

fn csrf_error() -> Response {
    (
        StatusCode::FORBIDDEN,
        "CSRF protection: X-EasyTex-Request header is missing or invalid",
    )
        .into_response()
}

/// Helper producing standard unauthorized responses.
fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "Admin token required").into_response()
}
