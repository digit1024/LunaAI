//! Inline "<server> needs your permission" card shown in a conversation when
//! a tool call needs an MCP sign-in (`mcp_auth_required`).

use cosmic::{
    iced::{Alignment, Color, Length},
    widget::{button, container, icon, text, Column, Row, Space},
    Element,
};

use crate::ui::app::Message;
use crate::ui::handlers::mcp::{AuthCard, AuthCardPhase};

const GREY: Color = Color::from_rgb(0.6, 0.6, 0.6);
const GREEN: Color = Color::from_rgb(0.0, 0.8, 0.0);
const ERROR_TEXT: Color = Color::from_rgb(0.9, 0.35, 0.3);

pub fn mcp_auth_card<'a>(
    card: &'a AuthCard,
    phase: AuthCardPhase,
    error: Option<&'a str>,
) -> Element<'a, Message> {
    let name = card.display_name.as_str();
    let (title, subtitle): (String, Option<String>) = match phase {
        AuthCardPhase::Connected => (format!("{name} connected"), Some("Continue where Luna left off.".into())),
        AuthCardPhase::Waiting => (
            "Waiting for browser…".into(),
            Some("Finish signing in, then come back".into()),
        ),
        AuthCardPhase::NeedsAction if card.expired => (format!("Your {name} session expired"), None),
        AuthCardPhase::NeedsAction => (format!("{name} needs your permission to continue"), None),
    };
    let subtitle = subtitle.or_else(|| {
        card.tool
            .as_deref()
            .map(|t| format!("Luna wanted to use {t}."))
    });

    let dismiss = Message::McpAuthCardDismiss {
        conversation_id: card.conversation_id.clone(),
        server: card.server.clone(),
    };
    let mut actions = Row::new().spacing(8).align_y(Alignment::Center);
    actions = match phase {
        AuthCardPhase::Connected => actions.push(button::suggested("Continue").on_press(
            Message::McpAuthCardContinue {
                conversation_id: card.conversation_id.clone(),
                server: card.server.clone(),
            },
        )),
        AuthCardPhase::Waiting => actions
            .push(button::standard("Cancel").on_press(Message::McpOAuthCancel(card.server.clone()))),
        AuthCardPhase::NeedsAction => {
            let label = if card.expired { "Reconnect" } else { "Authorize" };
            actions.push(button::suggested(label).on_press(Message::McpAuthorize(card.server.clone())))
        }
    };
    actions = actions
        .push(Space::new().width(Length::Fill))
        .push(button::text("Dismiss").on_press(dismiss));

    let mut title = text(title).size(15);
    if phase == AuthCardPhase::Connected {
        title = title.class(cosmic::style::Text::Color(GREEN));
    }
    let mut body = Column::new().spacing(4).push(
        Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(icon::from_name("network-server-symbolic").size(20))
            .push(title),
    );
    if let Some(sub) = subtitle {
        body = body.push(text(sub).size(12).class(cosmic::style::Text::Color(GREY)));
    }
    if let Some(err) = error {
        body = body.push(text(err).size(12).class(cosmic::style::Text::Color(ERROR_TEXT)));
    }
    body = body.push(actions);

    // Same 70/30 split as assistant bubbles.
    Row::new()
        .push(
            container(body)
                .padding(12)
                .width(Length::FillPortion(7))
                .class(cosmic::style::Container::Card),
        )
        .push(Space::new().width(Length::FillPortion(3)))
        .padding([6, 0])
        .into()
}
