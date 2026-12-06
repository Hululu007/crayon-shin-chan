use std::{collections::HashSet, future::Future, net::SocketAddr, sync::Arc};

use anyhow::Context;
use buffers::ByteBufOwned;
use futures::{stream::FuturesUnordered, Stream, StreamExt};
use librqbit_core::torrent_metainfo::TorrentMetaV1Info;
use tracing::{debug, error_span, Instrument};

use crate::{
    peer_connection::PeerConnectionOptions, peer_info_reader, spawn_utils::BlockingSpawner,
    stream_connect::StreamConnector,
};
use librqbit_core::hash_id::Id20;

const MAX_METAINFO_PEERS: usize = 256;
const MAX_METAINFO_CONNECTIONS: usize = 4;

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum ReadMetainfoResult<Rx> {
    Found {
        info: TorrentMetaV1Info<ByteBufOwned>,
        info_bytes: ByteBufOwned,
        rx: Rx,
        seen: HashSet<SocketAddr>,
    },
    ChannelClosed {
        #[allow(dead_code)]
        seen: HashSet<SocketAddr>,
    },
}

pub async fn read_metainfo_from_peer_receiver<A: Stream<Item = SocketAddr> + Unpin>(
    peer_id: Id20,
    info_hash: Id20,
    initial_addrs: Vec<SocketAddr>,
    addrs_stream: A,
    peer_connection_options: Option<PeerConnectionOptions>,
    connector: Arc<StreamConnector>,
) -> ReadMetainfoResult<A> {
    let read_info = |addr| {
        let connector = connector.clone();
        async move {
            peer_info_reader::read_metainfo_from_peer(
                addr,
                peer_id,
                info_hash,
                peer_connection_options,
                BlockingSpawner::new(true),
                connector,
            )
            .instrument(error_span!("read_metainfo_from_peer", ?addr))
            .await
            .with_context(|| format!("error reading metainfo from {addr}"))
        }
    };

    read_metainfo_from_peer_receiver_with(initial_addrs, addrs_stream, read_info).await
}

async fn read_metainfo_from_peer_receiver_with<A, F, Fut>(
    initial_addrs: Vec<SocketAddr>,
    mut addrs: A,
    read_info: F,
) -> ReadMetainfoResult<A>
where
    A: Stream<Item = SocketAddr> + Unpin,
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = anyhow::Result<peer_info_reader::TorrentAndInfoBytes>>,
{
    let mut seen = HashSet::<SocketAddr>::new();
    let semaphore = tokio::sync::Semaphore::new(MAX_METAINFO_CONNECTIONS);
    let read_info_guarded = |addr| {
        let semaphore = &semaphore;
        let read_info = &read_info;
        async move {
            let token = semaphore.acquire().await?;
            let ret = read_info(addr).await;
            drop(token);
            ret
        }
    };

    let mut unordered = FuturesUnordered::new();

    for a in initial_addrs {
        if seen.len() >= MAX_METAINFO_PEERS {
            break;
        }
        if seen.insert(a) {
            unordered.push(read_info_guarded(a));
        }
    }

    let mut addrs_completed = seen.len() >= MAX_METAINFO_PEERS;

    loop {
        if addrs_completed && unordered.is_empty() {
            return ReadMetainfoResult::ChannelClosed { seen };
        }

        tokio::select! {
            done = unordered.next(), if !unordered.is_empty() => {
                match done {
                    Some(Ok((info, info_bytes))) => return ReadMetainfoResult::Found { info, info_bytes, seen, rx: addrs },
                    Some(Err(e)) => {
                        debug!("{:#}", e);
                    },
                    None => unreachable!()
                }
            }

            next_addr = addrs.next(), if !addrs_completed && unordered.len() < MAX_METAINFO_CONNECTIONS => {
                match next_addr {
                    Some(addr) => {
                        if seen.insert(addr) {
                            unordered.push(read_info_guarded(addr));
                            if seen.len() >= MAX_METAINFO_PEERS {
                                addrs_completed = true;
                            }
                        }
                        continue;
                    },
                    None => {
                        addrs_completed = true;
                    },
                }
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use dht::{DhtBuilder, Id20};
    use librqbit_core::peer_id::generate_peer_id;

    use super::*;
    use std::{
        str::FromStr,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Once,
        },
        time::Duration,
    };

    static LOG_INIT: Once = Once::new();

    fn init_logging() {
        #[allow(unused_must_use)]
        LOG_INIT.call_once(|| {
            // pretty_env_logger::try_init();
        })
    }

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[tokio::test]
    async fn metadata_initial_peer_budget_stops_before_polling_discovery() {
        let attempts = parking_lot::Mutex::new(Vec::new());
        let discovery = futures::stream::poll_fn(|_| {
            panic!("discovery must not be polled after the initial peer budget is full")
        });
        let result = read_metainfo_from_peer_receiver_with(
            (1..=300).map(peer).collect(),
            discovery,
            |addr| {
                attempts.lock().push(addr);
                std::future::ready(Err(anyhow::anyhow!("peer has no metadata")))
            },
        )
        .await;

        let ReadMetainfoResult::ChannelClosed { seen } = result else {
            panic!("failed peers must exhaust the search");
        };
        let expected: HashSet<_> = (1..=256).map(peer).collect();
        assert_eq!(seen, expected);
        assert_eq!(attempts.lock().len(), 256);
        assert_eq!(
            attempts.lock().iter().copied().collect::<HashSet<_>>(),
            seen
        );
    }

    #[tokio::test]
    async fn metadata_peer_budget_deduplicates_initial_and_discovered_addresses() {
        let attempts = parking_lot::Mutex::new(Vec::new());
        let discovery =
            futures::stream::iter((1..=300).flat_map(|port| std::iter::repeat(peer(port)).take(3)));
        let result = read_metainfo_from_peer_receiver_with(
            vec![peer(1), peer(1), peer(2)],
            discovery,
            |addr| {
                attempts.lock().push(addr);
                std::future::ready(Err(anyhow::anyhow!("peer has no metadata")))
            },
        )
        .await;

        let ReadMetainfoResult::ChannelClosed { seen } = result else {
            panic!("failed peers must exhaust the search");
        };
        assert_eq!(seen, (1..=256).map(peer).collect());
        assert_eq!(attempts.lock().len(), 256);
        assert_eq!(
            attempts.lock().iter().copied().collect::<HashSet<_>>(),
            seen
        );
    }

    #[tokio::test]
    async fn metadata_peer_connections_never_exceed_four_and_release_permits() {
        for initial_count in [0, 12] {
            let release = tokio::sync::Semaphore::new(0);
            let active = AtomicUsize::new(0);
            let maximum = AtomicUsize::new(0);
            let attempts = AtomicUsize::new(0);
            let result = read_metainfo_from_peer_receiver_with(
                (1..=initial_count).map(peer).collect(),
                futures::stream::iter((initial_count + 1..=12).map(peer)),
                |_| async {
                    let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(count, Ordering::SeqCst);
                    attempts.fetch_add(1, Ordering::SeqCst);
                    release.acquire().await.unwrap().forget();
                    active.fetch_sub(1, Ordering::SeqCst);
                    anyhow::bail!("peer has no metadata")
                },
            );
            tokio::pin!(result);

            assert!(futures::poll!(&mut result).is_pending());
            assert_eq!(active.load(Ordering::SeqCst), 4);
            assert_eq!(attempts.load(Ordering::SeqCst), 4);

            release.add_permits(12);
            let result = tokio::time::timeout(Duration::from_secs(1), result)
                .await
                .expect("failed peers must release permits for the remaining peers");
            let ReadMetainfoResult::ChannelClosed { seen } = result else {
                panic!("failed peers must exhaust the search");
            };
            assert_eq!(seen.len(), 12);
            assert_eq!(attempts.load(Ordering::SeqCst), 12);
            assert_eq!(maximum.load(Ordering::SeqCst), 4);
            assert_eq!(active.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn metadata_success_drops_pending_reads_and_returns_unconsumed_discovery() {
        use clone_to_owned::CloneToOwned;
        use librqbit_core::torrent_metainfo::torrent_from_bytes_ext;

        struct ActiveRead<'a>(&'a AtomicUsize);
        impl Drop for ActiveRead<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let fixture = include_bytes!("../resources/ubuntu-21.04-desktop-amd64.iso.torrent");
        let parsed = torrent_from_bytes_ext::<buffers::ByteBuf>(&fixture[..]).unwrap();
        let expected_info = &parsed.meta.info;
        let expected_bytes = parsed.info_bytes.0;
        let active = &AtomicUsize::new(0);
        let winner = &tokio::sync::Notify::new();
        let result = read_metainfo_from_peer_receiver_with(
            (1..=256).map(peer).collect(),
            futures::stream::iter((257..=300).map(peer)),
            |addr| async move {
                active.fetch_add(1, Ordering::SeqCst);
                let _active = ActiveRead(active);
                if addr != peer(1) {
                    return std::future::pending().await;
                }
                winner.notified().await;
                Ok((
                    expected_info.clone_to_owned(None),
                    ByteBufOwned(bytes::Bytes::copy_from_slice(expected_bytes)),
                ))
            },
        );
        tokio::pin!(result);

        assert!(futures::poll!(&mut result).is_pending());
        assert_eq!(active.load(Ordering::SeqCst), 4);
        winner.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(1), result)
            .await
            .expect("one successful peer must complete the search");
        let ReadMetainfoResult::Found {
            info,
            info_bytes,
            mut rx,
            seen,
        } = result
        else {
            panic!("the successful peer must return its metadata");
        };
        assert_eq!(info, expected_info.clone_to_owned(None));
        assert_eq!(info_bytes.as_ref(), expected_bytes);
        assert_eq!(seen.len(), 256);
        assert_eq!(rx.next().await, Some(peer(257)));
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    #[ignore]
    async fn read_metainfo_from_dht() {
        init_logging();

        let info_hash = Id20::from_str("cab507494d02ebb1178b38f2e9d7be299c86b862").unwrap();
        let dht = DhtBuilder::new().await.unwrap();

        let peer_rx = dht.get_peers(info_hash, None);
        let peer_id = generate_peer_id(b"-xx1234-");
        match read_metainfo_from_peer_receiver(
            peer_id,
            info_hash,
            Vec::new(),
            peer_rx,
            None,
            Arc::new(Default::default()),
        )
        .await
        {
            ReadMetainfoResult::Found { info, .. } => dbg!(info),
            ReadMetainfoResult::ChannelClosed { .. } => todo!("should not have happened"),
        };
    }
}
