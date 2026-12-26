//! What a model gets to see of attached files.
//!
//! Every provider adapter calls [`flatten`], so files look the same to every
//! model: text goes into the message text, images are inline PNG/JPEG/GIF/WebP.
//! A file that can't be shown is always mentioned together with the reason,
//! never dropped silently.

use super::capabilities::vision_support;
use super::tokenizer::TokenCounter;
use super::{Attachment, Message, Role};
use crate::config::ModelPreset;

/// An image as base64 data in a format every vision API accepts.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineImage {
    pub mime: String,
    pub data: String,
}

impl InlineImage {
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.data)
    }
}

/// Upload id of an attachment (`uploads/…/{uid}.{ext}`).
pub fn uid(attachment: &Attachment) -> &str {
    std::path::Path::new(&attachment.file_path)
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("")
}

pub fn is_image(attachment: &Attachment) -> bool {
    attachment.mime_type.starts_with("image/")
}

fn attribute(s: &str) -> String {
    s.replace(['"', '<', '>', '\n', '\r'], "'")
}

fn render_text(a: &Attachment) -> String {
    let name = attribute(&a.file_name);
    let id = uid(a);
    if let Some(description) = &a.description {
        return format!("<attached_image name=\"{name}\" id=\"{id}\">\n{description}\n</attached_image>");
    }
    if is_image(a) && a.content.is_some() {
        return format!("<attached_image name=\"{name}\" id=\"{id}\"/>");
    }
    let body = match (&a.content, &a.note) {
        (Some(text), _) if !is_image(a) => {
            let shown = text.chars().count();
            match a.total_chars {
                Some(total) if total > shown => format!(
                    "{text}\n[Only the first {shown} of {total} characters are shown. To read on, call \
                     read_attachment with id \"{id}\" and offset {shown}, if you have that tool.]"
                ),
                _ => text.clone(),
            }
        }
        (_, note) => format!(
            "[The content of this file is NOT available to you: {}. Tell the user; do not guess what it contains.]",
            note.as_deref().unwrap_or("it could not be read")
        ),
    };
    format!("<attached_file name=\"{name}\" id=\"{id}\">\n{body}\n</attached_file>")
}

/// Message text including all attached text, plus the images to send natively.
pub fn flatten(content: String, attachments: Option<Vec<Attachment>>) -> (String, Vec<InlineImage>) {
    let mut text = content;
    let mut images = Vec::new();
    for a in attachments.unwrap_or_default() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&render_text(&a));
        if is_image(&a) && a.description.is_none()
            && let Some(data) = a.content
        {
            images.push(InlineImage { mime: a.mime_type, data });
        }
    }
    (text, images)
}

/// Message content for OpenAI-style chat APIs: a plain string unless there are
/// images, since many text-only endpoints reject content arrays.
pub fn openai_content(content: String, attachments: Option<Vec<Attachment>>) -> serde_json::Value {
    let (text, images) = flatten(content, attachments);
    if images.is_empty() {
        return serde_json::Value::String(text);
    }
    let mut parts = vec![serde_json::json!({"type": "text", "text": text})];
    parts.extend(
        images.iter().map(|i| serde_json::json!({"type": "image_url", "image_url": {"url": i.data_url()}})),
    );
    serde_json::Value::Array(parts)
}

/// Adapt attachments to the model: leave out images it can't see, and keep
/// attached text within a share of its context window so that it can never push
/// the user's own words out. The newest message gets its share first.
pub fn fit(messages: &mut [Message], preset: &ModelPreset) {
    // About 40% of the window, at a cautious 3 characters per token.
    let limit = TokenCounter::new(preset).get_context_limit(preset);
    let mut budget = limit * 2 / 5 * 3;
    let sees_images = vision_support(preset) != Some(false);

    for message in messages.iter_mut().rev() {
        let Some(attachments) = message.attachments.as_mut() else { continue };
        for a in attachments.iter_mut() {
            if is_image(a) && a.description.is_none() && a.content.is_some() && !sees_images {
                a.content = None;
                a.note = Some(
                    "the current model can't see images, and no vision model is set up to describe them".into(),
                );
            }
        }
        // Small files first: what they leave unused goes to the larger ones.
        let mut texts: Vec<(usize, &mut Attachment)> = attachments
            .iter_mut()
            .filter(|a| !is_image(a))
            .filter_map(|a| Some((a.content.as_ref()?.chars().count(), a)))
            .collect();
        texts.sort_by_key(|(len, _)| *len);
        let mut left = texts.len();
        for (len, a) in texts {
            let share = budget / left;
            left -= 1;
            if len > share {
                a.total_chars = Some(a.total_chars.unwrap_or(len));
                a.content = a.content.as_ref().map(|c| c.chars().take(share).collect());
            }
            budget -= len.min(share);
        }
    }
}

/// Shorten the newest user message until `tokens` fit. Last resort when a
/// message alone exceeds the context window; it must never vanish.
pub fn squeeze(message: &Message, counter: &TokenCounter, tokens: usize) -> Message {
    let mut m = message.clone();
    debug_assert!(m.role == Role::User);
    for a in m.attachments.iter_mut().flatten() {
        a.content = None;
        a.description = None;
        a.note = Some("it is too large for the current model's context window".into());
    }
    let mut keep = m.content.chars().count();
    while counter.count_message_tokens(&m) > tokens && keep > 200 {
        keep = keep * 3 / 4;
        m.content = format!(
            "{}\n[Message shortened: it is too long for the current model. Tell the user.]",
            message.content.chars().take(keep).collect::<String>()
        );
    }
    m
}

/// Remove `@attach:<uid>` markers of files that travel as attachments anyway.
pub fn strip_markers(content: &str, attachments: &[Attachment]) -> String {
    let mut out = content.to_string();
    for a in attachments {
        let id = uid(a);
        if !id.is_empty() {
            out = out.replace(&format!(" @attach:{id}"), "").replace(&format!("@attach:{id}"), "");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, content: Option<String>) -> Attachment {
        Attachment {
            file_path: format!("/up/{name}-id.x"),
            file_name: name.into(),
            mime_type: "text/plain".into(),
            content,
            ..Attachment::default()
        }
    }

    fn image(name: &str) -> Attachment {
        Attachment { mime_type: "image/png".into(), ..file(name, Some("QUJD".into())) }
    }

    fn preset(model: &str, limit: usize) -> ModelPreset {
        ModelPreset {
            backend: "openai".into(),
            model: model.into(),
            context_window_size: Some(limit),
            ..ModelPreset::default()
        }
    }

    #[test]
    fn everything_attached_is_visible_or_explained() {
        let mut described = image("cat.png");
        described.description = Some("a cat".into());
        let mut scan = file("scan.pdf", None);
        scan.note = Some("it is a scan".into());
        let (text, images) =
            flatten("Look".into(), Some(vec![file("a.txt", Some("hello".into())), image("b.png"), described, scan]));
        assert!(text.starts_with("Look\n\n"));
        for part in ["name=\"a.txt\"", "hello", "name=\"b.png\"", "a cat", "name=\"scan.pdf\"", "it is a scan"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].data_url(), "data:image/png;base64,QUJD");
        assert_eq!(flatten("x".into(), None), ("x".into(), vec![]));
    }

    #[test]
    fn long_files_are_cut_to_the_model_and_point_to_the_rest() {
        let mut msgs = vec![
            Message::new_with_attachments(Role::User, "old".into(), vec![file("old.txt", Some("o".repeat(9000)))]),
            Message::new_with_attachments(
                Role::User,
                "new".into(),
                vec![file("big.txt", Some("b".repeat(200_000))), file("small.txt", Some("s".repeat(100)))],
            ),
        ];
        fit(&mut msgs, &preset("gpt-4o", 10_000));
        let len = |m: usize, a: usize| msgs[m].attachments.as_ref().unwrap()[a].content.as_ref().unwrap().len();
        assert_eq!((len(1, 1), len(1, 0), len(0, 0)), (100, 11_900, 0));
        let (text, _) = flatten("new".into(), msgs[1].attachments.clone());
        assert!(text.contains("first 11900 of 200000 characters"));
        assert!(text.contains("read_attachment"));
    }

    #[test]
    fn models_without_vision_are_told_about_images() {
        let mut msgs = vec![Message::new_with_attachments(Role::User, "?".into(), vec![image("b.png")])];
        fit(&mut msgs, &preset("gpt-4o", 10_000));
        assert!(msgs[0].attachments.as_ref().unwrap()[0].content.is_some());
        fit(&mut msgs, &preset("gpt-3.5-turbo", 10_000));
        let (text, images) = flatten("?".into(), msgs[0].attachments.clone());
        assert!(images.is_empty() && text.contains("can't see images"));
    }

    #[test]
    fn squeeze_keeps_the_question() {
        let m = Message::new_with_attachments(
            Role::User,
            format!("QUESTION {}", "word ".repeat(20_000)),
            vec![file("a.txt", Some("x".repeat(100_000)))],
        );
        let counter = TokenCounter::cl100k();
        let s = squeeze(&m, &counter, 2000);
        assert!(s.content.starts_with("QUESTION"));
        assert!(counter.count_message_tokens(&s) <= 2000);
    }

    #[test]
    fn markers_of_attached_files_are_removed() {
        let a = file("n", None);
        assert_eq!(strip_markers("look @attach:n-id @attach:other", &[a]), "look @attach:other");
    }
}
