//! Membaca seluruh isi satu file vault ke RAM untuk pratinjau di dalam aplikasi.
//! Tidak bergantung pada virtual drive dan tidak pernah menulis plaintext ke disk.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use nusadisk_core::VaultReadHandle;
use nusadisk_core::crypto::RootKey;
use nusadisk_core::db::{NodeKind, VaultDb};
use nusadisk_core::telegram::{BlobTransport, TelegramChannelInfo};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{CachedBlockReader, VfsError};

/// Mengembalikan seluruh isi file `node_id` yang sudah didekripsi. File yang lebih
/// besar dari `max_bytes` ditolak sebelum ada blok yang diunduh.
///
/// ponytail: blok diunduh berurutan; unduh paralel bila pratinjau file besar
/// terasa lambat.
pub async fn read_node_bytes_limited(
    reader: &Arc<CachedBlockReader>,
    db_path: &Path,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    transport: Arc<dyn BlobTransport>,
    node_id: &str,
    max_bytes: u64,
) -> Result<Zeroizing<Vec<u8>>, VfsError> {
    // Koneksi SQLite ditutup sebelum `await` pertama agar future ini `Send`.
    let (size, extents, blobs) = {
        let db = VaultDb::open_existing(db_path).map_err(io_error)?;
        let node = db
            .get_node(node_id)
            .map_err(io_error)?
            .filter(|n| n.kind == NodeKind::File)
            .ok_or_else(|| VfsError::Io("file not found in local database".to_owned()))?;
        if node.size_bytes > max_bytes {
            return Err(VfsError::FileTooLarge {
                size: node.size_bytes,
                limit: max_bytes,
            });
        }
        let extents = db.get_file_extents(node_id).map_err(io_error)?;
        let mut blobs = HashMap::new();
        for extent in &extents {
            if let Some(blob) = db.get_blob(&extent.blob_id).map_err(io_error)? {
                blobs.insert(extent.blob_id, blob);
            }
        }
        (node.size_bytes, extents, blobs)
    };

    let len = usize::try_from(size).map_err(io_error)?;
    let get_blob = |id: &[u8; 32]| Ok(blobs.get(id).cloned());
    let bytes = reader
        .read_range(
            &extents, get_blob, transport, root_key, channel, 0, len, None, None,
        )
        .await
        .map(Zeroizing::new)
        .map_err(VfsError::Io)?;
    if bytes.len() != len {
        return Err(VfsError::Io(format!(
            "file is incomplete: {} of {len} bytes",
            bytes.len()
        )));
    }
    Ok(bytes)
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

fn io_error(err: impl std::fmt::Display) -> VfsError {
    VfsError::Io(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nusadisk_core::crypto::{PLAINTEXT_BLOCK_SIZE, derive_blob_dek, encrypt_block};
    use nusadisk_core::db::{BlobRecord, FileExtentRecord};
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
}
