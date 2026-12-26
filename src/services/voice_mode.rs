//! Guidance for turns the user speaks in a client's voice mode.
//!
//! The reply is turned into speech while it is still streaming, so it should
//! sound natural read aloud and open with something worth hearing right away.

use crate::llm::{Message as LlmMessage, Role};

/// Appended to the system prompt for the duration of a voice-mode run.
pub const VOICE_MODE_INSTRUCTION: &str = "\
## Voice conversation
The user is talking to you by voice right now. Your reply is converted to speech \
while you write it, so they are listening, not reading.
- Open with a short, direct first sentence that answers or acknowledges; it is \
spoken while the rest is still being written.
- Write the way people speak: plain sentences, no markdown, headings, tables, \
bullet lists, code blocks, emoji or URLs. If something really needs code or a \
table, say it is in the chat and summarise it in one sentence.
- Keep it brief, usually two to four sentences. Offer to go deeper instead of \
covering everything.
- Before calling a tool, first write one short sentence saying what you are about \
to do, for example \"Let me check your calendar.\", so the user is not left in silence.
- Say numbers, dates, times and units the way you would say them aloud.
- The user's words come from speech recognition and may contain mistakes. Go with \
the most plausible meaning and ask a short question only if it is genuinely unclear.
- Reply in the language the user is speaking.";

/// Adds [`VOICE_MODE_INSTRUCTION`] to the leading system prompt.
///
/// It is merged into the first system message rather than added as a new one:
/// some provider adapters keep only the first system message, and the leading
/// block is the one every provider honours. Without a system message, one is
/// inserted at the start. Never persisted.
pub fn apply_voice_mode(messages: &mut Vec<LlmMessage>) {
    match messages.first_mut() {
        Some(first) if matches!(first.role, Role::System) => {
            if first.content.contains(VOICE_MODE_INSTRUCTION) {
                return;
            }
            if !first.content.trim().is_empty() {
                first.content.push_str("\n\n");
            }
            first.content.push_str(VOICE_MODE_INSTRUCTION);
        }
        _ => messages.insert(
            0,
            LlmMessage::new(Role::System, VOICE_MODE_INSTRUCTION.to_string()),
        ),
    }
}

/// Longest tail of the interrupted reply quoted back to the model.
const MAX_HEARD_CHARS: usize = 400;

/// Tells the model its previous spoken reply was cut off, and where.
///
/// The full reply is in the history, but the user only heard it up to
/// `heard`; without this note the model assumes they know the rest. Inserted
/// as a system note right before the current user turn. Never persisted.
pub fn apply_interruption_note(messages: &mut Vec<LlmMessage>, heard: &str) {
    let heard = heard.split_whitespace().collect::<Vec<_>>().join(" ");
    let tail: String = if heard.chars().count() > MAX_HEARD_CHARS {
        let skip = heard.chars().count() - MAX_HEARD_CHARS;
        let cut: String = heard.chars().skip(skip).collect();
        // Start on a word boundary rather than mid-word.
        let cut = match cut.find(' ') {
            Some(i) if !heard.chars().nth(skip - 1).is_some_and(char::is_whitespace) => {
                cut[i + 1..].to_string()
            }
            _ => cut,
        };
        format!("…{cut}")
    } else {
        heard
    };
    let body = if tail.is_empty() {
        "[Voice interruption] The user cut in before hearing any of your previous \
         reply. Do not assume they know what it said."
            .to_string()
    } else {
        format!(
            "[Voice interruption] The user cut in while you were speaking. The last \
             thing they heard you say was: \"{tail}\". They did not hear the rest of \
             that reply, so do not assume they know it; if it still matters, briefly \
             repeat the essential part."
        )
    };
    let pos = messages
        .iter()
        .rposition(|m| matches!(m.role, Role::User))
        .unwrap_or(messages.len());
    messages.insert(pos, LlmMessage::new(Role::System, body));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_note_goes_before_the_current_user_turn() {
        let mut msgs = vec![
            LlmMessage::new(Role::System, "sys".into()),
            LlmMessage::new(Role::User, "tell me about rust".into()),
            LlmMessage::new(Role::Assistant, "Rust is a language. It has...".into()),
            LlmMessage::new(Role::User, "wait, what about go".into()),
        ];
        apply_interruption_note(&mut msgs, "Rust is a language.");
        assert_eq!(msgs.len(), 5);
        assert!(matches!(msgs[3].role, Role::System));
        assert!(msgs[3].content.contains("\"Rust is a language.\""));
        assert_eq!(msgs[4].content, "wait, what about go");
    }

    #[test]
    fn interruption_note_quotes_only_the_tail() {
        let mut msgs = vec![LlmMessage::new(Role::User, "next".into())];
        let long = "word ".repeat(300);
        apply_interruption_note(&mut msgs, &long);
        let note = &msgs[0].content;
        assert!(note.contains("…word"));
        assert!(note.len() < 800);
    }

    #[test]
    fn interruption_before_any_audio() {
        let mut msgs = vec![LlmMessage::new(Role::User, "next".into())];
        apply_interruption_note(&mut msgs, "  ");
        assert!(msgs[0].content.contains("before hearing any"));
    }

    #[test]
    fn merges_into_the_leading_system_prompt() {
        let mut msgs = vec![
            LlmMessage::new(Role::System, "You are Luna.".into()),
            LlmMessage::new(Role::System, "Profile prompt".into()),
            LlmMessage::new(Role::User, "hi".into()),
        ];
        apply_voice_mode(&mut msgs);
        assert_eq!(msgs.len(), 3);
        assert!(msgs[0].content.starts_with("You are Luna.\n\n## Voice conversation"));
        assert_eq!(msgs[1].content, "Profile prompt");
    }

    #[test]
    fn inserts_a_system_prompt_when_there_is_none() {
        let mut msgs = vec![LlmMessage::new(Role::User, "hi".into())];
        apply_voice_mode(&mut msgs);
        assert_eq!(msgs.len(), 2);
        assert!(matches!(msgs[0].role, Role::System));
        assert_eq!(msgs[0].content, VOICE_MODE_INSTRUCTION);
    }

    #[test]
    fn is_idempotent() {
        let mut msgs = vec![LlmMessage::new(Role::System, "sys".into())];
        apply_voice_mode(&mut msgs);
        let once = msgs[0].content.clone();
        apply_voice_mode(&mut msgs);
        assert_eq!(msgs[0].content, once);
    }
}
