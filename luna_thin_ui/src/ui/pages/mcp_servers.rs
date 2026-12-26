//! MCP Servers page - displays all available MCP servers, their status and
//! the OAuth sign-in actions (plan §2 status table).

use cosmic::{
    iced::{Color, Length},
    widget::{self, button, container, text, Column, Row},
    Element,
};

use crate::server::dto::{MCPServerInfo, MCPServerStatus};
use crate::ui::app::{ConnectionStatus, LunaThinApp, Message};
use crate::ui::handlers::mcp::{FlowPhase, McpFlow};
use crate::ui::pages::mcp_paste_dialog::paste_dialog;
use crate::ui::widgets::page_header;

const GREEN: Color = Color::from_rgb(0.0, 0.8, 0.0);
const RED: Color = Color::from_rgb(0.8, 0.0, 0.0);
const GREY: Color = Color::from_rgb(0.6, 0.6, 0.6);
const AMBER: Color = Color::from_rgb(0.85, 0.6, 0.0);
const BLUE: Color = Color::from_rgb(0.35, 0.6, 0.95);
const ERROR_TEXT: Color = Color::from_rgb(0.9, 0.35, 0.3);

pub fn mcp_servers_page(app: &LunaThinApp) -> Element<'_, Message> {
    let mut content = Column::new().spacing(16).padding(16);

    let trailing = if app.connection_status == ConnectionStatus::Connected {
        format!("{} servers", app.mcp_servers.len())
    } else {
        "Connect to view servers".to_string()
    };

    content = content.push(page_header::subpage_header(
        "MCP Servers",
        "network-server-symbolic",
        Some(trailing),
    ));

    if let Some(error) = &app.inline_error {
        content = content.push(crate::ui::widgets::error_banner(error, Message::DismissError));
    }
    if let Some(info) = &app.inline_info {
        content = content.push(crate::ui::widgets::info_banner(info, Message::DismissInfo));
    }

    if app.connection_status != ConnectionStatus::Connected {
        content = content.push(empty_card("Connect to a server to view MCP servers", 12));
    } else if app.mcp_servers.is_empty() {
        content = content.push(empty_card("No MCP servers found", 16));
    } else {
        for server in &app.mcp_servers {
            content = content.push(server_card(app, server));
        }
    }

    widget::scrollable(content).into()
}

fn empty_card(msg: &'static str, padding: u16) -> Element<'static, Message> {
    container(
        text(msg)
            .size(14)
            .class(cosmic::style::Text::Color(Color::from_rgb(0.7, 0.7, 0.7))),
    )
    .padding(padding)
    .width(Length::Fill)
    .class(cosmic::style::Container::Card)
    .into()
}

/// Badge, subtitle and badge colour for a server (a local flow overrides the
/// server status so the card reacts before the WebSocket event arrives).
fn status_view(server: &MCPServerInfo, flow: Option<&McpFlow>) -> (&'static str, String, Color) {
    if let Some(flow) = flow {
        let subtitle = match flow.phase {
            FlowPhase::Starting => "Opening your browser…",
            FlowPhase::WaitingBrowser => "Finish signing in, then come back",
            FlowPhase::Completing => "Finishing sign-in…",
        };
        return ("Waiting for browser…", subtitle.to_string(), BLUE);
    }
    let label = server.label();
    match &server.status {
        MCPServerStatus::Connected => {
            let mut sub = format!("{} tools", server.tool_count);
            if let Some(account) = server.account_label.as_deref() {
                sub.push_str(&format!(" · signed in as {account}"));
            }
            ("Connected", sub, GREEN)
        }
        MCPServerStatus::Failed { error } => ("Failed", error.clone(), RED),
        MCPServerStatus::Disabled => ("Off", "Not used by Luna".to_string(), GREY),
        MCPServerStatus::NeedsAuth => (
            "Sign-in required",
            format!("{label} needs your permission"),
            AMBER,
        ),
        MCPServerStatus::Authorizing => (
            "Waiting for browser…",
            "Finish signing in, then come back".to_string(),
            BLUE,
        ),
        MCPServerStatus::AuthExpired => ("Reconnect", "Your session expired".to_string(), AMBER),
        MCPServerStatus::Unknown => (
            "Unavailable",
            "Status not supported by this app version".to_string(),
            AMBER,
        ),
    }
}

/// Primary actions for the card.
fn actions<'a>(app: &'a LunaThinApp, server: &'a MCPServerInfo, flow: Option<&McpFlow>) -> Option<Element<'a, Message>> {
    let name = server.name.clone();
    let error_code = app.mcp.errors.get(&server.name).map(|e| e.code.as_str());
    let mut row = Row::new().spacing(8).align_y(cosmic::iced::Alignment::Center);

    let authorizing = flow.is_some() || matches!(server.status, MCPServerStatus::Authorizing);
    if authorizing {
        row = row.push(button::standard("Cancel").on_press(Message::McpOAuthCancel(name.clone())));
        let paste_open = flow.is_some_and(|f| f.paste_open);
        if !paste_open {
            row = row.push(button::text("Paste URL").on_press(Message::McpPasteOpen(name.clone())));
        }
        if flow.is_some_and(|f| f.authorization_url.is_some() && f.phase == FlowPhase::WaitingBrowser) {
            row = row.push(
                button::text("Open sign-in page").on_press(Message::McpOpenSignInPage(name)),
            );
        }
        return Some(row.into());
    }

    match &server.status {
        MCPServerStatus::NeedsAuth => {
            let label = if error_code == Some("denied") { "Try again" } else { "Authorize" };
            row = row.push(button::suggested(label).on_press(Message::McpAuthorize(name)));
        }
        MCPServerStatus::AuthExpired => {
            row = row.push(button::suggested("Reconnect").on_press(Message::McpAuthorize(name)));
        }
        MCPServerStatus::Failed { .. } => {
            row = row.push(button::standard("Retry").on_press(Message::McpRestart(name)));
        }
        MCPServerStatus::Connected if server.auth.as_deref() == Some("oauth") => {
            if app.mcp.confirm_disconnect.as_deref() == Some(server.name.as_str()) {
                return None; // the confirmation row replaces the actions
            }
            row = row.push(button::text("Disconnect").on_press(Message::McpDisconnect(name)));
        }
        _ => return None,
    }
    Some(row.into())
}

fn server_card<'a>(app: &'a LunaThinApp, server: &'a MCPServerInfo) -> Element<'a, Message> {
    let flow = app.mcp.flows.get(&server.name);
    let (status_text, status_desc, status_color) = status_view(server, flow);

    let transport_chip = match server.transport.as_deref() {
        Some("http") => Some("HTTP"),
        Some("stdio") => Some("stdio"),
        _ => None,
    };

    let mut title_row = Row::new().push(text(server.label()).size(16));
    if let Some(chip) = transport_chip {
        title_row = title_row.push(
            container(text(chip).size(11))
                .padding([1, 6])
                .class(cosmic::style::Container::Secondary),
        );
    }
    title_row = title_row
        .spacing(8)
        .align_y(cosmic::iced::Alignment::Center)
        .width(Length::Fill);

    let mut column = Column::new()
        .push(
            Row::new()
                .push(title_row)
                .push(
                    text(status_text)
                        .size(14)
                        .class(cosmic::style::Text::Color(status_color)),
                )
                .spacing(8)
                .align_y(cosmic::iced::Alignment::Center)
                .width(Length::Fill),
        )
        .push(
            text(status_desc)
                .size(12)
                .class(cosmic::style::Text::Color(GREY)),
        )
        .spacing(4)
        .width(Length::Fill);

    if let Some(url) = server.url.as_deref() {
        column = column.push(
            text(url)
                .size(11)
                .class(cosmic::style::Text::Color(Color::from_rgb(0.55, 0.55, 0.55))),
        );
    }

    if let Some(notice) = flow.and_then(|f| f.notice.as_deref()) {
        column = column.push(
            text(notice)
                .size(12)
                .class(cosmic::style::Text::Color(AMBER)),
        );
    }

    if let Some(err) = app.mcp.errors.get(&server.name) {
        column = column.push(
            Row::new()
                .spacing(8)
                .align_y(cosmic::iced::Alignment::Center)
                .push(
                    text(err.message.as_str())
                        .size(12)
                        .width(Length::Fill)
                        .class(cosmic::style::Text::Color(ERROR_TEXT)),
                )
                .push(
                    button::text("Dismiss")
                        .on_press(Message::McpDismissError(server.name.clone())),
                ),
        );
    }

    if app.mcp.confirm_disconnect.as_deref() == Some(server.name.as_str()) {
        column = column.push(
            container(
                Column::new()
                    .spacing(8)
                    .push(
                        text(format!(
                            "Disconnect {}? Luna will forget this sign-in and stop using its tools until you authorize again.",
                            server.label()
                        ))
                        .size(13),
                    )
                    .push(
                        Row::new()
                            .spacing(8)
                            .push(
                                button::destructive("Disconnect")
                                    .on_press(Message::McpDisconnectConfirm),
                            )
                            .push(
                                button::standard("Keep")
                                    .on_press(Message::McpDisconnectDismiss),
                            ),
                    ),
            )
            .padding(12)
            .width(Length::Fill)
            .class(cosmic::style::Container::Secondary),
        );
    }

    if let Some(row) = actions(app, server, flow) {
        column = column.push(row);
    }

    if let Some(flow) = flow.filter(|f| f.paste_open) {
        column = column.push(paste_dialog(&server.name, flow));
    }

    if server.tool_count > 0 {
        let is_expanded = app.mcp_expanded_servers.contains(&server.name);
        let toggle_label = if is_expanded {
            format!("▼ {} tools", server.tool_count)
        } else {
            format!("▶ {} tools", server.tool_count)
        };
        column = column.push(
            button::text(toggle_label)
                .on_press(Message::ToggleMCPServerExpand(server.name.clone())),
        );

        if is_expanded && !server.tools.is_empty() {
            // Cached tools of an expired session are listed but greyed out.
            let tool_color = if matches!(server.status, MCPServerStatus::AuthExpired) {
                Color::from_rgb(0.45, 0.45, 0.45)
            } else {
                Color::from_rgb(0.75, 0.75, 0.75)
            };
            let mut tools_column = Column::new().spacing(2).padding([4, 0, 0, 12]);
            for tool_name in &server.tools {
                tools_column = tools_column.push(
                    text(format!("• {tool_name}"))
                        .size(12)
                        .class(cosmic::style::Text::Color(tool_color)),
                );
            }
            column = column.push(tools_column);
        }
    }

    container(column)
        .padding(16)
        .width(Length::Fill)
        .class(cosmic::style::Container::Card)
        .into()
}
