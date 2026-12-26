//! One-time repair of messages stored by older versions: attachments were named
//! after their internal id, and PDFs were stored without their text.

use crate::llm::attachments::uid;
use crate::storage::Storage;
use std::path::Path;

/// What the old document converter produced for every PDF.
const NOT_READ: &str = "[pdf file](";

/// Fix old attachments. Reads files, so run it off the async runtime.
pub fn repair_old_attachments(storage: &Storage, inline_max_chars: usize) -> rusqlite::Result<usize> {
    let mut repaired = 0;
    for (row, mut attachments) in storage.messages_with_attachments(None)? {
        let mut changed = false;
        for a in &mut attachments {
            let id = uid(a).to_string();
            let named_after_id = Path::new(&a.file_name).file_stem().and_then(std::ffi::OsStr::to_str) == Some(&id);
            if named_after_id && let Some(name) = storage.upload_name(&id)? {
                a.file_name = name;
                changed = true;
            }
            if a.content.as_deref().is_some_and(|c| c.starts_with(NOT_READ)) {
                match crate::llm::extract::text(Path::new(&a.file_path)) {
                    Ok(text) => {
                        a.content = Some(text);
                        super::attachment_rag::trim_for_inline(a, inline_max_chars);
                    }
                    Err(e) => (a.content, a.note) = (None, Some(e)),
                }
                changed = true;
            }
        }
        if changed {
            storage.update_message_attachments(row, &attachments)?;
            repaired += 1;
        }
    }
    Ok(repaired)
}
