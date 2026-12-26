//! Scheduled tasks page: the list and the editor.

use cosmic::{
    iced::{Alignment, Color, Length},
    widget::{button, container, dropdown, scrollable, text, text_editor::text_editor, text_input, Column, Row, Space},
    Element,
};

use crate::client::scheduled_tasks::{Repeat, ScheduledTask, TaskAction, TaskList, TaskState, WEEK_DAYS};
use crate::ui::app::{ConnectionStatus, LunaThinApp, Message};
use crate::ui::handlers::scheduled_tasks::{RepeatKind, TaskEditor, TasksMsg as M};
use crate::ui::widgets::page_header;

const GREY: Color = Color::from_rgb(0.6, 0.6, 0.6);
const AMBER: Color = Color::from_rgb(0.85, 0.6, 0.0);
const BLUE: Color = Color::from_rgb(0.35, 0.6, 0.95);
const ERROR_TEXT: Color = Color::from_rgb(0.9, 0.35, 0.3);
/// Recent conversations offered in the editor.
const MAX_CONVERSATIONS: usize = 30;

fn msg(m: M) -> Message {
    Message::Tasks(m)
}

fn colored(s: impl Into<String>, color: Color) -> Element<'static, Message> {
    text(s.into()).size(12).class(cosmic::style::Text::Color(color)).into()
}

fn card<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content).padding(16).width(Length::Fill).class(cosmic::style::Container::Card).into()
}

fn labeled<'a>(label: &'static str, input: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Column::new().spacing(4).push(text(label).size(12)).push(input).into()
}

pub fn scheduled_tasks_page(app: &LunaThinApp) -> Element<'_, Message> {
    let connected = app.connection_status == ConnectionStatus::Connected;
    let list = app.tasks.list.as_ref().filter(|_| connected);
    let mut content = Column::new().spacing(16).padding(16).push(page_header::subpage_header(
        "Scheduled tasks",
        "appointment-soon-symbolic",
        list.map(|l| format!("{} tasks", l.tasks.len())),
    ));
    if let Some(error) = &app.inline_error {
        content = content.push(crate::ui::widgets::error_banner(error, Message::DismissError));
    }
    if !connected {
        content = content.push(card(text("Connect to a server to view scheduled tasks").size(14)));
        return scrollable(content).into();
    }
    if let Some(error) = &app.tasks.error {
        content = content.push(card(
            Row::new()
                .spacing(8)
                .align_y(Alignment::Center)
                .push(text(error.as_str()).size(14).width(Length::Fill))
                .push(button::standard("Try again").on_press(msg(M::Refresh))),
        ));
    }
    match (list, &app.tasks.editor) {
        (Some(list), Some(editor)) => content = content.push(editor_view(app, list, editor)),
        (Some(list), None) => {
            content = content.push(
                Row::new()
                    .push(Space::new().width(Length::Fill))
                    .push(button::suggested("New task").on_press(msg(M::New))),
            );
            if list.tasks.is_empty() {
                content = content.push(card(
                    Column::new().spacing(8).push(text("No scheduled tasks").size(16)).push(colored(
                        "Create one here, or ask Luna: \"Every weekday at 8, tell me what's on my calendar.\"",
                        GREY,
                    )),
                ));
            }
            for task in &list.tasks {
                content = content.push(task_card(app, task));
            }
            content = content.push(timezone_note(list));
        }
        (None, _) if app.tasks.error.is_none() => content = content.push(card(text("Loading…").size(14))),
        (None, _) => {}
    }
    scrollable(content).into()
}

fn timezone_note(list: &TaskList) -> Element<'static, Message> {
    colored(format!("Times are in {}, the server's time zone.", list.timezone), GREY)
}

fn task_card<'a>(app: &'a LunaThinApp, task: &'a ScheduledTask) -> Element<'a, Message> {
    let running = task.state == TaskState::Running;
    let (state, color) = match task.state {
        TaskState::Scheduled => ("", GREY),
        TaskState::Running => ("Running…", BLUE),
        TaskState::Paused => ("Paused", AMBER),
        TaskState::Finished => ("Finished", GREY),
        TaskState::Failed => ("Failed", ERROR_TEXT),
    };
    // First line only: a prompt can be long.
    let mut label: String = task.label().lines().next().unwrap_or_default().chars().take(120).collect();
    if label.len() < task.label().len() {
        label.push('…');
    }
    let mut col = Column::new()
        .spacing(4)
        .push(
            Row::new()
                .spacing(8)
                .push(text(label).size(16).width(Length::Fill))
                .push(colored(state, color)),
        )
        .push(text(task.schedule_text.as_str()).size(14));
    if let Some(next) = &task.next_run_text {
        col = col.push(colored(format!("Next: {next}"), GREY));
    }
    if let Some(run) = task.last_run.as_ref().filter(|_| !running) {
        let what = match run.status.as_str() {
            "ok" => "Last run",
            "stopped" => "Stopped",
            "skipped" => "Skipped",
            _ => "Failed",
        };
        col = col.push(colored(format!("{what}: {}", run.text), GREY));
        if let Some(error) = run.error.as_ref().filter(|_| run.status != "ok") {
            col = col.push(colored(error.clone(), ERROR_TEXT));
        }
    }

    if app.tasks.confirm_delete.as_deref() == Some(task.id.as_str()) {
        return card(
            col.push(Space::new().height(4))
                .push(text("Delete this task? It will not run again. Its conversations are kept.").size(13))
                .push(
                    Row::new()
                        .spacing(8)
                        .push(button::destructive("Delete").on_press(msg(M::DeleteConfirm)))
                        .push(button::standard("Keep").on_press(msg(M::DeleteDismiss))),
                ),
        );
    }

    let idle = app.tasks.busy.as_deref() != Some(task.id.as_str());
    let action = |label: &'static str, m: M| button::text(label).on_press_maybe(idle.then(|| msg(m)));
    let act = |label, a| action(label, M::Act(task.id.clone(), a));
    let mut row = Row::new().spacing(4);
    if !running {
        row = row.push(act("Run now", TaskAction::Run));
    }
    if task.state == TaskState::Scheduled {
        row = row.push(act("Pause", TaskAction::Pause));
    }
    let repeats = !matches!(task.repeat, Repeat::Once { .. });
    if task.state == TaskState::Paused || (task.state == TaskState::Failed && repeats) {
        row = row.push(act("Resume", TaskAction::Resume));
    }
    if !running {
        row = row.push(action("Edit", M::Edit(task.id.clone())));
    }
    row = row.push(action("Delete", M::Delete(task.id.clone())));
    if let Some(conversation) = task.last_run.as_ref().and_then(|r| r.conversation_id.clone()) {
        row = row.push(button::text("Open chat").on_press(Message::SelectConversation(conversation)));
    }
    card(col.push(row))
}

fn editor_view<'a>(app: &'a LunaThinApp, list: &'a TaskList, e: &'a TaskEditor) -> Element<'a, Message> {
    let mut kinds = Row::new().spacing(8);
    for (kind, label) in [
        (RepeatKind::Once, "Once"),
        (RepeatKind::Hourly, "Hourly"),
        (RepeatKind::Daily, "Daily"),
        (RepeatKind::Weekly, "Weekly"),
        (RepeatKind::Monthly, "Monthly"),
        (RepeatKind::Cron, "Advanced"),
    ] {
        kinds = kinds.push(choice(label, e.kind == kind, M::Kind(kind)));
    }

    // Index 0 is the default, the rest follow `profiles`.
    let mut profile_labels = vec![format!("Default ({})", list.default_profile)];
    profile_labels.extend(list.profiles.iter().cloned());
    let profile_index = e.profile.as_ref().map_or(Some(0), |p| list.profiles.iter().position(|x| x == p).map(|i| i + 1));
    let profiles = list.profiles.clone();

    let mut targets: Vec<(String, String)> = e.own_conversation.clone().into_iter().collect();
    for c in app.conversations.iter().filter(|c| !c.internal).take(MAX_CONVERSATIONS) {
        if targets.iter().all(|(id, _)| *id != c.id) {
            targets.push((c.id.clone(), c.title.chars().take(60).collect()));
        }
    }
    let mut target_labels = vec!["A new conversation each time".to_string()];
    target_labels.extend(targets.iter().map(|(_, title)| title.clone()));
    let target_index = e
        .conversation_id
        .as_ref()
        .map_or(Some(0), |id| targets.iter().position(|(x, _)| x == id).map(|i| i + 1));

    let mut col = Column::new()
        .spacing(14)
        .push(text(if e.id.is_some() { "Edit task" } else { "New task" }).size(18))
        .push(labeled(
            "What should Luna do?",
            text_editor(&e.prompt)
                .placeholder("Tell me what's on my calendar today")
                .on_action(|a| msg(M::Prompt(a)))
                .height(Length::Fixed(110.0))
                .padding(8),
        ))
        .push(labeled(
            "Title (optional)",
            text_input("", &e.title).on_input(|v| msg(M::Title(v))),
        ))
        .push(labeled("When", kinds))
        .push(timing(e))
        .push(timezone_note(list))
        .push(labeled(
            "Where to answer",
            dropdown(target_labels, target_index, move |i| {
                msg(M::Conversation(i.checked_sub(1).and_then(|i| targets.get(i)).map(|(id, _)| id.clone())))
            }),
        ))
        .push(labeled(
            "Profile",
            dropdown(profile_labels, profile_index, move |i| {
                msg(M::Profile(i.checked_sub(1).and_then(|i| profiles.get(i)).cloned()))
            }),
        ));
    if let Some(error) = &e.error {
        col = col.push(text(error.as_str()).size(13).class(cosmic::style::Text::Color(ERROR_TEXT)));
    }
    card(
        col.push(
            Row::new()
                .spacing(8)
                .push(
                    button::suggested(if e.saving { "Saving…" } else { "Save" })
                        .on_press_maybe((!e.saving).then(|| msg(M::Save))),
                )
                .push(button::standard("Cancel").on_press(msg(M::CloseEditor))),
        ),
    )
}

fn choice(label: &'static str, selected: bool, m: M) -> Element<'static, Message> {
    if selected {
        button::suggested(label).on_press(msg(m)).into()
    } else {
        button::standard(label).on_press(msg(m)).into()
    }
}

fn short_input<'a>(
    label: &'static str,
    placeholder: &'static str,
    value: &'a str,
    on_input: fn(String) -> M,
) -> Element<'a, Message> {
    labeled(
        label,
        text_input(placeholder, value).on_input(move |v| msg(on_input(v))).width(Length::Fixed(140.0)),
    )
}

fn timing(e: &TaskEditor) -> Element<'_, Message> {
    let time = || short_input("Time (24 h)", "09:00", &e.time, M::Time);
    match e.kind {
        RepeatKind::Once => Row::new()
            .spacing(12)
            .push(short_input("Date", "2026-12-31", &e.date, M::Date))
            .push(time())
            .into(),
        RepeatKind::Hourly => short_input("Minutes past the hour", "0", &e.minute, M::Minute),
        RepeatKind::Daily => time(),
        RepeatKind::Weekly => {
            let mut days = Row::new().spacing(6);
            for (day, label) in WEEK_DAYS.into_iter().zip(["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]) {
                days = days.push(choice(label, e.days.contains(day), M::ToggleDay(day)));
            }
            Column::new().spacing(12).push(days).push(time()).into()
        }
        RepeatKind::Monthly => {
            let mut col = Column::new().spacing(6).push(
                Row::new().spacing(12).push(short_input("Day of the month", "1", &e.day, M::Day)).push(time()),
            );
            if e.day.trim().parse::<u32>().is_ok_and(|d| (29..=31).contains(&d)) {
                col = col.push(colored("Skipped in months without this day", GREY));
            }
            col.into()
        }
        RepeatKind::Cron => labeled(
            "Cron expression: minute, hour, day of month, month, day of week",
            text_input("*/15 8-16 * * mon-fri", &e.expr).on_input(|v| msg(M::Expr(v))),
        ),
    }
}
