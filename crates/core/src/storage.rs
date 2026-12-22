//! Pipeline upload/download streaming terenkripsi **`NDKB` v1** lengkap dengan
//! deduplikasi BLAKE3, verifikasi integritas end-to-end, dan pembacaan rentang
//! offset `O(1)`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use thiserror::Error;

use crate::crypto::{
    BLOB_ID_LEN, CIPHERTEXT_BLOCK_SIZE, CryptoError, NONCE_PREFIX_LEN, PLAINTEXT_BLOCK_SIZE,
    RootKey, block_count_for_plaintext, decrypt_block, derive_blob_dek, encrypt_block,
    locate_plaintext_offset,
};
use crate::db::{BlobRecord, DbError, FileExtentRecord, NodeRecord, VaultDb};
use crate::telegram::{BlobTransport, TelegramChannelInfo, TelegramError};
use crate::thumbnail::maybe_generate_and_store_thumbnail;

/// Batas default ukuran plaintext per blob (1 GiB, aman di bawah batas 2 GiB
/// akun Telegram gratis).
pub const DEFAULT_MAX_BLOB_PLAIN_SIZE: u64 = 1_024 * 1_024 * 1_024;

/// Error pada pipeline penyimpanan terenkripsi.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("crypto error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("telegram error: {0}")]
    Telegram(#[from] TelegramError),
    #[error("blob not found in database")]
    BlobNotFound,
    #[error("file integrity verification failed (BLAKE3 mismatch)")]
    HashMismatch,
    #[error("node has no stored BLAKE3 hash: {0}")]
    MissingHash(String),
}

/// Ringkasan hasil upload terenkripsi.
#[derive(Debug, Clone)]
pub struct UploadOutcome {
    pub node: NodeRecord,
    pub blake3_hash: [u8; 32],
    pub deduplicated: bool,
    pub blobs_uploaded: usize,
}

/// Mengenkripsi `local_path` dengan format blok seekable `NDKB` v1 lalu
/// mengunggahnya ke `channel` melalui `transport`.
///
/// Jika hash BLAKE3 identik dengan node aktif di `db`, file langsung
/// dideduplikasi tanpa upload ulang.
#[allow(clippy::too_many_arguments)]
pub async fn upload_file_encrypted(
    db: &mut VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    local_path: &Path,
    parent_id: Option<&str>,
    max_blob_plain_size: u64,
    now: i64,
) -> Result<UploadOutcome, StorageError> {
    let file_name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed.bin")
        .to_owned();

    // Pass 1: hitung hash BLAKE3 streaming dan total ukuran file.
    let (blake3_hash, total_size) = hash_file_blake3(local_path)?;

    if let Some(existing) = db.find_active_file_by_hash(&blake3_hash)? {
        let dedup_node = db.deduplicate_file(parent_id, &file_name, &existing.id, now)?;
        return Ok(UploadOutcome {
            node: dedup_node,
            blake3_hash,
            deduplicated: true,
            blobs_uploaded: 0,
        });
    }

    // Bulatkan batas chunk ke kelipatan PLAINTEXT_BLOCK_SIZE agar seek O(1) konsisten.
    let block_pt = PLAINTEXT_BLOCK_SIZE as u64;
    let chunk_limit = (max_blob_plain_size / block_pt).max(1) * block_pt;

    let mut file = File::open(local_path)?;
    let mut pending_blobs: Vec<(BlobRecord, FileExtentRecord)> = Vec::new();
    let mut extent_index: u32 = 0;

    if total_size == 0 {
        let (blob, ext) =
            encrypt_and_upload_blob(transport, root_key, channel, &[], extent_index, now).await?;
        pending_blobs.push((blob, ext));
    } else {
        let mut remaining = total_size;
        let mut buffer = vec![0u8; chunk_limit.min(total_size) as usize];
        while remaining > 0 {
            let take = remaining.min(chunk_limit) as usize;
            let slice = &mut buffer[..take];
            file.read_exact(slice)?;
            let (blob, ext) =
                encrypt_and_upload_blob(transport, root_key, channel, slice, extent_index, now)
                    .await?;
            pending_blobs.push((blob, ext));
            remaining -= take as u64;
            extent_index += 1;
        }
    }

    let mime_type = mime_guess::from_path(local_path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();

    let node = db.create_file_node(
        parent_id,
        &file_name,
        total_size,
        Some(&mime_type),
        &blake3_hash,
        now,
    )?;

    let mut extents = Vec::with_capacity(pending_blobs.len());
    for (blob, mut ext) in pending_blobs {
        db.insert_blob(&blob)?;
        ext.node_id = node.id.clone();
        extents.push(ext);
    }
    db.insert_file_extents(&node.id, &extents)?;
    maybe_generate_and_store_thumbnail(db, root_key, &node.id, local_path, Some(&mime_type), now);

    Ok(UploadOutcome {
        node,
        blake3_hash,
        deduplicated: false,
        blobs_uploaded: extents.len(),
    })
}

async fn encrypt_and_upload_blob(
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    plaintext: &[u8],
    extent_index: u32,
    now: i64,
) -> Result<(BlobRecord, FileExtentRecord), StorageError> {
    let mut blob_id = [0u8; BLOB_ID_LEN];
    let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
    rand::fill(&mut blob_id);
    rand::fill(&mut nonce_prefix);

    let dek = derive_blob_dek(root_key, &blob_id);
    let plain_size = plaintext.len() as u64;
    let total_blocks = block_count_for_plaintext(plain_size);
    let mut ciphertext = Vec::with_capacity(
        plaintext.len() + (total_blocks as usize) * crate::crypto::POLY1305_TAG_SIZE,
    );

    if plaintext.is_empty() {
        let block = encrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &[])?;
        ciphertext.extend_from_slice(&block);
    } else {
        for (idx, chunk) in plaintext.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
            let block_index = idx as u64;
            let is_final = block_index + 1 == total_blocks;
            let block = encrypt_block(&dek, &blob_id, &nonce_prefix, block_index, is_final, chunk)?;
            ciphertext.extend_from_slice(&block);
        }
    }

    let filename = format!("{}.ndkb", blake3::hash(&blob_id).to_hex());
    let uploaded = transport
        .upload_encrypted_blob(channel, &filename, &ciphertext)
        .await?;

    let blob = BlobRecord {
        id: blob_id,
        channel_id: uploaded.channel_id,
        message_id: uploaded.message_id,
        nonce_prefix,
        plain_size,
        cipher_size: uploaded.cipher_size,
        is_packfile: false,
        created_at: now,
    };
    let extent = FileExtentRecord {
        node_id: String::new(),
        extent_index,
        blob_id,
        blob_offset: 0,
        length: plain_size,
    };
    Ok((blob, extent))
}

/// Mengunduh seluruh extent `node_id`, mendekripsi tiap blok `NDKB` v1, dan
/// memverifikasi kecocokan hash **BLAKE3** terhadap metadata SQLite.
pub async fn download_file_decrypted(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    node_id: &str,
    dest_path: &Path,
) -> Result<[u8; 32], StorageError> {
    let expected_hash = find_node_hash(db, node_id)?;
    let extents = db.get_file_extents(node_id)?;
    let tmp_path = dest_path.with_extension("nusadisk.part");
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut out_file = File::create(&tmp_path)?;
    let mut hasher = blake3::Hasher::new();

    for extent in extents {
        let blob = db
            .get_blob(&extent.blob_id)?
            .ok_or(StorageError::BlobNotFound)?;
        let dek = derive_blob_dek(root_key, &blob.id);
        let total_blocks = block_count_for_plaintext(blob.plain_size);

        let mut remaining_in_extent = extent.length;
        let mut cursor_in_blob = extent.blob_offset;
        while remaining_in_extent > 0 {
            let loc = locate_plaintext_offset(cursor_in_blob);
            let is_final = loc.block_index + 1 == total_blocks;
            let ct_len = if is_final {
                (blob.cipher_size - loc.ciphertext_offset) as usize
            } else {
                CIPHERTEXT_BLOCK_SIZE
            };
            let ct = transport
                .download_ciphertext_block(channel, blob.message_id, loc.ciphertext_offset, ct_len)
                .await?;
            let pt = decrypt_block(
                &dek,
                &blob.id,
                &blob.nonce_prefix,
                loc.block_index,
                is_final,
                &ct,
            )?;
            let avail = pt.len() - loc.in_block_offset;
            let take = avail.min(remaining_in_extent as usize);
            let slice = &pt[loc.in_block_offset..loc.in_block_offset + take];
            out_file.write_all(slice)?;
            hasher.update(slice);
            cursor_in_blob += take as u64;
            remaining_in_extent -= take as u64;
        }
    }

    out_file.flush()?;
    drop(out_file);

    let actual_hash = *hasher.finalize().as_bytes();
    if actual_hash != expected_hash {
        let _ = fs::remove_file(&tmp_path);
        return Err(StorageError::HashMismatch);
    }

    fs::rename(&tmp_path, dest_path)?;
    Ok(actual_hash)
}

/// Membaca rentang byte `[offset, offset + len)` secara `O(1)` lintas blok dan
/// lintas extent — hanya mengunduh blok `1 MiB` yang bersinggungan.
pub async fn read_file_range(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    node_id: &str,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, StorageError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let extents = db.get_file_extents(node_id)?;
    let mut output = Vec::with_capacity(len);
    let request_end = offset.saturating_add(len as u64);
    let mut file_cursor: u64 = 0;

    for extent in extents {
        let ext_start = file_cursor;
        let ext_end = file_cursor.saturating_add(extent.length);
        file_cursor = ext_end;

        if ext_end <= offset || ext_start >= request_end {
            continue;
        }

        let blob = db
            .get_blob(&extent.blob_id)?
            .ok_or(StorageError::BlobNotFound)?;
        let dek = derive_blob_dek(root_key, &blob.id);
        let total_blocks = block_count_for_plaintext(blob.plain_size);

        let local_start = offset.saturating_sub(ext_start);
        let local_end = request_end.min(ext_end).saturating_sub(ext_start);
        let mut cursor_in_blob = extent.blob_offset + local_start;
        let mut remaining = (local_end - local_start) as usize;

        while remaining > 0 {
            let loc = locate_plaintext_offset(cursor_in_blob);
            let is_final = loc.block_index + 1 == total_blocks;
            let ct_len = if is_final {
                (blob.cipher_size - loc.ciphertext_offset) as usize
            } else {
                CIPHERTEXT_BLOCK_SIZE
            };
            let ct = transport
                .download_ciphertext_block(channel, blob.message_id, loc.ciphertext_offset, ct_len)
                .await?;
            let pt = decrypt_block(
                &dek,
                &blob.id,
                &blob.nonce_prefix,
                loc.block_index,
                is_final,
                &ct,
            )?;
            let avail = pt.len() - loc.in_block_offset;
            let take = avail.min(remaining);
            output.extend_from_slice(&pt[loc.in_block_offset..loc.in_block_offset + take]);
            cursor_in_blob += take as u64;
            remaining -= take;
        }
    }

    Ok(output)
}

fn find_node_hash(db: &VaultDb, node_id: &str) -> Result<[u8; 32], StorageError> {
    // Gunakan helper publik lewat list_children / lookup langsung — tambahkan fallback bila perlu.
    db.find_node_blake3_hash(node_id)?
        .ok_or_else(|| StorageError::MissingHash(node_id.to_owned()))
}

fn hash_file_blake3(path: &Path) -> Result<([u8; 32], u64), StorageError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((*hasher.finalize().as_bytes(), total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::MockBlobTransport;
    use uuid::Uuid;

    fn test_channel() -> TelegramChannelInfo {
        TelegramChannelInfo {
            channel_id: 1_234_567_890,
            access_hash: 42,
            title: "Test Vault".to_owned(),
        }
    }

    #[tokio::test]
    async fn upload_download_dedup_and_o1_range_read() {
        let dir = std::env::temp_dir().join(format!("nusadisk-storage-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("big-sample.bin");
        let dst_path = dir.join("restored.bin");

        // > 2.5 MiB sehingga mencakup multi-blok dan multi-extent.
        let total_len = PLAINTEXT_BLOCK_SIZE * 2 + 520 * 1024;
        let payload: Vec<u8> = (0..total_len).map(|i| ((i * 31) % 256) as u8).collect();
        fs::write(&src_path, &payload).unwrap();

        let mut db = VaultDb::open_in_memory().unwrap();
        let transport = MockBlobTransport::new();
        let root_key = RootKey::generate();
        let channel = test_channel();

        // Paksa pecah per 2 blok plaintext -> 2 extent (2 blob terpisah).
        let max_blob = (PLAINTEXT_BLOCK_SIZE as u64) * 2;
        let outcome = upload_file_encrypted(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &src_path,
            None,
            max_blob,
            1_700_000_000,
        )
        .await
        .expect("upload ok");
        assert!(!outcome.deduplicated);
        assert_eq!(outcome.blobs_uploaded, 2);

        // Unduh kembali (plus injeksi FILE_REFERENCE_EXPIRED sekali).
        transport.fail_next_download_with_expired_ref();
        let restored_hash = download_file_decrypted(
            &db,
            &transport,
            &root_key,
            &channel,
            &outcome.node.id,
            &dst_path,
        )
        .await
        .expect("download ok");
        assert_eq!(restored_hash, outcome.blake3_hash);
        assert_eq!(fs::read(&dst_path).unwrap(), payload);

        // Seek O(1) tepat di tengah blok ke-2 -> hanya 1 panggilan download.
        transport.reset_download_call_count();
        let seek_offset = PLAINTEXT_BLOCK_SIZE as u64 + 1234;
        let seek_len = 4096;
        let slice = read_file_range(
            &db,
            &transport,
            &root_key,
            &channel,
            &outcome.node.id,
            seek_offset,
            seek_len,
        )
        .await
        .expect("range read ok");
        assert_eq!(transport.download_call_count(), 1);
        assert_eq!(
            slice.as_slice(),
            &payload[seek_offset as usize..seek_offset as usize + seek_len]
        );

        // Upload kedua dengan isi identik -> terdeduplikasi tanpa upload blob baru.
        let outcome2 = upload_file_encrypted(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &src_path,
            None,
            max_blob,
            1_700_000_010,
        )
        .await
        .expect("dedup upload ok");
        assert!(outcome2.deduplicated);
        assert_eq!(outcome2.blobs_uploaded, 0);
        let extents = db.get_file_extents(&outcome.node.id).unwrap();
        assert_eq!(db.blob_ref_count(&extents[0].blob_id).unwrap(), 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
