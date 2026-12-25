//! Engine **Packfile** untuk menggabungkan banyak file kecil (`≤ 32 MiB`,
//! terutama ribuan foto) menjadi 1 blob terenkripsi `NDKB` v1 (target `256 MiB`)
//! sehingga menghindari lonjakan pesan terpisah dan `FLOOD_WAIT` di Telegram.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::crypto::{
    BLOB_ID_LEN, CIPHERTEXT_BLOCK_SIZE, NONCE_PREFIX_LEN, PLAINTEXT_BLOCK_SIZE, RootKey,
    block_count_for_plaintext, derive_blob_dek, encrypt_block,
};
use crate::db::{BlobRecord, FileExtentRecord, NodeRecord, StagedContent, VaultDb};
use crate::staging::{StagedFile, Staging, fetch_base, finish_staged};
use crate::storage::{ReadSeek, StorageError, ciphertext_size_for_plaintext};
use crate::telegram::{BlobTransport, CiphertextPartSource, TelegramChannelInfo, TelegramError};
use crate::thumbnail::maybe_generate_and_store_thumbnail;

/// File berukuran `≤ 32 MiB` digabungkan ke packfile; di atas itu memakai blob mandiri.
pub const PACKFILE_FILE_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;
/// Ukuran target default 1 container packfile (256 MiB plaintext).
pub const DEFAULT_PACKFILE_TARGET_BYTES: u64 = 256 * 1024 * 1024;

/// Deskripsi satu file masukan untuk batch packfile.
#[derive(Clone)]
pub struct PackfileInput {
    pub local_path: PathBuf,
    /// File dari penampungan drive virtual; `local_path` diabaikan dan node yang
    /// sudah ada diselesaikan, bukan dibuat baru.
    pub staged: Option<Arc<StagedFile>>,
    pub parent_id: Option<String>,
    pub file_name: String,
    pub mime_type: Option<String>,
}

impl PackfileInput {
    fn open(&self) -> std::io::Result<Box<dyn ReadSeek>> {
        Ok(match &self.staged {
            Some(file) => Box::new(file.reader()),
            None => Box::new(File::open(&self.local_path)?),
        })
    }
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

/// Sumber ciphertext `NDKB` v1 streaming lintas banyak file kecil (packfile)
/// berbasis seek `O(log N)` + cache 1 blok `1 MiB`, sehingga hemat RAM (< 4 MiB)
/// dan langsung kompatibel dengan multi-koneksi `upload_encrypted_stream`.
pub struct PackfilePartSource {
    entries: Vec<(PackfileInput, u64, u64)>,
    total_plain: u64,
    dek: [u8; 32],
    blob_id: [u8; BLOB_ID_LEN],
    nonce_prefix: [u8; NONCE_PREFIX_LEN],
    total_blocks: u64,
    cached_block: Option<(u64, Vec<u8>)>,
}

impl PackfilePartSource {
    pub fn new(
        entries: Vec<(PackfileInput, u64, u64)>,
        total_plain: u64,
        dek: [u8; 32],
        blob_id: [u8; BLOB_ID_LEN],
        nonce_prefix: [u8; NONCE_PREFIX_LEN],
    ) -> Self {
        let total_blocks = block_count_for_plaintext(total_plain);
        Self {
            entries,
            total_plain,
            dek,
            blob_id,
            nonce_prefix,
            total_blocks,
            cached_block: None,
        }
    }

    fn load_block(&mut self, block_index: u64) -> std::io::Result<&[u8]> {
        if self
            .cached_block
            .as_ref()
            .is_some_and(|(idx, _)| *idx == block_index)
        {
            return Ok(self
                .cached_block
                .as_ref()
                .map(|(_, bytes)| bytes.as_slice())
                .unwrap_or(&[]));
        }
        if block_index >= self.total_blocks {
            return Ok(&[]);
        }
        let is_final = block_index + 1 == self.total_blocks;
        let pt_buf = if self.total_plain == 0 {
            Vec::new()
        } else {
            let block_pt_start = block_index.saturating_mul(PLAINTEXT_BLOCK_SIZE as u64);
            let want = self
                .total_plain
                .saturating_sub(block_pt_start)
                .min(PLAINTEXT_BLOCK_SIZE as u64) as usize;
            let mut buf = vec![0u8; want];
            let mut filled = 0usize;
            let mut entry_idx = self
                .entries
                .partition_point(|(_, start, len)| start.saturating_add(*len) <= block_pt_start);

            while filled < want && entry_idx < self.entries.len() {
                let (ref input, start, len) = self.entries[entry_idx];
                let cursor = block_pt_start.saturating_add(filled as u64);
                let in_file_offset = cursor.saturating_sub(start);
                let avail_in_file = len.saturating_sub(in_file_offset);
                if avail_in_file == 0 {
                    entry_idx += 1;
                    continue;
                }
                let to_read = (want - filled).min(avail_in_file as usize);
                let mut file = input.open()?;
                if in_file_offset > 0 {
                    file.seek(SeekFrom::Start(in_file_offset))?;
                }
                let mut read_this_file = 0usize;
                while read_this_file < to_read {
                    match file.read(&mut buf[filled + read_this_file..filled + to_read]) {
                        Ok(0) => {
                            return Err(std::io::Error::new(
                                ErrorKind::UnexpectedEof,
                                "packfile source file truncated",
                            ));
                        }
                        Ok(n) => read_this_file += n,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => return Err(err),
                    }
                }
                filled += read_this_file;
                entry_idx += 1;
            }
            if filled < want {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "packfile source file truncated",
                ));
            }
            buf
        };

        let ct = encrypt_block(
            &self.dek,
            &self.blob_id,
            &self.nonce_prefix,
            block_index,
            is_final,
            &pt_buf,
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;
        self.cached_block = Some((block_index, ct));
        Ok(self
            .cached_block
            .as_ref()
            .map(|(_, bytes)| bytes.as_slice())
            .unwrap_or(&[]))
    }
}

impl CiphertextPartSource for PackfilePartSource {
    fn read_part(&mut self, part_index: i32, part_size: usize) -> std::io::Result<Vec<u8>> {
        if part_index < 0 || part_size == 0 {
            return Ok(Vec::new());
        }
        let parts_per_block = CIPHERTEXT_BLOCK_SIZE / part_size;
        let block_index = if parts_per_block > 0 {
            (part_index as u64) / (parts_per_block as u64)
        } else {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "invalid upload part size",
            ));
        };
        let half_offset = ((part_index as usize) % parts_per_block) * part_size;
        let ct = self.load_block(block_index)?;
        if half_offset >= ct.len() {
            return Ok(Vec::new());
        }
        let end = half_offset.saturating_add(part_size).min(ct.len());
        Ok(ct[half_offset..end].to_vec())
    }
}

struct PreparedBatch {
    start_idx: usize,
    end_idx: usize,
    total_plain: u64,
    entries: Vec<(PackfileInput, u64, u64)>,
    offsets: Vec<(u64, u64)>,
}

fn prepare_packfile_batches(
    to_pack: &[PreparedEntry],
    target_pack_bytes: u64,
) -> Vec<PreparedBatch> {
    let max_pack = target_pack_bytes.max(1);
    let mut batches = Vec::new();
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
        let mut entries = Vec::with_capacity(batch_end - idx);
        let mut offsets = Vec::with_capacity(batch_end - idx);
        let mut cursor = 0u64;
        for entry in &to_pack[idx..batch_end] {
            entries.push((entry.input.clone(), cursor, entry.plain_size));
            offsets.push((cursor, entry.plain_size));
            cursor = cursor.saturating_add(entry.plain_size);
        }
        batches.push(PreparedBatch {
            start_idx: idx,
            end_idx: batch_end,
            total_plain: cursor,
            entries,
            offsets,
        });
        idx = batch_end;
    }
    batches
}

/// Mengunggah sekumpulan file kecil secara streaming hemat RAM (< 4 MiB) ke
/// dalam container packfile terenkripsi `NDKB` v1 tanpa memegang koneksi SQLite
/// melintasi `.await`.
#[allow(clippy::too_many_arguments)]
pub async fn upload_packfile_batch_streaming(
    db_path: &Path,
    staging: &Staging,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    inputs: &[PackfileInput],
    target_pack_bytes: u64,
    now: i64,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<PackfileUploadOutcome, StorageError> {
    for file in inputs.iter().filter_map(|input| input.staged.as_ref()) {
        fetch_base(
            db_path,
            transport,
            root_key,
            channel,
            file,
            should_abort.as_ref(),
        )
        .await?;
    }
    let inputs_owned = inputs.to_vec();
    let abort_hash = Arc::clone(&should_abort);
    let hashed = tokio::task::spawn_blocking(move || {
        let mut prepared = Vec::with_capacity(inputs_owned.len());
        for input in inputs_owned {
            if abort_hash() {
                return Err(StorageError::Telegram(TelegramError::Cancelled));
            }
            let (blake3_hash, plain_size) = hash_input(&input)?;
            prepared.push(PreparedEntry {
                input,
                blake3_hash,
                plain_size,
            });
        }
        Ok::<_, StorageError>(prepared)
    })
    .await
    .map_err(|err| StorageError::Io(std::io::Error::other(err.to_string())))??;

    let mut nodes = Vec::new();
    let mut deduplicated_count = 0usize;
    let mut blobs_uploaded = 0usize;
    let mut packed_file_count = 0usize;
    let mut to_pack: Vec<PreparedEntry> = Vec::new();
    let mut bytes_done = 0u64;

    {
        let mut db = VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))?;
        for entry in hashed {
            let existing = db.find_active_file_by_hash(&entry.blake3_hash)?;
            if let (Some(existing), Some(file)) = (&existing, &entry.input.staged) {
                let content = StagedContent::SameAs(&existing.id);
                let hash = &entry.blake3_hash;
                if finish_staged(&mut db, staging, root_key, file, hash, content, now)? {
                    nodes.extend(db.get_node(file.node_id())?);
                }
                deduplicated_count += 1;
                bytes_done = bytes_done.saturating_add(entry.plain_size);
                on_progress(bytes_done);
            } else if let Some(existing) = existing {
                let node = db.deduplicate_file(
                    entry.input.parent_id.as_deref(),
                    &entry.input.file_name,
                    &existing.id,
                    now,
                )?;
                maybe_generate_and_store_thumbnail(
                    &db,
                    root_key,
                    &node.id,
                    &entry.input.local_path,
                    entry.input.mime_type.as_deref(),
                    now,
                );
                nodes.push(node);
                deduplicated_count += 1;
                bytes_done = bytes_done.saturating_add(entry.plain_size);
                on_progress(bytes_done);
            } else {
                to_pack.push(entry);
            }
        }
    }

    let batches = prepare_packfile_batches(&to_pack, target_pack_bytes);
    for PreparedBatch {
        start_idx,
        end_idx,
        total_plain,
        entries,
        offsets,
    } in batches
    {
        if should_abort() {
            return Err(StorageError::Telegram(TelegramError::Cancelled));
        }

        let mut blob_id = [0u8; BLOB_ID_LEN];
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        rand::fill(&mut blob_id);
        rand::fill(&mut nonce_prefix);
        let dek = derive_blob_dek(root_key, &blob_id);

        let total_cipher_size = ciphertext_size_for_plaintext(total_plain);
        let part_source =
            PackfilePartSource::new(entries, total_plain, *dek, blob_id, nonce_prefix);
        let filename = format!("{}.ndpk", blake3::hash(&blob_id).to_hex());

        let base_done = bytes_done;
        let outer_progress = Arc::clone(&on_progress);
        let batch_progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |cipher_done| {
            let est_plain = cipher_done.min(total_plain);
            outer_progress(base_done.saturating_add(est_plain));
        });

        let uploaded = transport
            .upload_encrypted_stream(
                channel,
                &filename,
                total_cipher_size,
                Box::new(part_source),
                None,
                batch_progress,
                Arc::clone(&should_abort),
            )
            .await
            .map_err(|err| {
                // File yang disimpan lagi selagi dibaca menggagalkan seluruh paket;
                // file lainnya diantrekan ulang.
                let changed = to_pack[start_idx..end_idx].iter().any(|entry| {
                    let staged = entry.input.staged.as_ref();
                    staged.is_some_and(|file| file.is_superseded())
                });
                if changed {
                    TelegramError::Cancelled
                } else {
                    err
                }
            })?;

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

        let mut db = VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))?;
        db.insert_blob(&blob)?;
        blobs_uploaded += 1;

        for (entry, (blob_offset, length)) in to_pack[start_idx..end_idx].iter().zip(offsets) {
            if let Some(file) = &entry.input.staged {
                let extent = FileExtentRecord {
                    node_id: file.node_id().to_owned(),
                    extent_index: 0,
                    blob_id,
                    blob_offset,
                    length,
                };
                let content = StagedContent::Extent(&extent);
                let hash = &entry.blake3_hash;
                if finish_staged(&mut db, staging, root_key, file, hash, content, now)? {
                    nodes.extend(db.get_node(file.node_id())?);
                }
                packed_file_count += 1;
                bytes_done = bytes_done.saturating_add(length);
                on_progress(bytes_done);
                continue;
            }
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
                &db,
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
        // Bisa kosong bila semua isinya sudah diubah lagi atau dihapus.
        db.drop_unused_blobs(&[blob_id], now)?;
    }

    Ok(PackfileUploadOutcome {
        nodes,
        deduplicated_count,
        blobs_uploaded,
        packed_file_count,
    })
}

/// Mengunggah sekumpulan file kecil secara streaming ke dalam container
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
        let (blake3_hash, plain_size) = hash_input(input)?;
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

    let batches = prepare_packfile_batches(&to_pack, target_pack_bytes);
    for PreparedBatch {
        start_idx,
        end_idx,
        total_plain,
        entries,
        offsets,
    } in batches
    {
        let mut blob_id = [0u8; BLOB_ID_LEN];
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        rand::fill(&mut blob_id);
        rand::fill(&mut nonce_prefix);

        let dek = derive_blob_dek(root_key, &blob_id);
        let total_cipher_size = ciphertext_size_for_plaintext(total_plain);
        let part_source =
            PackfilePartSource::new(entries, total_plain, *dek, blob_id, nonce_prefix);
        let filename = format!("{}.ndpk", blake3::hash(&blob_id).to_hex());

        let uploaded = transport
            .upload_encrypted_stream(
                channel,
                &filename,
                total_cipher_size,
                Box::new(part_source),
                None,
                Arc::new(|_| {}),
                Arc::new(|| false),
            )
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

        for (entry, (blob_offset, length)) in to_pack[start_idx..end_idx].iter().zip(offsets) {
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
    }

    Ok(PackfileUploadOutcome {
        nodes,
        deduplicated_count,
        blobs_uploaded,
        packed_file_count,
    })
}

fn hash_input(input: &PackfileInput) -> Result<([u8; 32], u64), StorageError> {
    let mut file = input.open()?;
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
                staged: None,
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

    #[tokio::test]
    async fn packfile_part_source_matches_manual_encryption_and_streams() {
        use crate::telegram::TELEGRAM_UPLOAD_PART_SIZE;

        let dir = std::env::temp_dir().join(format!("nusadisk-packfile-stream-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let _ = VaultDb::open(&db_path).unwrap();

        let sizes = [300 * 1024usize, 900 * 1024, 500 * 1024];
        let mut combined = Vec::new();
        let mut entries = Vec::new();
        let mut inputs = Vec::new();
        let mut cursor = 0u64;
        for (i, &sz) in sizes.iter().enumerate() {
            let path = dir.join(format!("part-{i}.bin"));
            let data: Vec<u8> = (0..sz).map(|j| ((j * 17 + i * 13) % 256) as u8).collect();
            std::fs::write(&path, &data).unwrap();
            combined.extend_from_slice(&data);
            inputs.push(PackfileInput {
                local_path: path,
                staged: None,
                parent_id: None,
                file_name: format!("part-{i}.bin"),
                mime_type: Some("application/octet-stream".to_owned()),
            });
            entries.push((inputs[i].clone(), cursor, sz as u64));
            cursor += sz as u64;
        }

        let root_key = RootKey::generate();
        let blob_id = [0x5Au8; BLOB_ID_LEN];
        let nonce_prefix = [0xA5u8; NONCE_PREFIX_LEN];
        let dek = derive_blob_dek(&root_key, &blob_id);

        let total_blocks = block_count_for_plaintext(cursor);
        let mut expected_ct = Vec::new();
        for (b_idx, chunk) in combined.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
            let is_final = b_idx as u64 + 1 == total_blocks;
            let ct = encrypt_block(&dek, &blob_id, &nonce_prefix, b_idx as u64, is_final, chunk)
                .unwrap();
            expected_ct.extend_from_slice(&ct);
        }

        let mut source = PackfilePartSource::new(entries, cursor, *dek, blob_id, nonce_prefix);
        let total_parts = expected_ct.len().div_ceil(TELEGRAM_UPLOAD_PART_SIZE) as i32;
        let mut streamed_ct = Vec::new();
        for p in 0..total_parts {
            streamed_ct.extend_from_slice(&source.read_part(p, TELEGRAM_UPLOAD_PART_SIZE).unwrap());
        }
        assert_eq!(streamed_ct, expected_ct);

        let transport = MockBlobTransport::new();
        let channel = TelegramChannelInfo {
            channel_id: 77,
            access_hash: 2,
            title: "Stream Pack".to_owned(),
        };
        let progress_calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let prog_cb = Arc::clone(&progress_calls);
        let outcome = upload_packfile_batch_streaming(
            &db_path,
            &Staging::new(dir.join("staging")),
            &transport,
            &root_key,
            &channel,
            &inputs,
            DEFAULT_PACKFILE_TARGET_BYTES,
            1_700_000_000,
            Arc::new(move |done| {
                prog_cb.fetch_max(done, std::sync::atomic::Ordering::AcqRel);
            }),
            Arc::new(|| false),
        )
        .await
        .expect("streaming packfile ok");

        assert_eq!(outcome.blobs_uploaded, 1);
        assert_eq!(outcome.packed_file_count, 3);
        assert_eq!(
            progress_calls.load(std::sync::atomic::Ordering::Acquire),
            cursor
        );

        let db = VaultDb::open_existing(&db_path).unwrap();
        let restored = dir.join("restored-1.bin");
        download_file_decrypted(
            &db,
            &transport,
            &root_key,
            &channel,
            &outcome.nodes[1].id,
            &restored,
        )
        .await
        .expect("download middle file ok");
        assert_eq!(
            std::fs::read(&restored).unwrap(),
            &combined[sizes[0]..sizes[0] + sizes[1]]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
