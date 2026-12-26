//! Chunk + vector index for large attachment text (requires embedding + sqlite-vec).

use crate::config::AttachmentRagConfig;
use crate::embeddings::EmbeddingProvider;
use crate::storage::sqlite_storage_simple::AttachmentDocChunk;
use crate::llm::Attachment;
use crate::storage::Storage;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn chunk_text(s: &str, chunk_chars: usize, overlap: usize) -> Vec<String> {
    if chunk_chars == 0 {
        return if s.is_empty() {
            vec![]
        } else {
            vec![s.to_string()]
        };
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return vec![];
    }
    let mut out = Vec::new();
    let step = chunk_chars.saturating_sub(overlap).max(1);
    let mut i = 0;
    while i < chars.len() {
        let end = (i + chunk_chars).min(chars.len());
        let piece: String = chars[i..end].iter().collect();
        if !piece.trim().is_empty() {
            out.push(piece);
        }
        if end >= chars.len() {
            break;
        }
        i += step;
    }
    out
}

fn hash_text(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    h.finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Limit stored text to `max_chars`, remembering the full length. The model is
/// told how to read the rest when the message is built.
pub fn trim_for_inline(attachment: &mut Attachment, max_chars: usize) {
    if attachment.mime_type.starts_with("image/") {
        return;
    }
    if let Some(text) = &attachment.content {
        let total = text.chars().count();
        if total > max_chars {
            attachment.total_chars = Some(total);
            attachment.content = Some(text.chars().take(max_chars).collect());
        }
    }
}

/// Build the vector index of a file whose text was too long to be stored whole.
pub async fn index_large_attachment_if_needed(
    storage: Arc<Storage>,
    embedding_provider: Option<&dyn EmbeddingProvider>,
    rag: &AttachmentRagConfig,
    conversation_id: &str,
    attachment_uid: &str,
    file_name: &str,
    file_path: &str,
) -> Result<()> {
    let Some(provider) = embedding_provider else {
        return Ok(());
    };

    let path = std::path::PathBuf::from(file_path);
    let Ok(Ok(full_text)) = tokio::task::spawn_blocking(move || crate::llm::extract::text(&path)).await else {
        return Ok(());
    };

    let chunks = chunk_text(&full_text, rag.chunk_chars, rag.chunk_overlap);
    if chunks.is_empty() {
        return Ok(());
    }

    {
        let guard = storage.clone();
        guard
            .delete_attachment_doc_chunks_for(conversation_id, attachment_uid)
            .context("clear attachment chunk index")?;
    }

    let content_hash = hash_text(&full_text);
    for (idx, chunk) in chunks.iter().enumerate() {
        let emb = provider
            .embed(chunk)
            .await
            .with_context(|| format!("embed attachment chunk {}", idx))?;
        let guard = storage.clone();
        guard.insert_attachment_doc_chunk(AttachmentDocChunk {
            conversation_id,
            attachment_uid,
            file_name,
            chunk_index: idx as i32,
            text: chunk,
            content_hash: &content_hash,
            embedding: &emb,
        })?;
    }

    Ok(())
}
