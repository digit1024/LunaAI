//! Small, dimmed text for descriptions, dates and previews.

use cosmic::{
    iced::Color,
    widget::{text, Text},
};

/// Dimmed relative to the theme's text color, so it stays readable in light and dark themes.
pub fn secondary_text<'a>(
    content: impl Into<std::borrow::Cow<'a, str>> + 'a,
) -> Text<'a, cosmic::Theme> {
    text(content)
        .size(12)
        .class(cosmic::style::Text::Custom(|theme| {
            let on: Color = theme.cosmic().background(theme.transparent).component.on.into();
            cosmic::iced::widget::text::Style {
                color: Some(Color { a: on.a * 0.7, ..on }),
                ..Default::default()
            }
        }))
}
