use std::{net::SocketAddr, sync::Arc};

use bencode::from_bytes;
use buffers::{ByteBuf, ByteBufOwned};
use bytes::Bytes;
use librqbit_core::{
    constants::CHUNK_SIZE,
    hash_id::Id20,
    lengths::{last_element_size, ChunkInfo},
    torrent_metainfo::TorrentMetaV1Info,
};
use parking_lot::{Mutex, RwLock};
use peer_binary_protocol::{
    extended::{handshake::ExtendedHandshake, ut_metadata::UtMetadata, ExtendedMessage},
    Handshake, Message,
};
use sha1w::{ISha1, Sha1};
use tokio::sync::mpsc::UnboundedSender;
use tracing::trace;

use crate::{
    peer_connection::{
        PeerConnection, PeerConnectionHandler, PeerConnectionOptions, WriterRequest,
    },
    spawn_utils::BlockingSpawner,
    stream_connect::StreamConnector,
};

pub(crate) async fn read_metainfo_from_peer(
    addr: SocketAddr,
    peer_id: Id20,
    info_hash: Id20,
    peer_connection_options: Option<PeerConnectionOptions>,
    spawner: BlockingSpawner,
    connector: Arc<StreamConnector>,
) -> anyhow::Result<TorrentAndInfoBytes> {
    let (result_tx, result_rx) = tokio::sync::oneshot::channel::<
        anyhow::Result<(TorrentMetaV1Info<ByteBufOwned>, ByteBufOwned)>,
    >();
    let (writer_tx, writer_rx) = tokio::sync::mpsc::unbounded_channel::<WriterRequest>();
    let handler = Handler {
        addr,
        info_hash,
        writer_tx,
        result_tx: Mutex::new(Some(result_tx)),
        locked: RwLock::new(None),
    };
    let connection = PeerConnection::new(
        addr,
        info_hash,
        peer_id,
        handler,
        peer_connection_options,
        spawner,
        connector,
    );

    let result_reader = async move { result_rx.await? };
    let (_, brx) = tokio::sync::broadcast::channel(1);
    let connection_runner = async move { connection.manage_peer_outgoing(writer_rx, brx).await };

    tokio::select! {
        result = result_reader => result,
        whatever = connection_runner => match whatever {
            Ok(_) => anyhow::bail!("connection runner completed first"),
            Err(e) => Err(e)
        }
    }
}

#[derive(Default)]
struct HandlerLocked {
    metadata_size: u32,
    total_pieces: usize,
    buffer: Vec<u8>,
    received_pieces: Vec<bool>,
}

impl HandlerLocked {
    fn new(metadata_size: u32) -> anyhow::Result<Self> {
        if metadata_size == 0 || metadata_size > 2 * 1024 * 1024 {
            anyhow::bail!("metadata size {} is too big", metadata_size);
        }
        let buffer = vec![0u8; metadata_size as usize];
        let total_pieces: usize = (metadata_size as u64)
            .div_ceil(CHUNK_SIZE as u64)
            .try_into()?;
        let received_pieces = vec![false; total_pieces];
        Ok(Self {
            metadata_size,
            received_pieces,
            buffer,
            total_pieces,
        })
    }
    fn piece_size(&self, index: u32) -> usize {
        if index as usize == self.total_pieces - 1 {
            last_element_size(self.metadata_size as u64, CHUNK_SIZE as u64)
                .try_into()
                .unwrap()
        } else {
            CHUNK_SIZE as usize
        }
    }
    fn record_piece(&mut self, index: u32, data: &[u8], info_hash: Id20) -> anyhow::Result<bool> {
        if index as usize >= self.total_pieces {
            anyhow::bail!("wrong index");
        }
        let offset = (index * CHUNK_SIZE) as usize;
        let size = self.piece_size(index);
        if data.len() != size {
            anyhow::bail!(
                "expected length of piece {} to be {}, but got {}",
                index,
                size,
                data.len()
            );
        }
        if self.received_pieces[index as usize] {
            anyhow::bail!("already received piece {}", index);
        }
        let offset_end = offset + size;
        self.buffer[offset..offset_end].copy_from_slice(data);
        self.received_pieces[index as usize] = true;

        if self.received_pieces.iter().all(|p| *p) {
            // check metadata
            let mut hash = Sha1::new();
            hash.update(&self.buffer);
            if hash.finish() != info_hash.0 {
                anyhow::bail!("info checksum invalid");
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

pub type TorrentAndInfoBytes = (TorrentMetaV1Info<ByteBufOwned>, ByteBufOwned);

struct Handler {
    addr: SocketAddr,
    info_hash: Id20,
    writer_tx: UnboundedSender<WriterRequest>,
    result_tx: Mutex<Option<tokio::sync::oneshot::Sender<anyhow::Result<TorrentAndInfoBytes>>>>,
    locked: RwLock<Option<HandlerLocked>>,
}

impl PeerConnectionHandler for Handler {
    fn should_send_bitfield(&self) -> bool {
        false
    }

    fn serialize_bitfield_message_to_buf(&self, _buf: &mut Vec<u8>) -> anyhow::Result<usize> {
        Ok(0)
    }

    fn on_handshake<B>(&self, handshake: Handshake<B>) -> anyhow::Result<()> {
        if !handshake.supports_extended() {
            anyhow::bail!("this peer does not support extended handshaking, which is a prerequisite to download metadata")
        }
        Ok(())
    }

    async fn on_received_message(&self, msg: Message<ByteBuf<'_>>) -> anyhow::Result<()> {
        trace!("{}: received message: {:?}", self.addr, msg);

        if let Message::Extended(ExtendedMessage::UtMetadata(UtMetadata::Data {
            piece,
            total_size,
            data,
        })) = msg
        {
            let buffer = {
                let mut locked = self.locked.write();
                let state = locked.as_mut().ok_or_else(|| {
                    anyhow::anyhow!("metadata is not negotiated or is already complete")
                })?;
                if total_size != state.metadata_size {
                    anyhow::bail!(
                        "metadata total_size {} does not match negotiated size {}",
                        total_size,
                        state.metadata_size
                    );
                }
                if state.record_piece(piece, &data, self.info_hash)? {
                    Some(
                        locked
                            .take()
                            .ok_or_else(|| anyhow::anyhow!("metadata state is unavailable"))?
                            .buffer,
                    )
                } else {
                    None
                }
            };
            if let Some(buffer) = buffer {
                let buf = Bytes::from(buffer);
                let info = from_bytes::<TorrentMetaV1Info<ByteBuf>>(&buf)
                    .map(|i| {
                        use clone_to_owned::CloneToOwned;
                        i.clone_to_owned(Some(&buf))
                    })
                    .map(|i| (i, ByteBufOwned(buf)));

                self.result_tx
                    .lock()
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("oneshot is consumed"))?
                    .send(info)
                    .map_err(|_| {
                        anyhow::anyhow!("torrent info deserialized, but consumer closed")
                    })?;
            }
        }
        Ok(())
    }

    fn on_uploaded_bytes(&self, _bytes: u32) {}

    fn read_chunk(&self, _chunk: &ChunkInfo, _buf: &mut [u8]) -> anyhow::Result<()> {
        anyhow::bail!("the peer is not supposed to be requesting chunks")
    }

    fn on_extended_handshake(
        &self,
        extended_handshake: &ExtendedHandshake<ByteBuf>,
    ) -> anyhow::Result<()> {
        let metadata_size = match extended_handshake.metadata_size {
            Some(metadata_size) => metadata_size,
            None => anyhow::bail!("peer does not have metadata_size"),
        };

        if extended_handshake.ut_metadata().is_none() {
            anyhow::bail!("peer does not support ut_metadata");
        }

        let inner = HandlerLocked::new(metadata_size)?;
        let total_pieces = inner.total_pieces;

        self.writer_tx
            .send(WriterRequest::Message(Message::Unchoke))?;
        self.writer_tx
            .send(WriterRequest::Message(Message::Interested))?;

        self.locked.write().replace(inner);

        for i in 0..total_pieces {
            self.writer_tx
                .send(WriterRequest::Message(Message::Extended(
                    ExtendedMessage::UtMetadata(UtMetadata::Request(i.try_into()?)),
                )))?;
        }
        Ok(())
    }

    fn should_transmit_have(&self, _id: librqbit_core::lengths::ValidPieceIndex) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::{net::SocketAddr, str::FromStr, sync::Once};

    use librqbit_core::hash_id::Id20;
    use librqbit_core::peer_id::generate_peer_id;
    use librqbit_core::torrent_metainfo::torrent_from_bytes_ext;

    use crate::spawn_utils::BlockingSpawner;

    use super::*;

    static LOG_INIT: Once = std::sync::Once::new();

    fn init_logging() {
        #[allow(unused_must_use)]
        LOG_INIT.call_once(|| {
            // pretty_env_logger::try_init();
        })
    }

    fn handler(
        info_hash: Id20,
    ) -> (
        Handler,
        tokio::sync::mpsc::UnboundedReceiver<WriterRequest>,
        tokio::sync::oneshot::Receiver<anyhow::Result<TorrentAndInfoBytes>>,
    ) {
        let (writer_tx, writer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        (
            Handler {
                addr: SocketAddr::from(([127, 0, 0, 1], 1)),
                info_hash,
                writer_tx,
                result_tx: Mutex::new(Some(result_tx)),
                locked: RwLock::new(None),
            },
            writer_rx,
            result_rx,
        )
    }

    fn metadata_handshake(size: u32) -> ExtendedHandshake<ByteBuf<'static>> {
        let mut handshake = ExtendedHandshake::new();
        handshake.metadata_size = Some(size);
        handshake
    }

    fn metadata_message(piece: u32, total_size: u32, data: &[u8]) -> Message<ByteBuf<'_>> {
        Message::Extended(ExtendedMessage::UtMetadata(UtMetadata::Data {
            piece,
            total_size,
            data: ByteBuf(data),
        }))
    }

    #[test]
    fn metadata_handshake_rejects_zero_and_oversized_sizes_before_requesting_data() {
        for size in [0, 2_097_153, 33_554_432, u32::MAX] {
            let (handler, mut requests, _) = handler(Id20::default());
            let error = handler
                .on_extended_handshake(&metadata_handshake(size))
                .unwrap_err();

            assert!(error.to_string().contains("metadata size"));
            assert!(handler.locked.read().is_none());
            assert!(requests.try_recv().is_err());
        }
    }

    #[test]
    fn metadata_handshake_accepts_two_mib_and_requests_each_piece_once() {
        let (handler, mut requests, _) = handler(Id20::default());
        handler
            .on_extended_handshake(&metadata_handshake(2_097_152))
            .unwrap();

        let locked = handler.locked.read();
        let state = locked.as_ref().unwrap();
        assert_eq!(state.buffer.len(), 2_097_152);
        assert_eq!(state.total_pieces, 128);
        assert_eq!(state.received_pieces, vec![false; 128]);

        let mut requested_pieces = Vec::new();
        while let Ok(request) = requests.try_recv() {
            if let WriterRequest::Message(Message::Extended(ExtendedMessage::UtMetadata(
                UtMetadata::Request(piece),
            ))) = request
            {
                requested_pieces.push(piece);
            }
        }
        assert_eq!(requested_pieces, (0..128).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn metadata_data_before_handshake_returns_an_error_without_allocating() {
        let (handler, _, mut result) = handler(Id20::default());
        let error = handler
            .on_received_message(metadata_message(0, u32::MAX, b"unsolicited"))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("not negotiated"));
        assert!(handler.locked.read().is_none());
        assert!(matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn metadata_rejects_invalid_piece_indices_lengths_and_total_size() {
        let (handler, _requests, mut result) = handler(Id20::default());
        let metadata_size = CHUNK_SIZE + 1;
        handler
            .on_extended_handshake(&metadata_handshake(metadata_size))
            .unwrap();
        let chunk = vec![0x5a; CHUNK_SIZE as usize];

        for message in [
            metadata_message(2, metadata_size, &[0]),
            metadata_message(u32::MAX, metadata_size, &[]),
            metadata_message(0, metadata_size, &[0; 3]),
            metadata_message(1, metadata_size, &[0; 2]),
            metadata_message(0, u32::MAX, &chunk),
        ] {
            handler.on_received_message(message).await.unwrap_err();
            let locked = handler.locked.read();
            let state = locked.as_ref().unwrap();
            assert!(state.received_pieces.iter().all(|received| !received));
            assert!(state.buffer.iter().all(|byte| *byte == 0));
        }
        assert!(matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn metadata_duplicate_pieces_do_not_complete_or_bypass_checksum_validation() {
        let (handler, _requests, mut result) = handler(Id20::default());
        let metadata_size = CHUNK_SIZE + 1;
        handler
            .on_extended_handshake(&metadata_handshake(metadata_size))
            .unwrap();
        let chunk = vec![0x5a; CHUNK_SIZE as usize];
        handler
            .on_received_message(metadata_message(0, metadata_size, &chunk))
            .await
            .unwrap();

        let error = handler
            .on_received_message(metadata_message(0, metadata_size, &chunk))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already received"));
        assert_eq!(
            handler.locked.read().as_ref().unwrap().received_pieces,
            vec![true, false]
        );
        assert!(matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        let error = handler
            .on_received_message(metadata_message(1, metadata_size, &[0x5a]))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("checksum invalid"));
    }

    #[tokio::test]
    async fn metadata_reassembles_real_torrent_out_of_order_and_rejects_late_duplicates() {
        use clone_to_owned::CloneToOwned;

        let fixture = include_bytes!("../../resources/ubuntu-21.04-desktop-amd64.iso.torrent");
        let parsed = torrent_from_bytes_ext::<ByteBuf>(&fixture[..]).unwrap();
        let metadata_size = u32::try_from(parsed.info_bytes.0.len()).unwrap();
        let (handler, _requests, mut result) = handler(parsed.meta.info_hash);
        handler
            .on_extended_handshake(&metadata_handshake(metadata_size))
            .unwrap();
        let pieces: Vec<_> = parsed.info_bytes.0.chunks(CHUNK_SIZE as usize).collect();
        assert!(pieces.len() > 1);

        for (index, data) in pieces.iter().enumerate().rev() {
            handler
                .on_received_message(metadata_message(index as u32, metadata_size, data))
                .await
                .unwrap();
        }

        let (info, info_bytes) = result.try_recv().unwrap().unwrap();
        assert_eq!(info, parsed.meta.info.clone_to_owned(None));
        assert_eq!(info_bytes.as_ref(), parsed.info_bytes.0);
        assert!(handler.locked.read().is_none());
        let error = handler
            .on_received_message(metadata_message(0, metadata_size, pieces[0]))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("already complete"));
    }

    #[tokio::test]
    async fn metadata_with_valid_checksum_but_invalid_bencode_reports_decode_error() {
        let data = b"not a torrent info dictionary";
        let mut hash = Sha1::new();
        hash.update(data);
        let (handler, _requests, mut result) = handler(Id20::new(hash.finish()));
        let metadata_size = u32::try_from(data.len()).unwrap();
        handler
            .on_extended_handshake(&metadata_handshake(metadata_size))
            .unwrap();
        handler
            .on_received_message(metadata_message(0, metadata_size, data))
            .await
            .unwrap();

        assert!(result.try_recv().unwrap().is_err());
        assert!(handler.locked.read().is_none());
    }

    #[tokio::test]
    #[ignore]
    async fn test_get_torrent_metadata_from_localhost_bittorrent_client() {
        init_logging();

        let addr = SocketAddr::from_str("127.0.0.1:27311").unwrap();
        let peer_id = generate_peer_id(b"-xx1234-");
        let info_hash = Id20::from_str("9905f844e5d8787ecd5e08fb46b2eb0a42c131d7").unwrap();
        dbg!(read_metainfo_from_peer(
            addr,
            peer_id,
            info_hash,
            None,
            BlockingSpawner::new(true),
            Arc::new(Default::default())
        )
        .await
        .unwrap());
    }
}
