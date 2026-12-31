//! Unduh file utuh dan baca sebagian isinya.

use std::time::Duration;

use futures_util::{StreamExt as _, TryStreamExt as _, stream};

use crate::crypto::{BlockLocation, decrypt_block, locate_plaintext_offset};

use super::*;

/// Mengunduh seluruh extent `node_id` secara streaming dengan progress callback
/// dan dukungan pembatalan/jeda, tanpa memegang koneksi SQLite melintasi `.await`.
#[allow(clippy::too_many_arguments)]
pub async fn download_file_decrypted_with_progress(
    db_path: &Path,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    node_id: &str,
    dest_path: &Path,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<[u8; 32], StorageError> {
    let (expected_hash, modified_at, extent_blobs) = {
        let db = VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))?;
        let hash = find_node_hash(&db, node_id)?;
        let extents = db.get_file_extents(node_id)?;
        let mut pairs = Vec::with_capacity(extents.len());
        for ext in extents {
            let blob = db
                .get_blob(&ext.blob_id)?
                .ok_or(StorageError::BlobNotFound)?;
            pairs.push((ext, blob));
        }
        (hash, node_modified_at(&db, node_id)?, pairs)
    };

    let tmp_path = part_path(dest_path);
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut out_file = File::create(&tmp_path)?;
    let mut hasher = blake3::Hasher::new();
    let mut written_total = 0u64;

    for (extent, blob) in extent_blobs {
        let dek = derive_blob_dek(root_key, &blob.id);
        let total_blocks = block_count_for_plaintext(blob.plain_size);

        let mut remaining_in_extent = extent.length;
        let mut cursor_in_blob = extent.blob_offset;
        while remaining_in_extent > 0 {
            if should_abort() {
                drop(out_file);
                let _ = fs::remove_file(&tmp_path);
                return Err(StorageError::Telegram(TelegramError::Cancelled));
            }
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
            written_total = written_total.saturating_add(take as u64);
            on_progress(written_total);
        }
    }

    out_file.flush()?;
    restore_file_date(&out_file, modified_at);
    drop(out_file);

    let actual_hash = *hasher.finalize().as_bytes();
    if actual_hash != expected_hash {
        let _ = fs::remove_file(&tmp_path);
        return Err(StorageError::HashMismatch);
    }

    fs::rename(&tmp_path, dest_path)?;
    Ok(actual_hash)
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
    let modified_at = node_modified_at(db, node_id)?;
    let extents = db.get_file_extents(node_id)?;
    let tmp_path = part_path(dest_path);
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
    restore_file_date(&out_file, modified_at);
    drop(out_file);

    let actual_hash = *hasher.finalize().as_bytes();
    if actual_hash != expected_hash {
        let _ = fs::remove_file(&tmp_path);
        return Err(StorageError::HashMismatch);
    }

    fs::rename(&tmp_path, dest_path)?;
    Ok(actual_hash)
}

/// Blok yang diunduh bersamaan saat membaca rentang.
const PARALLEL_BLOCKS: usize = 4;

/// Isi file beserta blob-nya, supaya pembacaan tidak menahan koneksi database.
pub(crate) type FileMap = Vec<(FileExtentRecord, BlobRecord)>;

pub(crate) fn load_file_map(db: &VaultDb, node_id: &str) -> Result<FileMap, StorageError> {
    db.get_file_extents(node_id)?
        .into_iter()
        .map(|extent| {
            let blob = db
                .get_blob(&extent.blob_id)?
                .ok_or(StorageError::BlobNotFound)?;
            Ok((extent, blob))
        })
        .collect()
}

/// Membaca rentang byte `[offset, offset + len)` secara `O(1)` lintas blok dan
/// lintas extent — hanya mengunduh blok `1 MiB` yang bersinggungan.
pub(crate) async fn read_map_range(
    map: &FileMap,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, StorageError> {
    let request_end = offset.saturating_add(len as u64);
    let mut blocks = Vec::new();
    let mut file_cursor: u64 = 0;
    for (extent, blob) in map {
        let ext_start = file_cursor;
        let ext_end = file_cursor.saturating_add(extent.length);
        file_cursor = ext_end;
        let (mut at, end) = (offset.max(ext_start), request_end.min(ext_end));
        while at < end {
            let loc = locate_plaintext_offset(extent.blob_offset + (at - ext_start));
            let take = (PLAINTEXT_BLOCK_SIZE - loc.in_block_offset).min((end - at) as usize);
            blocks.push((blob, loc, take));
            at += take as u64;
        }
    }

    let read = |(blob, loc, take): (&BlobRecord, BlockLocation, usize)| {
        let blob = blob.clone();
        async move {
            let is_final = loc.block_index + 1 == block_count_for_plaintext(blob.plain_size);
            let ct_len = if is_final {
                (blob.cipher_size - loc.ciphertext_offset) as usize
            } else {
                CIPHERTEXT_BLOCK_SIZE
            };
            let ct = transport
                .download_ciphertext_block(channel, blob.message_id, loc.ciphertext_offset, ct_len)
                .await?;
            let pt = decrypt_block(
                &derive_blob_dek(root_key, &blob.id),
                &blob.id,
                &blob.nonce_prefix,
                loc.block_index,
                is_final,
                &ct,
            )?;
            pt.get(loc.in_block_offset..loc.in_block_offset + take)
                .map(<[u8]>::to_vec)
                .ok_or(StorageError::HashMismatch)
        }
    };
    let mut parts = stream::iter(blocks.into_iter().map(read)).buffered(PARALLEL_BLOCKS);
    let mut output = Vec::with_capacity(len);
    while let Some(part) = parts.try_next().await? {
        output.extend_from_slice(&part);
    }
    Ok(output)
}

/// Seperti [`read_map_range`] untuk satu file.
pub async fn read_file_range(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    node_id: &str,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, StorageError> {
    let map = load_file_map(db, node_id)?;
    read_map_range(&map, transport, root_key, channel, offset, len).await
}

/// File sementara di samping `dest_path`. Ekstensi aslinya dipertahankan, karena
/// `foto.jpg` dan `foto.png` bisa diunduh bersamaan.
pub(super) fn part_path(dest_path: &Path) -> PathBuf {
    let mut name = dest_path.as_os_str().to_owned();
    name.push(".nusadisk.part");
    name.into()
}

fn node_modified_at(db: &VaultDb, node_id: &str) -> Result<Option<i64>, StorageError> {
    Ok(db.get_node_any(node_id)?.map(|node| node.modified_at))
}

/// Memasang waktu ubah asli. Tidak semua sistem file mendukungnya, dan isi file yang
/// sudah terunduh tetap sah tanpanya.
fn restore_file_date(file: &File, modified_at: Option<i64>) {
    let time = modified_at
        .and_then(|secs| u64::try_from(secs).ok())
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
    if let Some(time) = time {
        let _ = file.set_modified(time);
    }
}

fn find_node_hash(db: &VaultDb, node_id: &str) -> Result<[u8; 32], StorageError> {
    if db.awaits_first_upload(node_id)? {
        return Err(StorageError::StillUploading);
    }
    db.find_node_blake3_hash(node_id)?
        .ok_or_else(|| StorageError::MissingHash(node_id.to_owned()))
}
