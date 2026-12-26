//! Managing scheduled tasks from the apps. All routes are behind the api_key
//! layer. Times in requests and responses are server-local.
//!
//! - `GET /api/scheduled-tasks`: time zone, profiles and all tasks.
//! - `POST /api/scheduled-tasks`, `PUT /api/scheduled-tasks/{id}`: create or
//!   replace a task ([`TaskInput`]).
//! - `DELETE /api/scheduled-tasks/{id}`
//! - `POST /api/scheduled-tasks/{id}/pause | resume | run`

// Helpers return the ready error response so handlers can early-return it.
#![allow(clippy::result_large_err)]

use super::handlers::ServerContext;
use super::mcp_api::api_error;
use crate::services::schedule_service::Repeat;
use crate::services::{TaskError, TaskInput};
use crate::storage::ScheduledJob;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Serialize;
use std::sync::Arc;

const MAX_LISTED: usize = 200;

#[derive(Serialize)]
struct TaskList {
    /// IANA name of the zone every time is in.
    timezone: String,
    /// Current server-local time, `YYYY-MM-DDTHH:MM`.
    now: String,
    default_profile: String,
    profiles: Vec<String>,
    tasks: Vec<TaskView>,
}

#[derive(Serialize)]
struct TaskView {
    id: String,
    title: Option<String>,
    prompt: String,
    /// Structured schedule, for the editor.
    repeat: Repeat,
    /// The same for people: "Every Monday at 09:00".
    schedule_text: String,
    profile: Option<String>,
    /// `None`: every run starts a new conversation.
    conversation_id: Option<String>,
    conversation_title: Option<String>,
    /// `scheduled`, `running`, `paused`, `finished` or `failed`.
    state: &'static str,
    next_run_text: Option<String>,
    last_run: Option<LastRun>,
}

#[derive(Serialize)]
struct LastRun {
    /// `ok`, `stopped`, `skipped` or `failed`.
    status: String,
    text: String,
    error: Option<String>,
    /// Set while the conversation still exists.
    conversation_id: Option<String>,
}

fn view(ctx: &ServerContext, job: ScheduledJob, now: i64) -> TaskView {
    let svc = &ctx.schedule_service;
    let title_of = |id: &Option<String>| {
        id.as_deref().and_then(|id| ctx.storage.conversation_title(id).ok().flatten())
    };
    let state = match job.status.as_str() {
        "running" => "running",
        "pending" if job.run_now => "running",
        "pending" if job.paused => "paused",
        "pending" => "scheduled",
        "completed" => "finished",
        _ => "failed",
    };
    let last_conversation = job.last_conversation_id.clone().filter(|_| title_of(&job.last_conversation_id).is_some());
    // Tasks that ended before last runs were recorded only have an error.
    let last_run = match (&job.last_run_status, state) {
        (None, "failed") => Some(("failed".to_string(), job.updated_at_utc_secs)),
        (None, "running") if last_conversation.is_some() => Some(("running".to_string(), now)),
        (status, _) => status.clone().zip(job.last_run_at_utc_secs),
    }
    .map(|(status, at)| LastRun {
        status,
        text: svc.friendly_time(at, now),
        error: job.error_message.clone(),
        conversation_id: last_conversation,
    });
    TaskView {
        repeat: svc.repeat_of(&job),
        schedule_text: svc.describe(&job),
        conversation_title: title_of(&job.conversation_id),
        state,
        next_run_text: (state == "scheduled").then(|| svc.friendly_time(job.run_at_utc_secs, now)),
        last_run,
        id: job.id,
        title: job.title,
        prompt: job.message,
        profile: job.profile_name,
        conversation_id: job.conversation_id,
    }
}

fn task_error(e: TaskError) -> Response {
    match e {
        TaskError::NotFound => api_error(StatusCode::NOT_FOUND, "not_found", "This task no longer exists"),
        TaskError::Running => {
            api_error(StatusCode::CONFLICT, "running", "This task is running right now. Try again when it's done.")
        }
        TaskError::Invalid(m) => api_error(StatusCode::BAD_REQUEST, "invalid", m),
        TaskError::Internal(e) => {
            tracing::warn!(error = %e, "Scheduled task request failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Luna couldn't save the task")
        }
    }
}

fn respond(ctx: &ServerContext, status: StatusCode, result: Result<ScheduledJob, TaskError>) -> Response {
    match result {
        Ok(job) => (status, Json(view(ctx, job, chrono::Utc::now().timestamp()))).into_response(),
        Err(e) => task_error(e),
    }
}

fn check_profile(ctx: &ServerContext, input: &TaskInput) -> Result<(), Response> {
    match input.profile.as_deref() {
        Some(p) if !p.is_empty() && !ctx.config.profiles.contains_key(p) => {
            Err(task_error(TaskError::Invalid(format!("There is no profile named '{p}'"))))
        }
        _ => Ok(()),
    }
}

pub(super) async fn list_handler(State(ctx): State<Arc<ServerContext>>) -> Response {
    let now = chrono::Utc::now().timestamp();
    let jobs = match ctx.storage.list_scheduled_jobs(None, MAX_LISTED) {
        Ok(jobs) => jobs,
        Err(e) => return task_error(e.into()),
    };
    let mut profiles: Vec<String> = ctx.config.profiles.keys().cloned().collect();
    profiles.sort();
    Json(TaskList {
        timezone: ctx.schedule_service.timezone().to_string(),
        now: ctx.schedule_service.local_iso(now),
        default_profile: ctx.config.default.clone(),
        profiles,
        tasks: jobs.into_iter().map(|j| view(&ctx, j, now)).collect(),
    })
    .into_response()
}

pub(super) async fn create_handler(State(ctx): State<Arc<ServerContext>>, Json(input): Json<TaskInput>) -> Response {
    if let Err(r) = check_profile(&ctx, &input) {
        return r;
    }
    respond(&ctx, StatusCode::CREATED, ctx.schedule_service.create(input))
}

pub(super) async fn update_handler(
    State(ctx): State<Arc<ServerContext>>,
    Path(id): Path<String>,
    Json(input): Json<TaskInput>,
) -> Response {
    if let Err(r) = check_profile(&ctx, &input) {
        return r;
    }
    respond(&ctx, StatusCode::OK, ctx.schedule_service.update(&id, input))
}

pub(super) async fn delete_handler(State(ctx): State<Arc<ServerContext>>, Path(id): Path<String>) -> Response {
    match ctx.schedule_service.delete(&id) {
        Ok(()) => Json(serde_json::json!({"deleted": true})).into_response(),
        Err(e) => task_error(e),
    }
}

pub(super) async fn pause_handler(State(ctx): State<Arc<ServerContext>>, Path(id): Path<String>) -> Response {
    respond(&ctx, StatusCode::OK, ctx.schedule_service.pause(&id))
}

pub(super) async fn resume_handler(State(ctx): State<Arc<ServerContext>>, Path(id): Path<String>) -> Response {
    respond(&ctx, StatusCode::OK, ctx.schedule_service.resume(&id))
}

pub(super) async fn run_handler(State(ctx): State<Arc<ServerContext>>, Path(id): Path<String>) -> Response {
    respond(&ctx, StatusCode::OK, ctx.schedule_service.run_now(&id))
}

#[cfg(test)]
mod tests {
    use crate::server::http::{create_http_router, tests::test_ctx};
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    async fn call(app: &axum::Router, key: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("x-api-key", key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn manage_a_task_over_http() {
        let ctx = test_ctx("test-key-0123456789abcdef");
        let key = ctx.server_cfg.api_key.clone();
        let app = create_http_router(ctx.clone());
        const ROOT: &str = "/api/scheduled-tasks";
        assert_eq!(call(&app, "wrong", "GET", ROOT, Value::Null).await.0, StatusCode::UNAUTHORIZED);

        let weekly = json!({"kind": "weekly", "days": ["mon"], "time": "09:00"});
        let (status, task) = call(&app, &key, "POST", ROOT,
            json!({"title": "Digest", "prompt": "What's new?", "repeat": weekly})).await;
        assert_eq!(status, StatusCode::CREATED, "{task}");
        assert_eq!(task["schedule_text"], "Every Monday at 09:00");
        assert_eq!(task["repeat"], weekly);
        assert_eq!(task["state"], "scheduled");
        assert!(task["next_run_text"].as_str().unwrap().ends_with("at 09:00"));
        let one = format!("{ROOT}/{}", task["id"].as_str().unwrap());

        let (status, task) = call(&app, &key, "PUT", &one,
            json!({"prompt": "Tidy", "repeat": {"kind": "daily", "time": "07:30"}})).await;
        assert_eq!((status, &task["schedule_text"]), (StatusCode::OK, &json!("Every day at 07:30")));

        for (action, state) in [("pause", "paused"), ("resume", "scheduled"), ("run", "running")] {
            let (status, task) = call(&app, &key, "POST", &format!("{one}/{action}"), Value::Null).await;
            assert_eq!((status, &task["state"]), (StatusCode::OK, &json!(state)), "{action}");
        }

        let (_, list) = call(&app, &key, "GET", ROOT, Value::Null).await;
        assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(list["now"].as_str().unwrap().len(), 16);
        assert!(!list["timezone"].as_str().unwrap().is_empty());

        // A run in progress blocks editing.
        let id = task["id"].as_str().unwrap();
        ctx.storage.set_scheduled_job_running(id, 0).unwrap();
        let (status, e) = call(&app, &key, "PUT", &one,
            json!({"prompt": "x", "repeat": {"kind": "hourly", "minute": 0}})).await;
        assert_eq!((status, &e["code"]), (StatusCode::CONFLICT, &json!("running")));

        assert_eq!(call(&app, &key, "DELETE", &one, Value::Null).await.0, StatusCode::OK);
        assert_eq!(call(&app, &key, "DELETE", &one, Value::Null).await.0, StatusCode::NOT_FOUND);

        for bad in [
            json!({"prompt": " ", "repeat": weekly}),
            json!({"prompt": "x", "repeat": {"kind": "once", "at": "2020-01-01T09:00"}}),
            json!({"prompt": "x", "repeat": {"kind": "cron", "expr": "nonsense"}}),
            json!({"prompt": "x", "repeat": weekly, "profile": "no-such-profile"}),
            json!({"prompt": "x", "repeat": weekly, "conversation_id": "missing"}),
        ] {
            let (status, e) = call(&app, &key, "POST", ROOT, bad).await;
            assert_eq!((status, &e["code"]), (StatusCode::BAD_REQUEST, &json!("invalid")), "{e}");
        }
    }
}
