//! History page - conversation list with search and rename

use std::collections::HashMap;

use chrono::{DateTime, Local};
use cosmic::{
    iced::{
        advanced::text::{Ellipsize, EllipsizeHeightLimit},
        Alignment, Background, Border, Length,
    },
    widget::{
        self, button, container, divider, icon, popover, scrollable, text, text_input, toggler,
        Column, Row, Space,
    },
    Element,
};

use crate::server::dto::SearchResult;
use crate::ui::app::{LunaThinApp, Message};
use crate::ui::icons;
use crate::ui::widgets::{page_header, secondary_text};
use crate::utils::markdown_strip::strip_markdown;

const ONE_LINE: Ellipsize = Ellipsize::End(EllipsizeHeightLimit::Lines(1));
/// Longest preview handed to text layout; the row cuts it to one line.
const PREVIEW_MAX_CHARS: usize = 300;

/// Group search hits by conversation, keeping the best-ranked snippet per conversation.
fn grouped_search_results(results: &[SearchResult]) -> Vec<SearchResult> {
    let mut best: HashMap<String, SearchResult> = HashMap::new();
    for r in results {
        best.entry(r.conversation_id.clone())
            .and_modify(|existing| {
                if r.rank > existing.rank {
                    *existing = r.clone();
                }
            })
            .or_insert_with(|| r.clone());
    }
    let mut grouped: Vec<SearchResult> = best.into_values().collect();
    grouped.sort_by(|a, b| {
        b.rank
            .partial_cmp(&a.rank)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    grouped
}

/// Message text as a single line without markdown symbols.
fn preview_line(raw: &str) -> String {
    // The server cuts previews mid-sentence, which can leave an unclosed "**".
    strip_markdown(raw)
        .replace("**", "")
        .chars()
        .take(PREVIEW_MAX_CHARS)
        .collect()
}

/// Short date in the zone of `now`: "Today 22:42", "Yesterday 19:47", "25 Dec 16:02", "3 Nov 2025".
fn format_when<Tz: chrono::TimeZone>(timestamp: i64, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    use chrono::Datelike;
    let Some(then) = DateTime::from_timestamp(timestamp, 0) else {
        return String::new();
    };
    let then = then.with_timezone(&now.timezone());
    match (now.date_naive() - then.date_naive()).num_days() {
        0 => then.format("Today %H:%M").to_string(),
        1 => then.format("Yesterday %H:%M").to_string(),
        _ if then.year() == now.year() => then.format("%-d %b %H:%M").to_string(),
        _ => then.format("%-d %b %Y").to_string(),
    }
}

/// One line of the list, built from a conversation or a search hit.
struct Entry {
    id: String,
    title: String,
    preview: String,
    timestamp: i64,
    /// `None` when unknown (search hit for a conversation that is not loaded).
    internal: Option<bool>,
}

pub fn history_page(app: &LunaThinApp) -> Element<'_, Message> {
    let searching = !app.history_search.trim().is_empty();

    let entries: Vec<Entry> = if searching {
        grouped_search_results(&app.history_search_results)
            .into_iter()
            .map(|r| Entry {
                internal: app
                    .conversations
                    .iter()
                    .find(|c| c.id == r.conversation_id)
                    .map(|c| c.internal),
                id: r.conversation_id,
                title: r.conversation_title,
                preview: preview_line(&r.snippet),
                timestamp: r.timestamp,
            })
            .collect()
    } else {
        app.conversations
            .iter()
            .map(|c| Entry {
                id: c.id.clone(),
                title: c.title.clone(),
                preview: preview_line(c.last_message_preview.as_deref().unwrap_or("No messages")),
                timestamp: c.updated_at,
                internal: Some(c.internal),
            })
            .collect()
    };

    let summary = match (entries.len(), searching) {
        (1, true) => "1 result".to_string(),
        (n, true) => format!("{n} results"),
        (n, false) if app.conversations_has_more => format!("{n}+ conversations"),
        (1, false) => "1 conversation".to_string(),
        (n, false) => format!("{n} conversations"),
    };

    let toolbar = Row::new()
        .push(
            text_input("Search conversations...", &app.history_search)
                .leading_icon(
                    container(icons::get_icon("loupe-large-symbolic", 16))
                        .padding(8)
                        .into(),
                )
                .on_input(Message::HistorySearchChanged)
                .width(Length::Fill),
        )
        .push(
            toggler(app.show_internal)
                .label("Show transient".to_string())
                .spacing(8)
                .width(Length::Shrink)
                .on_toggle(|_| Message::ToggleShowInternal),
        )
        .spacing(16)
        .align_y(Alignment::Center);

    let body: Element<'_, Message> = if entries.is_empty() {
        if searching {
            empty_state(
                "loupe-large-symbolic",
                "No matching conversations",
                "Try a different search term",
            )
        } else {
            empty_state(
                "chat-bubble-empty-symbolic",
                "No conversations yet",
                "Start a new chat to create your first conversation!",
            )
        }
    } else {
        let now = Local::now();
        let mut list = Column::new().spacing(6);
        for entry in entries {
            let when = format_when(entry.timestamp, &now);
            list = list.push(conversation_row(app, entry, when));
        }
        if !searching && app.conversations_has_more {
            list = list.push(
                container(
                    button::standard("Load more").on_press(Message::LoadMoreConversations),
                )
                .padding([8, 0])
                .center_x(Length::Fill),
            );
        }
        // Right padding keeps the row menus clear of the scrollbar.
        scrollable(container(list).padding([0, 14, 0, 0]))
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    };

    container(
        Column::new()
            .push(page_header::subpage_header(
                "Conversation History",
                "list-large-symbolic",
                Some(summary),
            ))
            .push(toolbar)
            .push(body)
            .spacing(16),
    )
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn empty_state<'a>(icon_name: &str, title: &'a str, subtitle: &'a str) -> Element<'a, Message> {
    container(
        Column::new()
            .push(icons::get_icon(icon_name, 48))
            .push(text(title).size(16))
            .push(secondary_text(subtitle))
            .spacing(8)
            .align_x(Alignment::Center),
    )
    .padding(32)
    .center_x(Length::Fill)
    .class(cosmic::style::Container::Card)
    .into()
}

/// A conversation: click anywhere to open it, everything else is in the "⋮" menu.
fn conversation_row<'a>(app: &'a LunaThinApp, entry: Entry, when: String) -> Element<'a, Message> {
    let selected = app.current_conversation_id.as_deref() == Some(entry.id.as_str());
    let title = if entry.title.is_empty() {
        "Untitled".to_string()
    } else {
        entry.title.clone()
    };

    if let Some((_, draft)) = app
        .renaming_conversation
        .as_ref()
        .filter(|(id, _)| *id == entry.id)
    {
        return row_card(rename_form(draft), selected);
    }
    if app.history_confirm_delete.as_deref() == Some(entry.id.as_str()) {
        return row_card(delete_confirmation(entry.id, title), selected);
    }

    let mut heading = Row::new()
        .push(text(title).size(15).ellipsize(ONE_LINE).width(Length::Fill))
        .spacing(12)
        .align_y(Alignment::Center);
    if entry.internal == Some(true) {
        heading = heading.push(secondary_text("Transient"));
    }
    heading = heading.push(secondary_text(when));

    let open = button::custom(
        Column::new()
            .push(heading)
            .push(
                secondary_text(entry.preview.clone())
                    .ellipsize(ONE_LINE)
                    .width(Length::Fill),
            )
            .spacing(4),
    )
    .on_press(Message::SelectConversation(entry.id.clone()))
    .class(widget::button::ButtonClass::MenuItem)
    .padding([8, 12])
    .width(Length::Fill);

    let menu_open = app.history_menu.as_deref() == Some(entry.id.as_str());
    let mut menu = popover::popover(
        button::icon(icons::get_handle("view-more-symbolic", 16))
            .on_press(Message::ToggleHistoryMenu(entry.id.clone())),
    )
    .position(popover::Position::Bottom)
    .on_close(Message::CloseHistoryMenu);
    if menu_open {
        menu = menu.popup(row_menu(entry.id, entry.internal));
    }

    row_card(
        Row::new()
            .push(open)
            .push(menu)
            .spacing(8)
            .align_y(Alignment::Center),
        selected,
    )
}

fn row_card<'a>(content: impl Into<Element<'a, Message>>, selected: bool) -> Element<'a, Message> {
    container(content)
        .padding(6)
        .width(Length::Fill)
        .style(move |theme| {
            let cosmic = theme.cosmic();
            container::Style {
                background: Some(Background::Color(
                    cosmic.background(theme.transparent).component.base.into(),
                )),
                border: Border {
                    color: if selected {
                        cosmic.accent.base.into()
                    } else {
                        cosmic::iced::Color::TRANSPARENT
                    },
                    width: if selected { 1.0 } else { 0.0 },
                    radius: cosmic.corner_radii.radius_s.into(),
                },
                ..Default::default()
            }
        })
        .into()
}

fn row_menu(id: String, internal: Option<bool>) -> Element<'static, Message> {
    let mut items = Column::new().spacing(2).push(menu_item(
        "pencil-symbolic",
        "Rename",
        Message::BeginRenameConversation(id.clone()),
    ));
    if let Some(internal) = internal {
        let (icon_name, label) = if internal {
            ("eye-open-symbolic", "Mark as regular")
        } else {
            ("eye-closed-symbolic", "Mark as transient")
        };
        items = items.push(menu_item(
            icon_name,
            label,
            Message::SetConversationInternal {
                conversation_id: id.clone(),
                internal: !internal,
            },
        ));
    }
    items = items
        .push(container(divider::horizontal::default()).padding([4, 0]))
        .push(menu_item(
            "user-trash-symbolic",
            "Delete...",
            Message::AskDeleteConversation(id),
        ));

    container(items)
        .padding(6)
        .width(Length::Fixed(210.0))
        .style(|theme| {
            // Opaque even in a frosted window: the menu floats over other rows.
            let cosmic = theme.cosmic();
            let component = &cosmic.background(false).component;
            container::Style {
                text_color: Some(component.on.into()),
                icon_color: Some(component.on.into()),
                background: Some(Background::Color(component.base.into())),
                border: Border {
                    color: component.divider.into(),
                    width: 1.0,
                    radius: cosmic.corner_radii.radius_s.into(),
                },
                ..Default::default()
            }
        })
        .into()
}

fn menu_item(
    icon_name: &str,
    label: &'static str,
    message: Message,
) -> Element<'static, Message> {
    button::custom(
        Row::new()
            .push(icon::icon(icons::get_handle(icon_name, 16)).size(16))
            .push(text(label).size(14))
            .spacing(12)
            .align_y(Alignment::Center),
    )
    .on_press(message)
    .padding([8, 12])
    .width(Length::Fill)
    .class(widget::button::ButtonClass::MenuItem)
    .into()
}

fn rename_form(draft: &str) -> Element<'_, Message> {
    Row::new()
        .push(
            text_input("Title", draft)
                .on_input(Message::RenameDraftChanged)
                .on_submit(|_| Message::ConfirmRenameConversation)
                .width(Length::Fill),
        )
        .push(button::standard("Cancel").on_press(Message::CancelRenameConversation))
        .push(
            button::suggested("Save").on_press_maybe(
                (!draft.trim().is_empty()).then_some(Message::ConfirmRenameConversation),
            ),
        )
        .spacing(8)
        .padding(6)
        .align_y(Alignment::Center)
        .into()
}

fn delete_confirmation(id: String, title: String) -> Element<'static, Message> {
    Row::new()
        .push(
            Column::new()
                .push(
                    text(format!("Delete \"{title}\"?"))
                        .size(15)
                        .ellipsize(ONE_LINE),
                )
                .push(secondary_text("This can't be undone."))
                .spacing(4)
                .width(Length::Fill),
        )
        .push(Space::new().width(8))
        .push(button::standard("Keep").on_press(Message::DismissDeleteConversation))
        .push(button::destructive("Delete").on_press(Message::DeleteConversation(id)))
        .spacing(8)
        .padding([8, 12])
        .align_y(Alignment::Center)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone};

    #[test]
    fn dates_are_relative_and_in_the_local_zone() {
        let zone = FixedOffset::east_opt(3600).unwrap();
        let now = zone.with_ymd_and_hms(2026, 12, 27, 9, 39, 0).unwrap();
        let at = |y, m, d, h, min| {
            format_when(
                zone.with_ymd_and_hms(y, m, d, h, min, 0).unwrap().timestamp(),
                &now,
            )
        };
        // 23:30 UTC the day before is already today at UTC+1.
        assert_eq!(at(2026, 12, 27, 0, 30), "Today 00:30");
        assert_eq!(at(2026, 12, 26, 22, 42), "Yesterday 22:42");
        assert_eq!(at(2026, 12, 25, 16, 2), "25 Dec 16:02");
        assert_eq!(at(2025, 11, 3, 8, 0), "3 Nov 2025");
    }

    #[test]
    fn preview_is_one_line_without_markdown() {
        assert_eq!(
            preview_line("**Klasyczny**\n> Ś.P.\n> Zaczął na spokojnie.\n\n**Kor..."),
            "Klasyczny Ś.P. Zaczął na spokojnie. Kor..."
        );
    }
}
