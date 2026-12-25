//! Membaca seluruh isi satu file vault ke RAM untuk pratinjau di dalam aplikasi.
//! Tidak bergantung pada virtual drive dan tidak pernah menulis plaintext ke disk.

use std::collections::HashMap;
use std::future::Future;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt, stream};
use nusadisk_core::VaultReadHandle;
use nusadisk_core::crypto::{PLAINTEXT_BLOCK_SIZE, RootKey};
use nusadisk_core::db::{BlobRecord, FileExtentRecord, NodeKind, VaultDb};
use nusadisk_core::telegram::{BlobTransport, TelegramChannelInfo};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{CachedBlockReader, VfsError};

/// Blok yang diunduh bersamaan, sama dengan drive virtual (1 blok + 3 prefetch).
pub(crate) const PARALLEL_BLOCKS: usize = 4;
/// FLOOD_WAIT di atas ini dilaporkan sebagai error, seperti pada jalur upload.
const MAX_FLOOD_WAIT_SECS: u64 = 30;
const MAX_FLOOD_RETRIES: usize = 12;

/// Mengembalikan seluruh isi file `node_id` yang sudah didekripsi. File yang lebih
/// besar dari `max_bytes` ditolak sebelum ada blok yang diunduh.
pub async fn read_node_bytes_limited(
    reader: &Arc<CachedBlockReader>,
    db_path: &Path,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    transport: Arc<dyn BlobTransport>,
    node_id: &str,
    max_bytes: u64,
) -> Result<Zeroizing<Vec<u8>>, VfsError> {
    let file = StoredFile::load(db_path, node_id)?;
    if file.size > max_bytes {
        return Err(VfsError::FileTooLarge {
            size: file.size,
            limit: max_bytes,
        });
    }
    let read_piece = |piece| file.read_piece(reader, &transport, root_key, channel, piece);
    let len = usize::try_from(file.size).map_err(io_error)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(len));
    let mut pieces = stream::iter(file.pieces(0..file.size))
        .map(read_piece)
        .buffered(PARALLEL_BLOCKS);
    while let Some(piece) = pieces.try_next().await? {
        bytes.extend_from_slice(&piece);
    }
    drop(pieces);
    Ok(bytes)
}

/// Potongan isi file yang berada di dalam satu blok.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    extent: usize,
    offset: u64,
    len: usize,
}

/// Letak isi satu file di dalam blob; koneksi SQLite sudah ditutup lagi.
pub(crate) struct StoredFile {
    pub(crate) size: u64,
    extents: Vec<FileExtentRecord>,
    blobs: HashMap<[u8; 32], BlobRecord>,
}

impl StoredFile {
    pub(crate) fn load(db_path: &Path, node_id: &str) -> Result<Self, VfsError> {
        let db = VaultDb::open_existing(db_path).map_err(io_error)?;
        let node = db
            .get_node(node_id)
            .map_err(io_error)?
            .filter(|n| n.kind == NodeKind::File)
            .ok_or_else(|| VfsError::Io("file not found in local database".to_owned()))?;
        if db.awaits_first_upload(node_id).map_err(io_error)? {
            return Err(VfsError::StillUploading);
        }
        let (size, extents) = (
            node.size_bytes,
            db.get_file_extents(node_id).map_err(io_error)?,
        );
        let stored: u64 = extents.iter().map(|extent| extent.length).sum();
        if stored != size {
            return Err(VfsError::Io(format!(
                "file is incomplete: {stored} of {size} bytes"
            )));
        }
        let mut blobs = HashMap::new();
        for extent in &extents {
            if let Some(blob) = db.get_blob(&extent.blob_id).map_err(io_error)? {
                blobs.insert(extent.blob_id, blob);
            }
        }
        Ok(Self {
            size,
            extents,
            blobs,
        })
    }

    /// Memotong `range` tepat di batas blok, agar tidak ada blok yang diunduh dua kali.
    pub(crate) fn pieces(&self, range: Range<u64>) -> Vec<Piece> {
        let block = PLAINTEXT_BLOCK_SIZE as u64;
        let mut pieces = Vec::new();
        let mut start = 0;
        for (index, extent) in self.extents.iter().enumerate() {
            let mut offset = range.start.saturating_sub(start);
            let end = extent.length.min(range.end.saturating_sub(start));
            while offset < end {
                let in_block = (extent.blob_offset + offset) % block;
                let len = (end - offset).min(block - in_block);
                pieces.push(Piece {
                    extent: index,
                    offset,
                    len: len as usize,
                });
                offset += len;
            }
            start += extent.length;
        }
        pieces
    }

    /// Nomor blok tempat `piece` berada di dalam blob-nya.
    pub(crate) fn block_index(&self, piece: Piece) -> u64 {
        (self.extents[piece.extent].blob_offset + piece.offset) / PLAINTEXT_BLOCK_SIZE as u64
    }

    /// Membaca satu potongan; batas laju Telegram yang singkat ditunggu.
    pub(crate) async fn read_piece(
        &self,
        reader: &Arc<CachedBlockReader>,
        transport: &Arc<dyn BlobTransport>,
        root_key: &RootKey,
        channel: &TelegramChannelInfo,
        piece: Piece,
    ) -> Result<Zeroizing<Vec<u8>>, VfsError> {
        let extents = &self.extents[piece.extent..=piece.extent];
        let get_blob = |id: &[u8; 32]| Ok(self.blobs.get(id).cloned());
        let (offset, len) = (piece.offset, piece.len);
        let mut retries = 0;
        loop {
            let tp = Arc::clone(transport);
            let read = reader.read_range(
                extents, get_blob, tp, root_key, channel, offset, len, None, None,
            );
            match read.await {
                Err(VfsError::FloodWait { seconds })
                    if seconds <= MAX_FLOOD_WAIT_SECS && retries < MAX_FLOOD_RETRIES =>
                {
                    retries += 1;
                    tokio::time::sleep(Duration::from_secs(seconds + 1)).await;
                }
                result => return result.map(Zeroizing::new),
            }
        }
    }
}

/// Menjalankan [`read_node_bytes_limited`] di runtime engine dengan sesi vault yang
/// aktif. Membuang future yang dikembalikan menghentikan unduhan.
pub fn read_vault_file(
    handle: &VaultReadHandle,
    reader: Arc<CachedBlockReader>,
    node_id: String,
    max_bytes: u64,
) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, VfsError>> + use<> {
    let (mut tx, rx) = oneshot::channel();
    let vault = handle.clone();
    handle.rt_handle().spawn(async move {
        let read = async {
            let session = vault.session().ok_or(VfsError::VaultNotReady)?;
            let channel = session.channel.ok_or(VfsError::VaultNotReady)?;
            let (db_path, key, tp) = (vault.db_path(), &session.root_key, session.transport);
            read_node_bytes_limited(&reader, db_path, key, &channel, tp, &node_id, max_bytes).await
        };
        tokio::select! {
            () = tx.closed() => {}
            result = read => { let _ = tx.send(result); }
        }
    });
    async move { rx.await.unwrap_or(Err(VfsError::VaultNotReady)) }
}

pub(crate) fn io_error(err: impl std::fmt::Display) -> VfsError {
    VfsError::Io(err.to_string())
}

#[cfg(test)]
#[path = "tests/read_file.rs"]
mod tests;
