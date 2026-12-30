//! LunaAI addition, not vendored.

use bytes::Bytes;
use futures::{Stream, StreamExt};

const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Drops a UTF-8 byte order mark at the start of `stream`. `eventsource-stream`
/// panics on it, and no fixed version exists (RUSTSEC-2026-0733).
pub(crate) fn without_bom<S, E>(stream: S) -> impl Stream<Item = Result<Bytes, E>> + Unpin
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    // The bytes so far while they could still become a mark; None afterwards.
    let mut start = Some(Vec::new());
    stream.map(move |chunk| {
        let chunk = chunk?;
        let Some(mut seen) = start.take() else {
            return Ok(chunk);
        };
        seen.extend_from_slice(&chunk);
        if seen.len() < BOM.len() && BOM.starts_with(&seen) {
            start = Some(seen);
            return Ok(Bytes::new());
        }
        if seen.starts_with(BOM) {
            seen.drain(..BOM.len());
        }
        Ok(Bytes::from(seen))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eventsource_stream::Eventsource;

    async fn events(chunks: &[&[u8]]) -> Vec<String> {
        let chunks: Vec<Result<Bytes, String>> =
            chunks.iter().map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        without_bom(futures::stream::iter(chunks))
            .eventsource()
            .map(|e| e.unwrap().data)
            .collect()
            .await
    }

    #[tokio::test]
    async fn a_byte_order_mark_is_dropped() {
        let want = vec!["zażółć".to_string(), "two".to_string()];
        let text = "data: zażółć\n\ndata: two\n\n".as_bytes();
        let marked = [BOM, text].concat();
        assert_eq!(events(&[text]).await, want);
        assert_eq!(events(&[&marked]).await, want);
        let bytes: Vec<&[u8]> = marked.chunks(1).collect();
        assert_eq!(events(&bytes).await, want);
        let bytes: Vec<&[u8]> = text.chunks(1).collect();
        assert_eq!(events(&bytes).await, want);
    }
}
