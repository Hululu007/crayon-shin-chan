use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt, stream};
use std::{error::Error, pin::Pin};

const PACKET_BYTES: usize = 188;
const SYNC_BYTES: usize = 2 * PACKET_BYTES + 1;
const SEARCH_END: usize = 4096;
const BUFFER_BYTES: usize = SEARCH_END + 2 * PACKET_BYTES;

type BoxError = Box<dyn Error + Send + Sync>;

fn synchronized(data: &[u8], offset: usize) -> bool {
    data[offset] == 0x47
        && data[offset + PACKET_BYTES] == 0x47
        && data[offset + 2 * PACKET_BYTES] == 0x47
}

pub(super) fn prefix_len(data: &[u8]) -> usize {
    if data.len() < SYNC_BYTES || synchronized(data, 0) {
        return 0;
    }
    let end = (data.len() - 2 * PACKET_BYTES).min(SEARCH_END);
    (1..end)
        .find(|offset| synchronized(data, *offset))
        .unwrap_or(0)
}

struct Decoder<S> {
    upstream: Pin<Box<S>>,
    prefix: Vec<u8>,
    tail: Option<Bytes>,
    passthrough: bool,
}

impl<S> Decoder<S> {
    fn finish_prefix(&mut self) -> Bytes {
        let prefix = std::mem::take(&mut self.prefix);
        let skip = prefix_len(&prefix);
        self.passthrough = true;
        Bytes::from(prefix).slice(skip..)
    }
}

pub(super) fn body<S, E>(stream: S) -> Body
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Into<Box<dyn Error + Send + Sync>> + Send + 'static,
{
    let decoder = Decoder {
        upstream: Box::pin(stream),
        prefix: Vec::with_capacity(BUFFER_BYTES),
        tail: None,
        passthrough: false,
    };
    Body::from_stream(stream::try_unfold(decoder, |mut decoder| async move {
        loop {
            if let Some(tail) = decoder.tail.take() {
                return Ok::<_, BoxError>(Some((tail, decoder)));
            }
            let next = match decoder.upstream.next().await {
                Some(Ok(next)) => next,
                Some(Err(error)) => return Err(error.into()),
                None if decoder.passthrough || decoder.prefix.is_empty() => return Ok(None),
                None => return Ok(Some((decoder.finish_prefix(), decoder))),
            };
            if decoder.passthrough {
                return Ok(Some((next, decoder)));
            }
            let take = next.len().min(BUFFER_BYTES - decoder.prefix.len());
            decoder.prefix.extend_from_slice(&next[..take]);
            if take < next.len() {
                decoder.tail = Some(next.slice(take..));
            }
            // A completed first match is final: every earlier candidate already has
            // its third sample, so later chunks cannot make an earlier offset win.
            if decoder.prefix.len() == BUFFER_BYTES
                || (decoder.prefix.len() >= SYNC_BYTES && synchronized(&decoder.prefix, 0))
                || prefix_len(&decoder.prefix) != 0
            {
                return Ok(Some((decoder.finish_prefix(), decoder)));
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use futures_util::{FutureExt, StreamExt};
    use std::{
        collections::VecDeque,
        io,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        task::{Context, Poll},
    };

    fn transport(prefix: usize, payload: usize) -> Vec<u8> {
        let mut data = vec![0x11; prefix + payload.max(377)];
        for index in (prefix..data.len()).step_by(188) {
            data[index] = 0x47;
        }
        data
    }

    async fn collect(chunks: Vec<Bytes>) -> Bytes {
        to_bytes(
            body(stream::iter(chunks.into_iter().map(Ok::<_, io::Error>))),
            usize::MAX,
        )
        .await
        .unwrap()
    }

    struct Tracked {
        items: VecDeque<io::Result<Bytes>>,
        pending: bool,
        polls: Arc<AtomicUsize>,
        dropped: Arc<AtomicBool>,
    }

    impl Stream for Tracked {
        type Item = io::Result<Bytes>;

        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let state = self.get_mut();
            state.polls.fetch_add(1, Ordering::SeqCst);
            match state.items.pop_front() {
                Some(item) => Poll::Ready(Some(item)),
                None if state.pending => Poll::Pending,
                None => Poll::Ready(None),
            }
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    fn tracked(
        items: Vec<io::Result<Bytes>>,
        pending: bool,
    ) -> (Tracked, Arc<AtomicUsize>, Arc<AtomicBool>) {
        let polls = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        (
            Tracked {
                items: items.into(),
                pending,
                polls: polls.clone(),
                dropped: dropped.clone(),
            },
            polls,
            dropped,
        )
    }

    #[test]
    fn exact_scan_boundaries_and_three_sync_bytes_are_required() {
        assert_eq!(prefix_len(&transport(1, 700)), 1);
        assert_eq!(prefix_len(&transport(4095, 377)), 4095);
        assert_eq!(prefix_len(&transport(4096, 700)), 0);
        let mut fake = vec![0x11; 5000];
        fake[1] = 0x47;
        fake[189] = 0x47;
        assert_eq!(prefix_len(&fake), 0);
        for length in 0..377 {
            assert_eq!(prefix_len(&vec![0x47; length]), 0);
        }
    }

    #[test]
    fn already_synchronized_and_earliest_offsets_take_priority() {
        let mut data = transport(0, 800);
        for index in [1, 189, 377] {
            data[index] = 0x47;
        }
        assert_eq!(prefix_len(&data), 0);
        let mut data = vec![0x11; 5000];
        for offset in [29, 1, 12] {
            for delta in [0, 188, 376] {
                data[offset + delta] = 0x47;
            }
        }
        assert_eq!(prefix_len(&data), 1);
    }

    #[tokio::test]
    async fn complete_and_one_byte_chunks_produce_the_same_bytes() {
        for offset in [0, 1, 187, 188, 189, 4095, 4096] {
            let data = transport(offset, 1000);
            let expected = &data[prefix_len(&data)..];
            let whole = collect(vec![Bytes::copy_from_slice(&data)]).await;
            let bytes = collect(data.iter().map(|v| Bytes::copy_from_slice(&[*v])).collect()).await;
            assert_eq!(whole.as_ref(), expected, "whole offset {offset}");
            assert_eq!(bytes.as_ref(), expected, "bytewise offset {offset}");
        }
    }

    #[tokio::test]
    async fn arbitrary_chunk_boundaries_and_false_candidates_preserve_the_first_match() {
        let mut data = transport(17, 5000);
        data[1] = 0x47;
        data[189] = 0x47;
        for width in [2, 17, 187, 188, 189, 376, 377, 378, 4095, 4471, 4472, 4473] {
            let chunks = data.chunks(width).map(Bytes::copy_from_slice).collect();
            let output = collect(chunks).await;
            assert_eq!(output.as_ref(), &data[17..], "chunk width {width}");
        }
    }

    #[tokio::test]
    async fn short_eof_and_no_match_never_lose_bytes() {
        for data in [
            Vec::new(),
            vec![0x47; 376],
            vec![0x22; 377],
            vec![0x22; 4471],
            vec![0x22; 4472],
            vec![0x22; 10000],
        ] {
            let chunks = data.chunks(113).map(Bytes::copy_from_slice).collect();
            assert_eq!(collect(chunks).await.as_ref(), data.as_slice());
        }
        let data = transport(1, 377);
        assert_eq!(
            collect(vec![Bytes::from(data.clone())]).await.as_ref(),
            &data[1..]
        );
    }

    #[tokio::test]
    async fn huge_first_chunk_uses_a_bounded_prefix_and_zero_copy_tail() {
        let source = Bytes::from(transport(4095, 1024 * 1024));
        let (upstream, polls, _) = tracked(vec![Ok(source.clone())], false);
        let mut output = Box::pin(body(upstream).into_data_stream());
        let first = output.next().await.unwrap().unwrap();
        assert_eq!(first.as_ref(), &source[4095..4472]);
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        let tail = output.next().await.unwrap().unwrap();
        assert_eq!(tail.as_ref(), &source[4472..]);
        assert_eq!(tail.as_ptr(), source.as_ptr().wrapping_add(4472));
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        assert!(output.next().await.is_none());
    }

    #[test]
    fn synchronized_stream_passes_at_377_without_polling_for_more() {
        let data = Bytes::from(transport(0, 377));
        let (upstream, polls, dropped) = tracked(vec![Ok(data.clone())], true);
        let mut output = Box::pin(body(upstream).into_data_stream());
        let first = output.next().now_or_never().unwrap().unwrap().unwrap();
        assert_eq!(first, data);
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        drop(output);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn unmatched_prefix_waits_for_4472_or_eof() {
        let first = Bytes::from(vec![0x11; 4471]);
        let (upstream, polls, dropped) = tracked(vec![Ok(first)], true);
        let mut output = Box::pin(body(upstream).into_data_stream());
        assert!(output.next().now_or_never().is_none());
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        drop(output);
        assert!(dropped.load(Ordering::SeqCst));

        let data = Bytes::from(vec![0x11; 4472]);
        let (upstream, polls, _) = tracked(vec![Ok(data.clone())], true);
        let mut output = Box::pin(body(upstream).into_data_stream());
        assert_eq!(
            output.next().now_or_never().unwrap().unwrap().unwrap(),
            data
        );
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn upstream_errors_propagate_before_and_after_prefix_decision() {
        for data in [Bytes::from(vec![0x11; 100]), Bytes::from(transport(0, 600))] {
            let decided = data.len() >= 377;
            let (upstream, _, dropped) = tracked(
                vec![
                    Ok(data.clone()),
                    Err(io::Error::other("fixture read failure")),
                ],
                false,
            );
            let mut output = Box::pin(body(upstream).into_data_stream());
            if decided {
                assert_eq!(output.next().await.unwrap().unwrap(), data);
            }
            let error = output.next().await.unwrap().unwrap_err();
            assert!(error.to_string().contains("fixture read failure"));
            assert!(dropped.load(Ordering::SeqCst));
            assert!(output.next().await.is_none());
        }
    }

    #[test]
    fn dropping_an_unpolled_or_pending_body_releases_upstream() {
        let (upstream, polls, dropped) = tracked(Vec::new(), true);
        let output = body(upstream);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        drop(output);
        assert!(dropped.load(Ordering::SeqCst));

        let (upstream, polls, dropped) = tracked(vec![Ok(Bytes::from_static(b"prefix"))], true);
        let mut output = Box::pin(body(upstream).into_data_stream());
        assert!(output.next().now_or_never().is_none());
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        drop(output);
        assert!(dropped.load(Ordering::SeqCst));
    }
}
