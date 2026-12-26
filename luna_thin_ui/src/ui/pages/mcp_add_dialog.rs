//! "Add connector" view: Gallery and Custom URL tabs.

use cosmic::{
    iced::{Alignment, Color, Length},
    widget::{self, button, checkbox, container, text, text_input, Column, Row, Space},
    Element,
};

use crate::server::dto::{GalleryEntry, ProbeOutcome, ProbeResult};
use crate::ui::app::{LunaThinApp, Message};
use crate::ui::handlers::mcp_manage::{
    AddConnectorState, AddTab, GalleryState, McpManageMsg as M, ProbeState,
};

const GREY: Color = Color::from_rgb(0.6, 0.6, 0.6);
const ERROR_TEXT: Color = Color::from_rgb(0.9, 0.35, 0.3);
const AMBER: Color = Color::from_rgb(0.85, 0.6, 0.0);

fn msg(m: M) -> Message {
    Message::McpManage(m)
}

fn muted(s: impl Into<String>) -> Element<'static, Message> {
    text(s.into())
        .size(12)
        .class(cosmic::style::Text::Color(GREY))
        .into()
}

fn card<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(16)
        .width(Length::Fill)
        .class(cosmic::style::Container::Card)
        .into()
}

fn auth_chip(auth: &str) -> &'static str {
    match auth {
        "oauth" => "Sign-in",
        "headers" => "API key",
        "none" => "No sign-in",
        _ => "Remote",
    }
}

pub fn add_connector_view<'a>(app: &'a LunaThinApp, state: &'a AddConnectorState) -> Element<'a, Message> {
    let tab_button = |label: &'static str, tab: AddTab| -> Element<'a, Message> {
        if state.tab == tab {
            button::suggested(label).into()
        } else {
            button::standard(label).on_press(msg(M::SelectTab(tab))).into()
        }
    };
    let mut col = Column::new().spacing(12).push(
        Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(text("Add connector").size(18))
            .push(Space::new().width(Length::Fill))
            .push(tab_button("Gallery", AddTab::Gallery))
            .push(tab_button("Custom URL", AddTab::Custom))
            .push(button::text("Close").on_press(msg(M::CloseAdd))),
    );

    col = match (state.tab, &state.picked) {
        (AddTab::Gallery, Some(entry)) => col.push(gallery_form(app, state, entry)),
        (AddTab::Gallery, None) => col.push(gallery_list(state)),
        (AddTab::Custom, _) => col.push(custom_view(app, state)),
    };

    card(col)
}

fn gallery_list(state: &AddConnectorState) -> Element<'_, Message> {
    match &state.gallery {
        GalleryState::Loading => muted("Loading the gallery…"),
        GalleryState::Failed(e) => text(format!("Couldn't load the gallery: {e}"))
            .size(13)
            .class(cosmic::style::Text::Color(ERROR_TEXT))
            .into(),
        GalleryState::Loaded(entries) if entries.is_empty() => muted("The gallery is empty."),
        GalleryState::Loaded(entries) => {
            let mut col = Column::new().spacing(8);
            for e in entries {
                col = col.push(gallery_entry(e));
            }
            col.into()
        }
    }
}

fn gallery_entry(e: &GalleryEntry) -> Element<'_, Message> {
    let mut title = Row::new()
        .spacing(8)
        .align_y(Alignment::Center)
        .push(text(e.display_name.as_str()).size(15))
        .push(
            container(text(auth_chip(&e.auth)).size(11))
                .padding([1, 6])
                .class(cosmic::style::Container::Secondary),
        )
        .push(Space::new().width(Length::Fill));
    title = if e.installed {
        title.push(text("Installed").size(12).class(cosmic::style::Text::Color(GREY)))
            .push(button::standard("Add"))
    } else {
        title.push(button::suggested("Add").on_press(msg(M::GalleryPick(e.id.clone()))))
    };
    let mut col = Column::new().spacing(4).push(title);
    if !e.description.is_empty() {
        col = col.push(muted(e.description.clone()));
    }
    if !e.docs_url.is_empty() {
        col = col.push(button::link(e.docs_url.clone()).on_press(Message::OpenUrl(e.docs_url.clone())));
    }
    container(col)
        .padding(12)
        .width(Length::Fill)
        .class(cosmic::style::Container::Secondary)
        .into()
}

fn gallery_form<'a>(
    app: &'a LunaThinApp,
    state: &'a AddConnectorState,
    entry: &'a GalleryEntry,
) -> Element<'a, Message> {
    let mut col = Column::new()
        .spacing(10)
        .push(
            Row::new()
                .spacing(8)
                .align_y(Alignment::Center)
                .push(button::text("◀ Back").on_press(msg(M::GalleryBack)))
                .push(text(entry.display_name.as_str()).size(16)),
        )
        .push(muted(entry.url.clone()));
    if let Some(hint) = entry.client_id_hint.as_deref() {
        col = col.push(text(hint).size(12).class(cosmic::style::Text::Color(AMBER)));
    }
    if let Some(hint) = entry.header_hint.as_deref() {
        col = col.push(text(hint).size(12).class(cosmic::style::Text::Color(AMBER)));
    }
    col = col.push(name_fields(state));
    if entry.auth == "headers" || !state.headers.is_empty() {
        col = col.push(header_rows(state));
    }
    if entry.needs_client_id() {
        col = col.push(client_fields(state));
    }
    col = col.push(profile_checkboxes(app, state));
    let label = if entry.auth == "oauth" { "Add & sign in" } else { "Add" };
    col = col.push(submit_row(state, label));
    col.into()
}

fn custom_view<'a>(app: &'a LunaThinApp, state: &'a AddConnectorState) -> Element<'a, Message> {
    let probing = matches!(state.probe, ProbeState::Running);
    let mut url_input = text_input("https://mcp.example.com/mcp", &state.url).width(Length::Fill);
    if !probing {
        url_input = url_input
            .on_input(|v| msg(M::UrlChanged(v)))
            .on_submit(|_| msg(M::Probe));
    }
    let check: Element<'a, Message> = if probing {
        button::standard("Cancel").on_press(msg(M::ProbeCancel)).into()
    } else {
        button::suggested("Check").on_press(msg(M::Probe)).into()
    };
    let mut col = Column::new()
        .spacing(10)
        .push(text("Server URL").size(13))
        .push(Row::new().spacing(8).align_y(Alignment::Center).push(url_input).push(check));

    match &state.probe {
        ProbeState::Idle => {
            if let Some(err) = state.error.as_deref() {
                col = col.push(error_text(err));
            }
            col = col.push(muted("Luna checks what's at the URL before adding it."));
        }
        ProbeState::Running => {
            col = col.push(muted("Checking the server… this can take up to 25 seconds."));
        }
        ProbeState::Done(r) => col = col.push(probe_result(app, state, r)),
    }
    col.into()
}

fn probe_result<'a>(
    app: &'a LunaThinApp,
    state: &'a AddConnectorState,
    r: &'a ProbeResult,
) -> Element<'a, Message> {
    let host = url::Url::parse(state.url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| state.url.trim().to_string());
    let mut col = Column::new().spacing(10);
    let addable = match r.result {
        ProbeOutcome::NoAuth => {
            col = col.push(
                text(format!("No sign-in needed · {} tools", r.tool_count.unwrap_or(0))).size(14),
            );
            Some("Add")
        }
        ProbeOutcome::Oauth => {
            let who = r.issuer_host().unwrap_or_else(|| host.clone());
            col = col.push(text(format!("Sign in with {who}")).size(14));
            if let Some(scopes) = r.scopes.as_ref().filter(|s| !s.is_empty()) {
                col = col.push(muted(format!("Scopes: {}", scopes.join(", "))));
            }
            if r.needs_client_id == Some(true) {
                col = col.push(
                    text("This server doesn't allow automatic sign-up. Enter a client ID (and secret) from an OAuth app you created with the provider.")
                        .size(12)
                        .class(cosmic::style::Text::Color(AMBER)),
                );
            }
            Some("Add & sign in")
        }
        ProbeOutcome::NeedsHeaders => {
            col = col
                .push(text("This server needs an API key").size(14))
                .push(muted("Add the header the provider documents, then check again."))
                .push(header_rows(state))
                .push(button::suggested("Check again").on_press(msg(M::Probe)));
            None
        }
        ProbeOutcome::NotMcp => {
            col = col.push(error_text("This URL doesn't look like an MCP server."));
            None
        }
        ProbeOutcome::Unreachable => {
            col = col.push(error_text(&format!("Can't reach {host} — check the URL or your network.")));
            None
        }
        ProbeOutcome::Unknown => {
            col = col.push(error_text("The server answered in a way this app doesn't understand."));
            None
        }
    };
    if addable.is_none()
        && let Some(detail) = r.error.as_deref()
    {
        col = col.push(muted(detail.to_string()));
    }
    if let Some(label) = addable {
        col = col.push(name_fields(state));
        if !state.headers.is_empty() {
            col = col.push(header_rows(state));
        }
        let needs_client = r.result == ProbeOutcome::Oauth && r.needs_client_id == Some(true);
        col = col.push(
            button::text(if state.show_advanced { "▼ Advanced" } else { "▶ Advanced" })
                .on_press(msg(M::ToggleAdvanced)),
        );
        if state.show_advanced || needs_client {
            col = col.push(client_fields(state));
        }
        col = col.push(profile_checkboxes(app, state));
        col = col.push(submit_row(state, label));
    }
    container(col)
        .padding(12)
        .width(Length::Fill)
        .class(cosmic::style::Container::Secondary)
        .into()
}

fn error_text(s: &str) -> Element<'static, Message> {
    text(s.to_string())
        .size(13)
        .class(cosmic::style::Text::Color(ERROR_TEXT))
        .into()
}

fn labeled<'a>(label: &'static str, input: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Column::new()
        .spacing(4)
        .push(text(label).size(12))
        .push(input)
        .into()
}

fn name_fields(state: &AddConnectorState) -> Element<'_, Message> {
    Row::new()
        .spacing(12)
        .push(
            container(labeled(
                "Name (a-z, 0-9, _ or -)",
                text_input("notion", &state.name).on_input(|v| msg(M::NameChanged(v))),
            ))
            .width(Length::FillPortion(1)),
        )
        .push(
            container(labeled(
                "Display name",
                text_input("Notion", &state.display_name).on_input(|v| msg(M::DisplayNameChanged(v))),
            ))
            .width(Length::FillPortion(1)),
        )
        .into()
}

fn header_rows(state: &AddConnectorState) -> Element<'_, Message> {
    let mut col = Column::new().spacing(6).push(text("Headers").size(12));
    for (i, (k, v)) in state.headers.iter().enumerate() {
        col = col.push(
            Row::new()
                .spacing(8)
                .align_y(Alignment::Center)
                .push(
                    text_input("Header", k)
                        .on_input(move |t| msg(M::HeaderNameChanged(i, t)))
                        .width(Length::FillPortion(1)),
                )
                .push(
                    text_input("Value", v)
                        .password()
                        .on_input(move |t| msg(M::HeaderValueChanged(i, t)))
                        .width(Length::FillPortion(2)),
                )
                .push(button::text("Remove").on_press(msg(M::RemoveHeaderRow(i)))),
        );
    }
    col.push(button::text("+ Add header").on_press(msg(M::AddHeaderRow)))
        .into()
}

fn client_fields(state: &AddConnectorState) -> Element<'_, Message> {
    Column::new()
        .spacing(8)
        .push(labeled(
            "Client ID",
            text_input("", &state.client_id).on_input(|v| msg(M::ClientIdChanged(v))),
        ))
        .push(labeled(
            "Client secret (optional)",
            text_input("", &state.client_secret)
                .password()
                .on_input(|v| msg(M::ClientSecretChanged(v))),
        ))
        .push(labeled(
            "Scope (optional)",
            text_input("", &state.scope).on_input(|v| msg(M::ScopeChanged(v))),
        ))
        .into()
}

fn profile_checkboxes<'a>(app: &'a LunaThinApp, state: &'a AddConnectorState) -> Element<'a, Message> {
    if app.profiles.is_empty() {
        return Space::new().height(0).into();
    }
    let mut row = Row::new().spacing(16).align_y(Alignment::Center).push(text("Enable for:").size(12));
    for p in &app.profiles {
        let name = p.clone();
        row = row.push(
            checkbox(state.profiles.contains(p))
                .label(p.as_str())
                .on_toggle(move |_| msg(M::ToggleProfile(name.clone()))),
        );
    }
    widget::scrollable::horizontal(row).into()
}

fn submit_row<'a>(state: &'a AddConnectorState, label: &'static str) -> Element<'a, Message> {
    let mut col = Column::new().spacing(6);
    if let Some(err) = state.error.as_deref() {
        col = col.push(error_text(err));
    }
    let button: Element<'a, Message> = if state.submitting {
        button::suggested("Adding…").into()
    } else {
        button::suggested(label).on_press(msg(M::Submit)).into()
    };
    col.push(button).into()
}
