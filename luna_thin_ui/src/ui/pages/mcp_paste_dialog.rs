//! Paste fallback for the OAuth sign-in: "Paste the URL you were sent to".

use cosmic::{
    iced::Length,
    widget::{button, container, text, text_input, Column, Row},
    Element,
};

use crate::ui::app::Message;
use crate::ui::handlers::mcp::{FlowPhase, McpFlow};

/// Inline paste panel shown inside a server card while a flow is pending.
pub fn paste_dialog<'a>(name: &str, flow: &'a McpFlow) -> Element<'a, Message> {
    let busy = flow.phase == FlowPhase::Completing;
    let input_name = name.to_string();
    let submit_name = name.to_string();

    let mut input = text_input("http://127.0.0.1:…/callback?code=…", &flow.paste_text)
        .width(Length::Fill);
    if !busy {
        input = input
            .on_input(move |t| Message::McpPasteChanged(input_name.clone(), t))
            .on_submit(move |_| Message::McpPasteSubmit(submit_name.clone()));
    }

    let mut submit = button::suggested(if busy { "Connecting…" } else { "Connect" });
    if !busy {
        submit = submit.on_press(Message::McpPasteSubmit(name.to_string()));
    }

    let mut column = Column::new()
        .spacing(6)
        .push(text("Paste the URL you were sent to").size(13))
        .push(
            text("After you sign in, copy the full address from your browser's address bar.")
                .size(11)
                .class(cosmic::style::Text::Color(cosmic::iced::Color::from_rgb(
                    0.6, 0.6, 0.6,
                ))),
        )
        .push(
            Row::new()
                .spacing(8)
                .align_y(cosmic::iced::Alignment::Center)
                .push(input)
                .push(submit),
        );

    if let Some(err) = flow.paste_error.as_deref() {
        column = column.push(
            text(err)
                .size(12)
                .class(cosmic::style::Text::Color(cosmic::iced::Color::from_rgb(
                    0.9, 0.35, 0.3,
                ))),
        );
    }

    container(column)
        .padding(12)
        .width(Length::Fill)
        .class(cosmic::style::Container::Secondary)
        .into()
}
