//! # Administrative Handlers
//!
//! Operator-facing dashboard, runtime metrics, and forced session eviction.
//! These routes sit behind the admin authentication middleware.

use axum::{
    extract::State,
    response::{Html, IntoResponse},
    Json,
};
use tracing::{debug, info};

use super::extractors::ValidProjectName;
use super::project_count;
use crate::dto::AdminMetricsResponse;
use crate::errors::{ok_json, AppError};
use crate::state::{cancel_session, AppState};
use crate::utils::html_escape;

/// `GET /admin` — renders the server-side administrative HTML dashboard.
pub async fn admin_dashboard(State(state): State<AppState>) -> impl IntoResponse {
    let map = state.sessions.lock().await;
    let mut session_info = Vec::new();
    for (name, sess_arc) in map.iter() {
        if let Ok(sess) = sess_arc.try_lock() {
            session_info.push(serde_json::json!({
                "name": name,
                "pid": sess.build.as_ref().and_then(|ctx| ctx.process.as_ref()).map(crate::process::RunningProcess::pid),
                "age": std::time::Instant::now().duration_since(sess.last_accessed).as_secs(),
            }));
        }
    }

    let history = state.history.lock().await;

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8"><title>EasyTex Admin</title>
    <style>
        body {{ font-family: system-ui; background: #0f172a; color: #f8fafc; padding: 2rem; max-width: 1200px; margin: 0 auto; }}
        table {{ width: 100%; border-collapse: collapse; margin-top: 1rem; background: #1e293b; border-radius: 8px; overflow: hidden; }}
        th, td {{ padding: 1rem; text-align: left; border-bottom: 1px solid #334155; }}
        th {{ background: #334155; color: #94a3b8; font-weight: 600; text-transform: uppercase; font-size: 0.75rem; letter-spacing: 0.05em; }}
        tr:last-child td {{ border-bottom: none; }}
        h1 {{ color: #38bdf8; margin-bottom: 2rem; }}
        h2 {{ color: #f1f5f9; margin-top: 3rem; }}
        .btn {{ padding: 0.5rem 1rem; cursor: pointer; background: #ef4444; border: none; color: white; border-radius: 4px; font-weight: 600; }}
        .btn:hover {{ background: #dc2626; }}
        .stats {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 1.5rem; margin-bottom: 3rem; }}
        .stat-card {{ background: #1e293b; padding: 1.5rem; border-radius: 8px; border: 1px solid #334155; }}
        .stat-val {{ font-size: 2rem; font-weight: 700; color: #38bdf8; }}
        .stat-label {{ color: #94a3b8; font-size: 0.875rem; }}
    </style>
</head>
<body>
    <h1>EasyTex Admin</h1>
    <div class="stats">
        <div class="stat-card"><div class="stat-val">{count}</div><div class="stat-label">Active Sessions</div></div>
        <div class="stat-card"><div class="stat-val">{hist_count}</div><div class="stat-label">Total Builds</div></div>
    </div>
    <h2>Active Sessions</h2>
    <table>
        <thead><tr><th>Project</th><th>PID</th><th>Idle Time</th><th>Action</th></tr></thead>
        <tbody>{sessions}</tbody>
    </table>
    <h2>Recent Build History</h2>
    <table>
        <thead><tr><th>Project</th><th>Label</th><th>Time</th><th>Duration</th><th>Status</th></tr></thead>
        <tbody>{history}</tbody>
    </table>
</body>
</html>"#,
        count = map.len(),
        hist_count = history.len(),
        sessions = session_info.iter().map(|s| {
            let name = s["name"].as_str().unwrap_or_default();
            let escaped_name = html_escape(name);
            format!(
                "<tr><td>{}</td><td>{:?}</td><td>{}s</td><td><button class='btn' onclick=\"const h={{'X-EasyTex-Request':'true'}};const t=localStorage.getItem('easytex_admin_token');if(t)h.Authorization='Bearer '+t;fetch('/api/admin/kill/{}', {{method:'POST', headers:h}}).then(()=>location.reload())\">Kill</button></td></tr>",
                escaped_name,
                s["pid"],
                s["age"],
                escaped_name
            )
        }).collect::<String>(),
        history = history.iter().rev().map(|h| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{:.1}s</td><td>{}</td></tr>",
                html_escape(&h.project),
                html_escape(&h.label),
                html_escape(&h.timestamp),
                h.duration,
                html_escape(&h.status)
            )
        }).collect::<String>()
    );

    Html(html)
}

/// `GET /api/admin/metrics` — exposes operational counters for monitoring.
pub async fn admin_metrics(State(state): State<AppState>) -> impl IntoResponse {
    let projects = project_count(&state).await;
    let (active_sessions, session_arcs) = {
        let map = state.sessions.lock().await;
        (map.len(), map.values().cloned().collect::<Vec<_>>())
    };
    let mut active_builds = 0usize;
    for session in session_arcs {
        if let Ok(session) = session.try_lock() {
            if session.build.as_ref().is_some_and(|ctx| ctx.process.is_some()) {
                active_builds += 1;
            }
        }
    }
    let history_entries = state.history.lock().await.len();

    Json(AdminMetricsResponse {
        projects,
        active_sessions,
        active_builds,
        available_build_slots: state.build_semaphore.available_permits(),
        max_concurrent_builds: state.config.max_concurrent_builds,
        history_entries,
        read_only: state.config.read_only,
        auth_required: state.config.require_auth || state.config.admin_token.is_some(),
    })
}

/// `POST /api/admin/kill/:name` — forcibly terminates a project's build session.
pub async fn admin_kill(
    State(state): State<AppState>,
    ValidProjectName(name): ValidProjectName,
) -> Result<impl IntoResponse, AppError> {
    let sess_arc = state.sessions.lock().await.remove(&name);
    if let Some(sess_arc) = sess_arc {
        info!("Killing build session for {name}");
        cancel_session(&mut *sess_arc.lock().await).await;
        info!("Session terminated for {name}");
    } else {
        debug!("No active session to kill for {name}");
    }
    Ok(ok_json())
}
