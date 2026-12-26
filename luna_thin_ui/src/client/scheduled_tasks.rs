//! `/api/scheduled-tasks`. All times are in the server's time zone.

use super::http_client::{FileClient, McpApiError};
use serde::{Deserialize, Serialize};

pub const WEEK_DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// When a task runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Repeat {
    /// `at`: `YYYY-MM-DDTHH:MM`.
    Once { at: String },
    Hourly { minute: u32 },
    /// `time`: `HH:MM`.
    Daily { time: String },
    Weekly { days: Vec<String>, time: String },
    Monthly { day: u32, time: String },
    Cron { expr: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Scheduled,
    Running,
    Paused,
    Finished,
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LastRun {
    /// `running`, `ok`, `stopped`, `skipped` or `failed`.
    pub status: String,
    pub text: String,
    pub error: Option<String>,
    /// `None` once the conversation was deleted.
    pub conversation_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScheduledTask {
    pub id: String,
    pub title: Option<String>,
    pub prompt: String,
    pub repeat: Repeat,
    /// "Every Monday at 09:00".
    pub schedule_text: String,
    pub profile: Option<String>,
    /// `None`: every run starts a new conversation.
    pub conversation_id: Option<String>,
    pub conversation_title: Option<String>,
    pub state: TaskState,
    pub next_run_text: Option<String>,
    pub last_run: Option<LastRun>,
}

impl ScheduledTask {
    pub fn label(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.prompt)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskList {
    /// e.g. `Europe/Warsaw`.
    pub timezone: String,
    /// Current server time, `YYYY-MM-DDTHH:MM`.
    pub now: String,
    pub default_profile: String,
    pub profiles: Vec<String>,
    pub tasks: Vec<ScheduledTask>,
}

/// What the editor saves.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskInput {
    pub title: Option<String>,
    pub prompt: String,
    pub repeat: Repeat,
    pub profile: Option<String>,
    pub conversation_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    Pause,
    Resume,
    Run,
}

const ROOT: &str = "scheduled-tasks";

/// A message that can be shown as is.
fn readable(e: McpApiError) -> String {
    match e {
        // Our own 404s carry a code; this one is an unknown route.
        McpApiError::Api { status: 404, code, .. } if code.is_empty() => {
            "This Luna server is too old to manage scheduled tasks. Update it first.".into()
        }
        McpApiError::Transport(e) => {
            tracing::warn!(error = %e, "Scheduled tasks request failed");
            "Can't reach the Luna server".into()
        }
        e => e.to_string(),
    }
}

impl FileClient {
    pub async fn scheduled_tasks(&self) -> Result<TaskList, String> {
        let text = self.api_send(reqwest::Method::GET, &[ROOT], None).await.map_err(readable)?;
        serde_json::from_str(&text).map_err(|e| format!("Invalid response from the server: {e}"))
    }

    /// Create a task, or replace task `id`.
    pub async fn save_scheduled_task(&self, id: Option<&str>, input: &TaskInput) -> Result<(), String> {
        let body = serde_json::to_value(input).map_err(|e| e.to_string())?;
        match id {
            Some(id) => self.api_send(reqwest::Method::PUT, &[ROOT, id], Some(&body)).await,
            None => self.api_send(reqwest::Method::POST, &[ROOT], Some(&body)).await,
        }
        .map(|_| ())
        .map_err(readable)
    }

    pub async fn delete_scheduled_task(&self, id: &str) -> Result<(), String> {
        self.api_send(reqwest::Method::DELETE, &[ROOT, id], None).await.map(|_| ()).map_err(readable)
    }

    pub async fn act_on_scheduled_task(&self, id: &str, action: TaskAction) -> Result<(), String> {
        let action = match action {
            TaskAction::Pause => "pause",
            TaskAction::Resume => "resume",
            TaskAction::Run => "run",
        };
        self.api_send(reqwest::Method::POST, &[ROOT, id, action], None).await.map(|_| ()).map_err(readable)
    }
}
