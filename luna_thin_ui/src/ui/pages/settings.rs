//! Settings page - server connection and voice

use cosmic::{
    iced::{Alignment, Color, Length},
    widget::{self, button, container, icon, settings, text, text_input, Column, Row},
    Element,
};

use crate::ui::app::{ConnectionStatus, LunaThinApp, Message};
use crate::ui::icons;
use crate::ui::widgets::{page_header, secondary_text};

/// Wide windows keep labels and their controls close together.
const MAX_WIDTH: f32 = 760.0;
const INPUT_WIDTH: f32 = 360.0;

pub fn settings_page(app: &LunaThinApp) -> Element<'_, Message> {
    let connection = settings::section()
        .title("Server")
        .add(connection_status(app))
        .add(settings::item(
            "Host",
            text_input("192.168.1.100 or localhost", &app.settings_host)
                .on_input(Message::HostChanged)
                .width(Length::Fixed(INPUT_WIDTH)),
        ))
        .add(settings::item(
            "Port",
            text_input("8080", &app.settings_port)
                .on_input(Message::PortChanged)
                .width(Length::Fixed(INPUT_WIDTH)),
        ))
        .add(settings::item(
            "API key",
            text_input("Your server API key", &app.settings_api_key)
                .on_input(Message::ApiKeyChanged)
                .password()
                .width(Length::Fixed(INPUT_WIDTH)),
        ));

    let voice = settings::section().title("Voice").add(
        settings::item::builder("Read replies aloud")
            .description("Speak each reply when it is finished")
            .toggler(app.read_aloud_enabled, Message::ReadAloudToggled),
    );

    let sections = container(Column::new().push(connection).push(voice).spacing(24))
        .max_width(MAX_WIDTH)
        .width(Length::Fill);

    widget::scrollable(
        Column::new()
            .push(page_header::subpage_header(
                "Settings",
                "settings-symbolic",
                None,
            ))
            .push(container(sections).center_x(Length::Fill))
            .spacing(24)
            .padding(16),
    )
    .into()
}

/// Status dot, what it means, and the button that changes it.
fn connection_status(app: &LunaThinApp) -> Element<'_, Message> {
    let (label, detail) = match app.connection_status {
        ConnectionStatus::Connected if has_unapplied_changes(app) => (
            "Connected",
            "Disconnect and connect again to use the new details".to_string(),
        ),
        ConnectionStatus::Connected => ("Connected", app.server_config.host.clone()),
        ConnectionStatus::Connecting => ("Connecting...", app.server_config.host.clone()),
        ConnectionStatus::Disconnected => {
            ("Not connected", "Enter the server details below".to_string())
        }
        ConnectionStatus::Error => (
            "Couldn't connect",
            app.inline_error
                .clone()
                .unwrap_or_else(|| "Check the server details below".to_string()),
        ),
    };

    let action = match app.connection_status {
        ConnectionStatus::Connected => button::standard("Disconnect").on_press(Message::Disconnect),
        ConnectionStatus::Connecting => button::standard("Connecting..."),
        ConnectionStatus::Disconnected | ConnectionStatus::Error => {
            button::suggested("Connect").on_press(Message::Connect)
        }
    };

    Row::new()
        .push(status_dot(app.connection_status))
        .push(
            Column::new()
                .push(text(label).size(14))
                .push(secondary_text(detail))
                .spacing(2)
                .width(Length::Fill),
        )
        .push(action)
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}

fn status_dot(status: ConnectionStatus) -> Element<'static, Message> {
    icon::icon(icons::get_handle("circle-filled-symbolic", 12))
        .size(12)
        .class(cosmic::theme::Svg::custom(move |theme| {
            let cosmic = theme.cosmic();
            let color: Color = match status {
                ConnectionStatus::Connected => cosmic.success.base.into(),
                ConnectionStatus::Connecting => cosmic.warning.base.into(),
                ConnectionStatus::Error => cosmic.destructive.base.into(),
                ConnectionStatus::Disconnected => cosmic.palette.neutral_6.into(),
            };
            cosmic::iced::widget::svg::Style { color: Some(color) }
        }))
        .into()
}

/// The fields differ from what the current connection was made with.
fn has_unapplied_changes(app: &LunaThinApp) -> bool {
    app.settings_host != app.server_config.host
        || app.settings_port != app.server_config.port.to_string()
        || app.settings_api_key != app.server_config.api_key
}
