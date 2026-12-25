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
mod tests {
    use super::*;
    use nusadisk_core::crypto::{derive_blob_dek, encrypt_block};
    use nusadisk_core::telegram::MockBlobTransport;
    use uuid::Uuid;

    #[tokio::test]
    async fn reads_a_whole_file_into_memory_only_within_the_limit() {
        let dir = std::env::temp_dir().join(format!("nusadisk-read-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let reader = Arc::new(CachedBlockReader::new(dir.join("cache"), 16 * 1024 * 1024));
        let transport = Arc::new(MockBlobTransport::new());
        let root_key = RootKey::generate();
        let channel = TelegramChannelInfo {
            channel_id: 42,
            access_hash: 1,
            title: "Vault".to_owned(),
        };

        // File dua blok yang disimpan sebagai dua extent dari dua blob berbeda.
        let payload: Vec<u8> = (0..PLAINTEXT_BLOCK_SIZE + 700)
            .map(|i| ((i * 13) % 251) as u8)
            .collect();
        let mut db = VaultDb::open(&db_path).unwrap();
        let size = payload.len() as u64;
        let node = db
            .create_file_node(None, "foto.jpg", size, None, &[0; 32], 1)
            .unwrap();
        let empty = db
            .create_file_node(None, "kosong.txt", 0, None, &[0; 32], 1)
            .unwrap();
        let folder = db.create_folder(None, "folder", 1).unwrap();
        let mut extents = Vec::new();
        for (index, part) in payload.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
            let blob_id = [index as u8 + 1; 32];
            let nonce_prefix = [6u8; 16];
            let dek = derive_blob_dek(&root_key, &blob_id);
            let ct = encrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, part).unwrap();
            db.insert_blob(&BlobRecord {
                id: blob_id,
                channel_id: 42,
                message_id: index as i64 + 7,
                nonce_prefix,
                plain_size: part.len() as u64,
                cipher_size: ct.len() as u64,
                is_packfile: false,
                created_at: 1,
            })
            .unwrap();
            transport.seed_blob(42, index as i64 + 7, ct);
            extents.push(FileExtentRecord {
                node_id: node.id.clone(),
                extent_index: index as u32,
                blob_id,
                blob_offset: 0,
                length: part.len() as u64,
            });
        }
        db.insert_file_extents(&node.id, &extents).unwrap();
        drop(db);

        let read = async |id: &str, max_bytes| {
            let tp = transport.clone();
            read_node_bytes_limited(&reader, &db_path, &root_key, &channel, tp, id, max_bytes).await
        };

        // Di atas batas: ditolak sebelum satu blok pun diunduh.
        assert_eq!(
            read(&node.id, size - 1).await,
            Err(VfsError::FileTooLarge {
                size,
                limit: size - 1
            })
        );
        assert_eq!(transport.download_call_count(), 0);

        assert_eq!(*read(&node.id, size).await.unwrap(), payload);
        assert_eq!(transport.download_call_count(), 2);
        assert!(read(&empty.id, 10).await.unwrap().is_empty());
        assert!(read(&folder.id, 10).await.is_err());
        assert!(read("tidak-ada", 10).await.is_err());

        // Isi yang tidak lengkap di database tidak boleh tampil sebagai file utuh.
        let db = VaultDb::open(&db_path).unwrap();
        let broken = db
            .create_file_node(None, "rusak.txt", 5, None, &[0; 32], 1)
            .unwrap();
        drop(db);
        assert!(read(&broken.id, 10).await.is_err());

        // Tidak ada plaintext di folder mana pun, termasuk cache.
        let mut dirs = vec![dir.clone()];
        while let Some(current) = dirs.pop() {
            for entry in std::fs::read_dir(current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    assert!(!bytes.windows(64).any(|w| w == &payload[..64]), "{path:?}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Blok diunduh beberapa sekaligus, tetap berurutan, masing-masing sekali saja,
    /// dan menunggu saat Telegram membatasi laju unduhan.
    #[tokio::test(start_paused = true)]
    async fn downloads_blocks_in_parallel_and_waits_out_flood_limits() {
        const BLOCKS: usize = 6;
        let dir = std::env::temp_dir().join(format!("nusadisk-read-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let transport = Arc::new(MockBlobTransport::new());
        let root_key = RootKey::generate();
        let channel = TelegramChannelInfo {
            channel_id: 42,
            access_hash: 1,
            title: "Vault".to_owned(),
        };

        // File berada di tengah packfile, jadi awalnya tidak sejajar dengan batas blok.
        let pack: Vec<u8> = (0..(BLOCKS - 1) * PLAINTEXT_BLOCK_SIZE + 5000)
            .map(|i| (i / 1000 % 251) as u8)
            .collect();
        let (start, end) = (700, pack.len() - 300);
        let (blob_id, nonce_prefix) = ([3u8; 32], [6u8; 16]);
        let dek = derive_blob_dek(&root_key, &blob_id);
        let ciphertext: Vec<u8> = pack
            .chunks(PLAINTEXT_BLOCK_SIZE)
            .enumerate()
            .flat_map(|(i, part)| {
                let last = i + 1 == BLOCKS;
                encrypt_block(&dek, &blob_id, &nonce_prefix, i as u64, last, part).unwrap()
            })
            .collect();
        let size = (end - start) as u64;
        let mut db = VaultDb::open(&db_path).unwrap();
        let node = db
            .create_file_node(None, "foto.jpg", size, None, &[0; 32], 1)
            .unwrap();
        db.insert_blob(&BlobRecord {
            id: blob_id,
            channel_id: 42,
            message_id: 7,
            nonce_prefix,
            plain_size: pack.len() as u64,
            cipher_size: ciphertext.len() as u64,
            is_packfile: true,
            created_at: 1,
        })
        .unwrap();
        db.insert_file_extents(
            &node.id,
            &[FileExtentRecord {
                node_id: node.id.clone(),
                extent_index: 0,
                blob_id,
                blob_offset: start as u64,
                length: size,
            }],
        )
        .unwrap();
        drop(db);
        transport.seed_blob(42, 7, ciphertext);

        let read = async |cache: &str| {
            let reader = Arc::new(CachedBlockReader::new(dir.join(cache), 16 * 1024 * 1024));
            let started = tokio::time::Instant::now();
            let (tp, id) = (transport.clone(), &node.id);
            let bytes =
                read_node_bytes_limited(&reader, &db_path, &root_key, &channel, tp, id, size).await;
            (bytes, started.elapsed().as_secs())
        };

        // Blok pertama paling lambat: empat blok berjalan bersama selama 3 detik,
        // dua sisanya menyusul 1 detik. Satu per satu butuh 8 detik.
        transport.delay_next_downloads([3, 1, 1, 1, 1, 1].map(Duration::from_secs));
        let (bytes, seconds) = read("a").await;
        assert!(*bytes.unwrap() == pack[start..end]);
        assert_eq!(seconds, 4);
        assert_eq!(transport.download_call_count(), BLOCKS);

        // Batas laju yang singkat ditunggu, hanya blok itu yang diulang.
        transport.reset_download_call_count();
        transport.fail_next_download_with_flood_wait(5);
        let (bytes, seconds) = read("b").await;
        assert!(*bytes.unwrap() == pack[start..end]);
        assert!((5..=7).contains(&seconds), "{seconds}");
        assert_eq!(transport.download_call_count(), BLOCKS + 1);

        // Batas laju yang panjang langsung dilaporkan.
        transport.fail_next_download_with_flood_wait(600);
        let (bytes, seconds) = read("c").await;
        assert!(bytes.unwrap_err().to_string().contains("600s"));
        assert_eq!(seconds, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
