//! Engine **Packfile** untuk menggabungkan banyak file kecil (`≤ 32 MiB`,
//! terutama ribuan foto) menjadi 1 blob terenkripsi `NDKB` v1 (target `256 MiB`)
//! sehingga menghindari lonjakan pesan terpisah dan `FLOOD_WAIT` di Telegram.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::crypto::{
    BLOB_ID_LEN, NONCE_PREFIX_LEN, PLAINTEXT_BLOCK_SIZE, POLY1305_TAG_SIZE, RootKey,
    block_count_for_plaintext, derive_blob_dek, encrypt_block,
};
use crate::db::{BlobRecord, FileExtentRecord, NodeRecord, VaultDb};
use crate::storage::StorageError;
use crate::telegram::{BlobTransport, TelegramChannelInfo};
use crate::thumbnail::maybe_generate_and_store_thumbnail;

/// File berukuran `≤ 32 MiB` digabungkan ke packfile; di atas itu memakai blob mandiri.
pub const PACKFILE_FILE_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;
/// Ukuran target default 1 container packfile (256 MiB plaintext).
pub const DEFAULT_PACKFILE_TARGET_BYTES: u64 = 256 * 1024 * 1024;

/// Deskripsi satu file masukan untuk batch packfile.
#[derive(Debug, Clone)]
pub struct PackfileInput {
    pub local_path: PathBuf,
    pub parent_id: Option<String>,
    pub file_name: String,
    pub mime_type: Option<String>,
}

/// Ringkasan hasil unggahan satu atau lebih packfile.
#[derive(Debug, Clone)]
pub struct PackfileUploadOutcome {
    pub nodes: Vec<NodeRecord>,
    pub deduplicated_count: usize,
    pub blobs_uploaded: usize,
    pub packed_file_count: usize,
}

struct PreparedEntry {
    input: PackfileInput,
    blake3_hash: [u8; 32],
    plain_size: u64,
}

/// Mengunggah sekumpulan file kecil secara berurutan ke dalam container
/// packfile terenkripsi `NDKB` v1 (ukuran tiap batch ≤ `target_pack_bytes`).
///
/// File yang hash BLAKE3-nya sudah aktif di `db` otomatis dideduplikasi tanpa
/// diunggah ulang.
#[allow(clippy::too_many_arguments)]
pub async fn upload_packfile_batch<F>(
    db: &mut VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    inputs: &[PackfileInput],
    target_pack_bytes: u64,
    now: i64,
    mut on_progress: F,
) -> Result<PackfileUploadOutcome, StorageError>
where
    F: FnMut(u64),
{
    let mut nodes = Vec::new();
    let mut deduplicated_count = 0usize;
    let mut blobs_uploaded = 0usize;
    let mut packed_file_count = 0usize;
    let mut to_pack: Vec<PreparedEntry> = Vec::new();
    let mut bytes_done = 0u64;

    for input in inputs {
        let (blake3_hash, plain_size) = hash_file_blake3(&input.local_path)?;
        if let Some(existing) = db.find_active_file_by_hash(&blake3_hash)? {
            let node = db.deduplicate_file(
                input.parent_id.as_deref(),
                &input.file_name,
                &existing.id,
                now,
            )?;
            maybe_generate_and_store_thumbnail(
                db,
                root_key,
                &node.id,
                &input.local_path,
                input.mime_type.as_deref(),
                now,
            );
            nodes.push(node);
            deduplicated_count += 1;
            bytes_done = bytes_done.saturating_add(plain_size);
            on_progress(bytes_done);
            continue;
        }
        to_pack.push(PreparedEntry {
            input: input.clone(),
            blake3_hash,
            plain_size,
        });
    }

    let max_pack = target_pack_bytes.max(1);
    let mut idx = 0usize;
    while idx < to_pack.len() {
        let mut batch_end = idx;
        let mut batch_bytes = 0u64;
        while batch_end < to_pack.len() {
            let entry_len = to_pack[batch_end].plain_size;
            if batch_end > idx && batch_bytes.saturating_add(entry_len) > max_pack {
                break;
            }
            batch_bytes = batch_bytes.saturating_add(entry_len);
            batch_end += 1;
        }

        let batch = &to_pack[idx..batch_end];
        let mut combined = Vec::with_capacity(batch_bytes as usize);
        let mut offsets: Vec<(u64, u64)> = Vec::with_capacity(batch.len());
        let mut cursor = 0u64;
        for entry in batch {
            let mut file = File::open(&entry.input.local_path)?;
            let start = combined.len();
            file.read_to_end(&mut combined)?;
            let actual_len = (combined.len() - start) as u64;
            offsets.push((cursor, actual_len));
            cursor = cursor.saturating_add(actual_len);
        }

        let mut blob_id = [0u8; BLOB_ID_LEN];
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        rand::fill(&mut blob_id);
        rand::fill(&mut nonce_prefix);

        let dek = derive_blob_dek(root_key, &blob_id);
        let total_plain = combined.len() as u64;
        let total_blocks = block_count_for_plaintext(total_plain);
        let mut ciphertext =
            Vec::with_capacity(combined.len() + (total_blocks as usize) * POLY1305_TAG_SIZE);

        if combined.is_empty() {
            let block = encrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &[])?;
            ciphertext.extend_from_slice(&block);
        } else {
            for (b_idx, chunk) in combined.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
                let block_index = b_idx as u64;
                let is_final = block_index + 1 == total_blocks;
                let block =
                    encrypt_block(&dek, &blob_id, &nonce_prefix, block_index, is_final, chunk)?;
                ciphertext.extend_from_slice(&block);
            }
        }

        let filename = format!("{}.ndpk", blake3::hash(&blob_id).to_hex());
        let uploaded = transport
            .upload_encrypted_blob(channel, &filename, &ciphertext)
            .await?;

        let blob = BlobRecord {
            id: blob_id,
            channel_id: uploaded.channel_id,
            message_id: uploaded.message_id,
            nonce_prefix,
            plain_size: total_plain,
            cipher_size: uploaded.cipher_size,
            is_packfile: true,
            created_at: now,
        };
        db.insert_blob(&blob)?;
        blobs_uploaded += 1;

        for (entry, (blob_offset, length)) in batch.iter().zip(offsets.iter().copied()) {
            let node = db.create_file_node(
                entry.input.parent_id.as_deref(),
                &entry.input.file_name,
                length,
                entry.input.mime_type.as_deref(),
                &entry.blake3_hash,
                now,
            )?;
            let extent = FileExtentRecord {
                node_id: node.id.clone(),
                extent_index: 0,
                blob_id,
                blob_offset,
                length,
            };
            db.insert_file_extents(&node.id, &[extent])?;
            maybe_generate_and_store_thumbnail(
                db,
                root_key,
                &node.id,
                &entry.input.local_path,
                entry.input.mime_type.as_deref(),
                now,
            );
            nodes.push(node);
            packed_file_count += 1;
            bytes_done = bytes_done.saturating_add(length);
            on_progress(bytes_done);
        }

        idx = batch_end;
    }

    Ok(PackfileUploadOutcome {
        nodes,
        deduplicated_count,
        blobs_uploaded,
        packed_file_count,
    })
}

fn hash_file_blake3(path: &Path) -> Result<([u8; 32], u64), StorageError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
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
    use crate::storage::{download_file_decrypted, read_file_range};
    use crate::telegram::MockBlobTransport;
    use uuid::Uuid;

    #[tokio::test]
    async fn packs_many_small_files_into_one_blob_and_reads_cross_block_file() {
        let dir = std::env::temp_dir().join(format!("nusadisk-packfile-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut inputs = Vec::new();
        let mut expected_payloads = Vec::new();
        // 12 file x 140 KiB = ~1.64 MiB -> melewati batas blok 1 MiB.
        for i in 0..12u8 {
            let path = dir.join(format!("foto-{i:02}.bin"));
            let data: Vec<u8> = (0..(140 * 1024))
                .map(|j| ((j as u8).wrapping_mul(i.wrapping_add(3))) ^ i)
                .collect();
            std::fs::write(&path, &data).unwrap();
            expected_payloads.push(data);
            inputs.push(PackfileInput {
                local_path: path,
                parent_id: None,
                file_name: format!("foto-{i:02}.bin"),
                mime_type: Some("application/octet-stream".to_owned()),
            });
        }

        let mut db = VaultDb::open_in_memory().unwrap();
        let transport = MockBlobTransport::new();
        let root_key = RootKey::generate();
        let channel = TelegramChannelInfo {
            channel_id: 99,
            access_hash: 1,
            title: "Pack Vault".to_owned(),
        };

        let mut progress_seen = 0u64;
        let outcome = upload_packfile_batch(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &inputs,
            DEFAULT_PACKFILE_TARGET_BYTES,
            1_700_000_000,
            |done| progress_seen = done,
        )
        .await
        .expect("packfile upload ok");

        assert_eq!(outcome.blobs_uploaded, 1);
        assert_eq!(outcome.packed_file_count, 12);
        assert_eq!(outcome.deduplicated_count, 0);
        assert_eq!(progress_seen, 12 * 140 * 1024);

        // File index 7 melintasi batas blok 1 MiB (7 * 140 KiB = 980 KiB .. 1120 KiB).
        let mid_node = &outcome.nodes[7];
        let ext = &db.get_file_extents(&mid_node.id).unwrap()[0];
        let blob = db.get_blob(&ext.blob_id).unwrap().unwrap();
        assert!(blob.is_packfile);

        let restored = dir.join("restored-07.bin");
        download_file_decrypted(
            &db,
            &transport,
            &root_key,
            &channel,
            &mid_node.id,
            &restored,
        )
        .await
        .expect("download mid file ok");
        assert_eq!(std::fs::read(&restored).unwrap(), expected_payloads[7]);

        let slice = read_file_range(
            &db,
            &transport,
            &root_key,
            &channel,
            &mid_node.id,
            40_000,
            32_000,
        )
        .await
        .expect("range read cross-block ok");
        assert_eq!(slice.as_slice(), &expected_payloads[7][40_000..72_000]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
