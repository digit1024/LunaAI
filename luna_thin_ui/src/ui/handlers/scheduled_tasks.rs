//! Scheduled tasks page: list, actions and the editor.

use std::collections::BTreeSet;
use std::time::Duration;

use cosmic::app;
use cosmic::widget::text_editor;

use crate::client::scheduled_tasks::{
    Repeat, ScheduledTask, TaskAction, TaskInput, TaskList, TaskState, WEEK_DAYS,
};
use crate::ui::app::{ConnectionStatus, LunaThinApp, Message, Page};
use crate::ui::handlers::mcp::ensure_file_client;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatKind {
    Once,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Cron,
}

/// State of the scheduled tasks page.
#[derive(Default)]
pub struct TasksState {
    pub list: Option<TaskList>,
    pub error: Option<String>,
    pub editor: Option<TaskEditor>,
    /// Task whose deletion waits for confirmation.
    pub confirm_delete: Option<String>,
    /// Task with a request in flight.
    pub busy: Option<String>,
}

/// The form keeps a value for every kind of schedule, so switching between
/// them loses nothing.
pub struct TaskEditor {
    /// `None` for a new task.
    pub id: Option<String>,
    pub prompt: text_editor::Content,
    pub title: String,
    pub kind: RepeatKind,
    pub date: String,
    pub time: String,
    pub minute: String,
    pub days: BTreeSet<&'static str>,
    pub day: String,
    pub expr: String,
    pub profile: Option<String>,
    pub conversation_id: Option<String>,
    /// Title of the conversation the task already uses.
    pub own_conversation: Option<(String, String)>,
    pub saving: bool,
    pub error: Option<String>,
}

impl TaskEditor {
    /// `now`: server time, `YYYY-MM-DDTHH:MM`.
    fn new(task: Option<&ScheduledTask>, now: &str) -> Self {
        let mut e = Self {
            id: task.map(|t| t.id.clone()),
            prompt: text_editor::Content::with_text(task.map_or("", |t| &t.prompt)),
            title: task.and_then(|t| t.title.clone()).unwrap_or_default(),
            kind: RepeatKind::Daily,
            date: now.split('T').next().unwrap_or_default().to_string(),
            time: "09:00".into(),
            minute: "0".into(),
            days: BTreeSet::from(["mon"]),
            day: "1".into(),
            expr: String::new(),
            profile: task.and_then(|t| t.profile.clone()),
            conversation_id: task.and_then(|t| t.conversation_id.clone()),
            own_conversation: task.and_then(|t| {
                let title = t.conversation_title.clone().unwrap_or_else(|| "Deleted conversation".into());
                Some((t.conversation_id.clone()?, title))
            }),
            saving: false,
            error: None,
        };
        match task.map(|t| t.repeat.clone()) {
            None => {}
            Some(Repeat::Once { at }) => {
                e.kind = RepeatKind::Once;
                if let Some((date, time)) = at.split_once('T') {
                    (e.date, e.time) = (date.into(), time.into());
                }
            }
            Some(Repeat::Hourly { minute }) => (e.kind, e.minute) = (RepeatKind::Hourly, minute.to_string()),
            Some(Repeat::Daily { time }) => (e.kind, e.time) = (RepeatKind::Daily, time),
            Some(Repeat::Weekly { days, time }) => {
                (e.kind, e.time) = (RepeatKind::Weekly, time);
                e.days = WEEK_DAYS.into_iter().filter(|d| days.iter().any(|x| x == d)).collect();
            }
            Some(Repeat::Monthly { day, time }) => {
                (e.kind, e.day, e.time) = (RepeatKind::Monthly, day.to_string(), time);
            }
            Some(Repeat::Cron { expr }) => (e.kind, e.expr) = (RepeatKind::Cron, expr),
        }
        e
    }

    /// What to save, or what is wrong with the form. The server checks the
    /// rest (times, dates, cron syntax).
    fn input(&self) -> Result<TaskInput, String> {
        let prompt = self.prompt.text().trim().to_string();
        if prompt.is_empty() {
            return Err("Describe what Luna should do".into());
        }
        let time = self.time.trim().to_string();
        let number = |s: &str, what: &str| s.trim().parse::<u32>().map_err(|_| format!("{what} must be a number"));
        let repeat = match self.kind {
            RepeatKind::Once => Repeat::Once { at: format!("{}T{time}", self.date.trim()) },
            RepeatKind::Hourly => Repeat::Hourly { minute: number(&self.minute, "Minutes past the hour")? },
            RepeatKind::Daily => Repeat::Daily { time },
            RepeatKind::Weekly => Repeat::Weekly {
                days: WEEK_DAYS.iter().filter(|d| self.days.contains(*d)).map(|d| d.to_string()).collect(),
                time,
            },
            RepeatKind::Monthly => Repeat::Monthly { day: number(&self.day, "Day of the month")?, time },
            RepeatKind::Cron => Repeat::Cron { expr: self.expr.trim().to_string() },
        };
        Ok(TaskInput {
            title: Some(self.title.trim().to_string()).filter(|t| !t.is_empty()),
            prompt,
            repeat,
            profile: self.profile.clone(),
            conversation_id: self.conversation_id.clone(),
        })
    }
}

#[derive(Debug, Clone)]
pub enum TasksMsg {
    Refresh,
    Loaded(Result<TaskList, String>),
    Act(String, TaskAction),
    Delete(String),
    DeleteConfirm,
    DeleteDismiss,
    /// An action finished.
    Done(Result<(), String>),
    // Editor
    New,
    Edit(String),
    CloseEditor,
    Prompt(text_editor::Action),
    Title(String),
    Kind(RepeatKind),
    Date(String),
    Time(String),
    Minute(String),
    ToggleDay(&'static str),
    Day(String),
    Expr(String),
    Profile(Option<String>),
    Conversation(Option<String>),
    Save,
    Saved(Result<(), String>),
}

fn wrap(m: TasksMsg) -> Message {
    Message::Tasks(m)
}

const NOT_CONNECTED: &str = "Not connected to the server";

impl LunaThinApp {
    /// How often to reload the list; `None` while it isn't shown.
    pub(crate) fn tasks_refresh_interval(&self) -> Option<Duration> {
        let shown = self.current_page == Page::ScheduledTasks
            && self.connection_status == ConnectionStatus::Connected
            && self.tasks.editor.is_none();
        let running = self.tasks.list.iter().flat_map(|l| &l.tasks).any(|t| t.state == TaskState::Running);
        shown.then(|| Duration::from_secs(if running { 3 } else { 20 }))
    }
}

/// Fetch the list.
pub fn load(app: &mut LunaThinApp) -> app::Task<Message> {
    if app.connection_status != ConnectionStatus::Connected {
        return app::Task::none();
    }
    let client = ensure_file_client(app);
    app::Task::perform(
        async move {
            wrap(TasksMsg::Loaded(match client {
                Some(c) => c.scheduled_tasks().await,
                None => Err(NOT_CONNECTED.into()),
            }))
        },
        cosmic::Action::App,
    )
}

pub fn handle_scheduled_task_messages(app: &mut LunaThinApp, message: Message) -> Option<app::Task<Message>> {
    let Message::Tasks(msg) = message else {
        return None;
    };
    Some(handle(app, msg))
}

fn handle(app: &mut LunaThinApp, msg: TasksMsg) -> app::Task<Message> {
    use TasksMsg as M;
    match msg {
        M::Refresh => return load(app),
        M::Loaded(Ok(list)) => {
            app.tasks.list = Some(list);
            app.tasks.error = None;
        }
        M::Loaded(Err(e)) => app.tasks.error = Some(e),
        M::Act(id, action) => {
            app.tasks.busy = Some(id.clone());
            app.tasks.confirm_delete = None;
            let client = ensure_file_client(app);
            return app::Task::perform(
                async move {
                    wrap(M::Done(match client {
                        Some(c) => c.act_on_scheduled_task(&id, action).await,
                        None => Err(NOT_CONNECTED.into()),
                    }))
                },
                cosmic::Action::App,
            );
        }
        M::Delete(id) => app.tasks.confirm_delete = Some(id),
        M::DeleteDismiss => app.tasks.confirm_delete = None,
        M::DeleteConfirm => {
            let Some(id) = app.tasks.confirm_delete.take() else {
                return app::Task::none();
            };
            app.tasks.busy = Some(id.clone());
            let client = ensure_file_client(app);
            return app::Task::perform(
                async move {
                    wrap(M::Done(match client {
                        Some(c) => c.delete_scheduled_task(&id).await,
                        None => Err(NOT_CONNECTED.into()),
                    }))
                },
                cosmic::Action::App,
            );
        }
        M::Done(result) => {
            app.tasks.busy = None;
            match result {
                Ok(()) => app.inline_error = None,
                Err(e) => app.inline_error = Some(e),
            }
            return load(app);
        }
        M::New | M::Edit(_) => {
            let Some(list) = app.tasks.list.as_ref() else {
                return app::Task::none();
            };
            let task = match &msg {
                M::Edit(id) => list.tasks.iter().find(|t| t.id == *id),
                _ => None,
            };
            app.tasks.editor = Some(TaskEditor::new(task, &list.now));
            app.tasks.confirm_delete = None;
            app.inline_error = None;
        }
        M::CloseEditor => {
            app.tasks.editor = None;
            return load(app);
        }
        M::Save => {
            let Some(editor) = app.tasks.editor.as_mut().filter(|e| !e.saving) else {
                return app::Task::none();
            };
            let input = match editor.input() {
                Ok(input) => input,
                Err(e) => {
                    editor.error = Some(e);
                    return app::Task::none();
                }
            };
            editor.saving = true;
            editor.error = None;
            let id = editor.id.clone();
            let client = ensure_file_client(app);
            return app::Task::perform(
                async move {
                    wrap(M::Saved(match client {
                        Some(c) => c.save_scheduled_task(id.as_deref(), &input).await,
                        None => Err(NOT_CONNECTED.into()),
                    }))
                },
                cosmic::Action::App,
            );
        }
        M::Saved(Ok(())) => {
            app.tasks.editor = None;
            return load(app);
        }
        M::Saved(Err(e)) => {
            if let Some(editor) = app.tasks.editor.as_mut() {
                editor.saving = false;
                editor.error = Some(e);
            }
        }
        edit => {
            if let Some(editor) = app.tasks.editor.as_mut() {
                match edit {
                    M::Prompt(action) => editor.prompt.perform(action),
                    M::Title(v) => editor.title = v,
                    M::Kind(v) => editor.kind = v,
                    M::Date(v) => editor.date = v,
                    M::Time(v) => editor.time = v,
                    M::Minute(v) => editor.minute = v,
                    M::ToggleDay(d) => {
                        if !editor.days.remove(d) {
                            editor.days.insert(d);
                        }
                    }
                    M::Day(v) => editor.day = v,
                    M::Expr(v) => editor.expr = v,
                    M::Profile(v) => editor.profile = v,
                    M::Conversation(v) => editor.conversation_id = v,
                    _ => {}
                }
            }
        }
    }
    app::Task::none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(repeat: serde_json::Value) -> ScheduledTask {
        serde_json::from_value(serde_json::json!({
            "id": "a", "title": "T", "prompt": "Do it", "repeat": repeat,
            "schedule_text": "", "profile": "coder", "conversation_id": "c", "conversation_title": null,
            "state": "scheduled", "next_run_text": null, "last_run": null,
        }))
        .unwrap()
    }

    #[test]
    fn editing_without_changes_saves_the_same_task() {
        for repeat in [
            serde_json::json!({"kind": "once", "at": "2026-12-27T09:00"}),
            serde_json::json!({"kind": "hourly", "minute": 5}),
            serde_json::json!({"kind": "daily", "time": "07:30"}),
            serde_json::json!({"kind": "weekly", "days": ["mon", "sun"], "time": "09:00"}),
            serde_json::json!({"kind": "monthly", "day": 31, "time": "18:00"}),
            serde_json::json!({"kind": "cron", "expr": "*/10 * * * *"}),
        ] {
            let t = task(repeat.clone());
            let input = TaskEditor::new(Some(&t), "2026-12-26T21:40").input().unwrap();
            assert_eq!(serde_json::to_value(&input.repeat).unwrap(), repeat);
            assert_eq!((input.title, input.prompt), (t.title, t.prompt));
            assert_eq!((input.profile, input.conversation_id), (t.profile, t.conversation_id));
        }
    }

    #[test]
    fn form_problems_are_reported() {
        let mut e = TaskEditor::new(None, "2026-12-26T21:40");
        assert!(e.input().unwrap_err().contains("Describe"));
        e.prompt = text_editor::Content::with_text("hi");
        assert_eq!(e.input().unwrap().repeat, Repeat::Daily { time: "09:00".into() });
        e.kind = RepeatKind::Monthly;
        e.day = "first".into();
        assert_eq!(e.input().unwrap_err(), "Day of the month must be a number");
        e.kind = RepeatKind::Once;
        assert_eq!(e.input().unwrap().repeat, Repeat::Once { at: "2026-12-26T09:00".into() });
    }
}
