//! Pipeline upload/download streaming terenkripsi **`NDKB` v1** lengkap dengan
//! deduplikasi BLAKE3, verifikasi integritas end-to-end, dan pembacaan rentang
//! offset `O(1)`.

mod download;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::{
    BLOB_ID_LEN, CIPHERTEXT_BLOCK_SIZE, CryptoError, NONCE_PREFIX_LEN, PLAINTEXT_BLOCK_SIZE,
    POLY1305_TAG_SIZE, RootKey, block_count_for_plaintext, derive_blob_dek, encrypt_block,
};
use crate::db::{
    BlobRecord, DbError, FileExtentRecord, NodeRecord, StagedContent, UploadedFile, VaultDb,
};
use crate::telegram::{
    BlobTransport, CiphertextPartSource, StreamUploadResume, TELEGRAM_UPLOAD_PART_SIZE,
    TelegramChannelInfo, TelegramError,
};
use crate::thumbnail::maybe_generate_and_store_thumbnail;

pub(crate) use download::{FileMap, load_file_map, read_map_range};
pub use download::{
    download_file_decrypted, download_file_decrypted_with_progress, read_file_range,
};

/// Batas default ukuran plaintext per blob (1 GiB, aman di bawah batas 2 GiB
/// akun Telegram gratis).
pub const DEFAULT_MAX_BLOB_PLAIN_SIZE: u64 = 1_024 * 1_024 * 1_024;

/// Masa berlaku aman state resume part `SaveBigFilePart` di Telegram (18 jam,
/// di bawah batas server ~24 jam).
pub const RESUME_STATE_TTL_SECS: i64 = 18 * 3600;

/// Metadata satu chunk (> 1 GiB) yang sudah selesai diunggah dalam sesi resume.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedChunkResume {
    pub extent_index: u32,
    pub blob_id: [u8; BLOB_ID_LEN],
    pub channel_id: i64,
    pub message_id: i64,
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
    pub plain_size: u64,
    pub cipher_size: u64,
    pub created_at: i64,
}

/// Metadata chunk aktif yang sedang diunggah per part `512 KiB`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveChunkResume {
    pub extent_index: u32,
    pub file_offset: u64,
    pub plain_size: u64,
    pub blob_id: [u8; BLOB_ID_LEN],
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
    pub telegram_file_id: i64,
    pub total_parts: i32,
    pub uploaded_parts: Vec<i32>,
    pub created_at: i64,
}

/// State serializable untuk melanjutkan upload file besar tepat dari part terakhir.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadResumeState {
    pub version: u8,
    pub file_size: u64,
    pub file_mtime: i64,
    pub blake3_hash: [u8; 32],
    pub completed_chunks: Vec<CompletedChunkResume>,
    pub active_chunk: Option<ActiveChunkResume>,
}

/// Isi file yang akan diunggah, dari disk maupun dari penampungan terenkripsi.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Sumber ciphertext `NDKB` v1 berbasis seek O(1) per part `512 KiB`.
/// Karena `CIPHERTEXT_BLOCK_SIZE == 2 * TELEGRAM_UPLOAD_PART_SIZE`, setiap
/// blok `1 MiB` hanya dibaca dan dienkripsi 1 kali untuk dua part berurutan.
pub struct NdkbPartSource {
    file: Box<dyn ReadSeek>,
    file_offset: u64,
    plain_size: u64,
    dek: [u8; 32],
    blob_id: [u8; BLOB_ID_LEN],
    nonce_prefix: [u8; NONCE_PREFIX_LEN],
    total_blocks: u64,
    cached_block: Option<(u64, Vec<u8>)>,
}

impl NdkbPartSource {
    pub fn new(
        file: Box<dyn ReadSeek>,
        file_offset: u64,
        plain_size: u64,
        dek: [u8; 32],
        blob_id: [u8; BLOB_ID_LEN],
        nonce_prefix: [u8; NONCE_PREFIX_LEN],
    ) -> Self {
        let total_blocks = block_count_for_plaintext(plain_size);
        Self {
            file,
            file_offset,
            plain_size,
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
        let pt_buf = if self.plain_size == 0 {
            Vec::new()
        } else {
            let block_pt_start = block_index.saturating_mul(PLAINTEXT_BLOCK_SIZE as u64);
            let remaining = self.plain_size.saturating_sub(block_pt_start);
            let want = remaining.min(PLAINTEXT_BLOCK_SIZE as u64) as usize;
            self.file.seek(SeekFrom::Start(
                self.file_offset.saturating_add(block_pt_start),
            ))?;
            let mut buf = vec![0u8; want];
            let mut filled = 0usize;
            while filled < want {
                match self.file.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            buf.truncate(filled);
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

impl CiphertextPartSource for NdkbPartSource {
    fn read_part(&mut self, part_index: i32, part_size: usize) -> std::io::Result<Vec<u8>> {
        if part_index < 0 || part_size == 0 {
            return Ok(Vec::new());
        }
        let parts_per_block = CIPHERTEXT_BLOCK_SIZE / part_size;
        let block_index = if parts_per_block > 0 {
            (part_index as u64) / (parts_per_block as u64)
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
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
    #[error("file has not finished uploading to Telegram yet")]
    StillUploading,
    #[error("node has no stored BLAKE3 hash: {0}")]
    MissingHash(String),
    #[error("the file changed while it was being uploaded")]
    ChangedDuringUpload,
}

/// Ringkasan hasil upload terenkripsi.
#[derive(Debug, Clone)]
pub struct UploadOutcome {
    pub node: NodeRecord,
    pub blake3_hash: [u8; 32],
    pub deduplicated: bool,
    pub blobs_uploaded: usize,
}

/// Menghitung ukuran ciphertext `NDKB` v1 persis untuk `plain_size` byte plaintext.
pub fn ciphertext_size_for_plaintext(plain_size: u64) -> u64 {
    if plain_size == 0 {
        return POLY1305_TAG_SIZE as u64;
    }
    plain_size.saturating_add(block_count_for_plaintext(plain_size) * (POLY1305_TAG_SIZE as u64))
}

/// Reader streaming yang mengenkripsi sumber plaintext blok demi blok (`1 MiB`)
/// ke format `NDKB` v1 dengan konsumsi RAM konstan (< 4 MiB).
pub struct NdkbEncryptingReader<R: Read> {
    inner: R,
    dek: [u8; 32],
    blob_id: [u8; BLOB_ID_LEN],
    nonce_prefix: [u8; NONCE_PREFIX_LEN],
    total_blocks: u64,
    next_block_index: u64,
    plain_size: u64,
    current_ct: Vec<u8>,
    current_pos: usize,
    done: bool,
}

impl<R: Read> NdkbEncryptingReader<R> {
    pub fn new(
        inner: R,
        dek: [u8; 32],
        blob_id: [u8; BLOB_ID_LEN],
        nonce_prefix: [u8; NONCE_PREFIX_LEN],
        plain_size: u64,
    ) -> Self {
        let total_blocks = block_count_for_plaintext(plain_size);
        Self {
            inner,
            dek,
            blob_id,
            nonce_prefix,
            total_blocks,
            next_block_index: 0,
            plain_size,
            current_ct: Vec::new(),
            current_pos: 0,
            done: false,
        }
    }

    fn refill(&mut self) -> std::io::Result<()> {
        if self.next_block_index >= self.total_blocks {
            self.done = true;
            return Ok(());
        }
        let block_index = self.next_block_index;
        let is_final = block_index + 1 == self.total_blocks;
        let pt_buf = if self.plain_size == 0 {
            Vec::new()
        } else {
            let mut buf = vec![0u8; PLAINTEXT_BLOCK_SIZE];
            let mut filled = 0usize;
            while filled < PLAINTEXT_BLOCK_SIZE {
                match self.inner.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
            buf.truncate(filled);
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
        self.current_ct = ct;
        self.current_pos = 0;
        self.next_block_index += 1;
        Ok(())
    }
}

impl<R: Read> Read for NdkbEncryptingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.done {
            return Ok(0);
        }
        if self.current_pos >= self.current_ct.len() {
            self.refill()?;
            if self.done {
                return Ok(0);
            }
        }
        let avail = self.current_ct.len().saturating_sub(self.current_pos);
        let take = avail.min(buf.len());
        buf[..take].copy_from_slice(&self.current_ct[self.current_pos..self.current_pos + take]);
        self.current_pos += take;
        Ok(take)
    }
}

/// Waktu ubah file lokal dalam detik Unix, bila ada dan tidak sebelum 1970.
pub(crate) fn modified_secs(meta: &fs::Metadata) -> Option<i64> {
    modified_ns(meta).map(|ns| ns / 1_000_000_000)
}

/// Seperti [`modified_secs`], dalam nanodetik.
pub(crate) fn modified_ns(meta: &fs::Metadata) -> Option<i64> {
    let since_epoch = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_nanos()).ok()
}

/// Gagal bila isi `path` bukan lagi `hash`. Dipanggil setelah mengunggah: file yang
/// ditulis di tengah jalan bisa terunggah sebagai campuran isi lama dan baru.
pub(crate) fn ensure_unchanged(path: &Path, hash: &[u8; 32]) -> Result<(), StorageError> {
    if hash_file_blake3(path)?.0 != *hash {
        return Err(StorageError::ChangedDuringUpload);
    }
    Ok(())
}

/// Mengganti waktu ubah file yang baru dicatat dengan waktu ubah file aslinya.
pub(crate) fn keep_file_date(
    db: &VaultDb,
    node: &mut NodeRecord,
    modified_at: Option<i64>,
) -> Result<(), DbError> {
    if let Some(at) = modified_at {
        db.set_node_times(&node.id, None, Some(at))?;
        node.modified_at = at;
    }
    Ok(())
}

/// Mengenkripsi dan mengunggah `local_path` secara **streaming hemat RAM**
/// dengan callback progress live, checkpoint resume part-level O(1), dan
/// dukungan pembatalan/jeda, tanpa memegang koneksi SQLite melintasi `.await`.
#[allow(clippy::too_many_arguments)]
pub async fn upload_file_encrypted_with_progress(
    db_path: &Path,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    local_path: &Path,
    parent_id: Option<&str>,
    job_id: Option<&str>,
    max_blob_plain_size: u64,
    now: i64,
    initial_resume: Option<Vec<u8>>,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    on_checkpoint: Arc<dyn Fn(u64, Vec<u8>) + Send + Sync>,
    should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<UploadOutcome, StorageError> {
    let file_name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed.bin")
        .to_owned();

    let meta = fs::metadata(local_path)?;
    let actual_size = meta.len();
    let actual_mtime = modified_secs(&meta).unwrap_or(0);
    let mime_type = mime_guess::from_path(local_path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();

    let mut resume_state = initial_resume
        .as_deref()
        .and_then(|raw| serde_json::from_slice::<UploadResumeState>(raw).ok())
        .filter(|s| s.version == 1 && s.file_size == actual_size && s.file_mtime == actual_mtime);

    let (blake3_hash, total_size) = if let Some(ref state) = resume_state {
        (state.blake3_hash, actual_size)
    } else {
        let path_for_hash = local_path.to_path_buf();
        let (hash, size) = tokio::task::spawn_blocking(move || hash_file_blake3(&path_for_hash))
            .await
            .map_err(|err| StorageError::Io(std::io::Error::other(err.to_string())))??;
        resume_state = Some(UploadResumeState {
            version: 1,
            file_size: size,
            file_mtime: actual_mtime,
            blake3_hash: hash,
            completed_chunks: Vec::new(),
            active_chunk: None,
        });
        (hash, size)
    };

    let uploaded = UploadedFile {
        parent_id,
        name: &file_name,
        size: total_size,
        mime_type: Some(&mime_type),
        blake3_hash: &blake3_hash,
        modified_ns: modified_ns(&meta),
        job_id,
    };

    let shared_state = Arc::new(Mutex::new(resume_state.expect("resume state initialized")));

    {
        let db = VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))?;
        if let Some(existing) = db.find_active_file_by_hash(&blake3_hash)? {
            let node = db.store_upload(&uploaded, StagedContent::SameAs(&existing.id), now)?;
            on_progress(total_size);
            return Ok(UploadOutcome {
                node,
                blake3_hash,
                deduplicated: true,
                blobs_uploaded: 0,
            });
        }
    }

    let block_pt = PLAINTEXT_BLOCK_SIZE as u64;
    let chunk_limit = (max_blob_plain_size / block_pt).max(1) * block_pt;

    let mut pending_blobs: Vec<(BlobRecord, FileExtentRecord)> = Vec::new();
    let mut completed_plain_bytes = 0u64;
    {
        let state = shared_state.lock().unwrap();
        for c in &state.completed_chunks {
            pending_blobs.push((
                BlobRecord {
                    id: c.blob_id,
                    channel_id: c.channel_id,
                    message_id: c.message_id,
                    nonce_prefix: c.nonce_prefix,
                    plain_size: c.plain_size,
                    cipher_size: c.cipher_size,
                    is_packfile: false,
                    created_at: c.created_at,
                },
                FileExtentRecord {
                    node_id: String::new(),
                    extent_index: c.extent_index,
                    blob_id: c.blob_id,
                    blob_offset: 0,
                    length: c.plain_size,
                },
            ));
            completed_plain_bytes = completed_plain_bytes.saturating_add(c.plain_size);
        }
    }

    if completed_plain_bytes > 0 {
        on_progress(completed_plain_bytes);
    }

    let mut extent_index = pending_blobs.len() as u32;
    let mut offset = completed_plain_bytes;

    let upload_single_chunk =
        |extent_index: u32,
         offset: u64,
         take: u64,
         shared_state: Arc<Mutex<UploadResumeState>>,
         on_progress: Arc<dyn Fn(u64) + Send + Sync>,
         on_checkpoint: Arc<dyn Fn(u64, Vec<u8>) + Send + Sync>,
         should_abort: Arc<dyn Fn() -> bool + Send + Sync>| async move {
            let mut retried_expired = false;
            loop {
                let (chunk_resume, had_prior_parts) = {
                    let mut state = shared_state.lock().unwrap();
                    let valid_existing = state.active_chunk.as_ref().is_some_and(|ac| {
                        ac.extent_index == extent_index
                            && ac.file_offset == offset
                            && ac.plain_size == take
                            && now.saturating_sub(ac.created_at) <= RESUME_STATE_TTL_SECS
                    });
                    if !valid_existing {
                        let mut blob_id = [0u8; BLOB_ID_LEN];
                        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
                        rand::fill(&mut blob_id);
                        rand::fill(&mut nonce_prefix);
                        let total_cipher_size = ciphertext_size_for_plaintext(take);
                        let total_parts = i32::try_from(
                            total_cipher_size
                                .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
                                .max(1),
                        )
                        .unwrap_or(1);
                        state.active_chunk = Some(ActiveChunkResume {
                            extent_index,
                            file_offset: offset,
                            plain_size: take,
                            blob_id,
                            nonce_prefix,
                            telegram_file_id: rand::random::<i64>(),
                            total_parts,
                            uploaded_parts: Vec::new(),
                            created_at: now,
                        });
                        if let Ok(bytes) = serde_json::to_vec(&*state) {
                            on_checkpoint(offset, bytes);
                        }
                    }
                    let active = state.active_chunk.clone().expect("active chunk set");
                    let had_parts = !active.uploaded_parts.is_empty();
                    (active, had_parts)
                };

                let base_done = offset;
                let outer_progress = Arc::clone(&on_progress);
                let chunk_progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |cipher_done| {
                    let est_plain = cipher_done.min(take);
                    outer_progress(base_done.saturating_add(est_plain));
                });

                let state_for_part = Arc::clone(&shared_state);
                let checkpoint_for_part = Arc::clone(&on_checkpoint);
                let completed_parts: HashSet<i32> =
                    chunk_resume.uploaded_parts.iter().copied().collect();
                let seen_parts = Arc::new(Mutex::new(completed_parts.clone()));
                let last_cipher_done = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let last_cipher_for_part = Arc::clone(&last_cipher_done);
                let pending_since_flush = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let serialize_every: usize = if chunk_resume.total_parts <= 64 { 1 } else { 8 };
                let stream_resume = StreamUploadResume {
                    file_id: chunk_resume.telegram_file_id,
                    completed_parts,
                    on_part_uploaded: Arc::new(move |part_idx, cipher_done| {
                        last_cipher_for_part
                            .fetch_max(cipher_done, std::sync::atomic::Ordering::AcqRel);
                        let is_new = seen_parts
                            .lock()
                            .map(|mut s| s.insert(part_idx))
                            .unwrap_or(false);
                        if !is_new {
                            return;
                        }
                        let should_flush = {
                            let mut state = state_for_part.lock().unwrap();
                            if let Some(ref mut ac) = state.active_chunk {
                                ac.uploaded_parts.push(part_idx);
                            }
                            let count = pending_since_flush
                                .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                                + 1;
                            if count >= serialize_every {
                                pending_since_flush.store(0, std::sync::atomic::Ordering::Release);
                                serde_json::to_vec(&*state).ok()
                            } else {
                                None
                            }
                        };
                        if let Some(bytes) = should_flush {
                            let est_plain = cipher_done.min(take);
                            checkpoint_for_part(base_done.saturating_add(est_plain), bytes);
                        }
                    }),
                };

                match encrypt_and_upload_stream_slice(
                    transport,
                    root_key,
                    channel,
                    Box::new(File::open(local_path)?),
                    offset,
                    take,
                    extent_index,
                    chunk_resume.blob_id,
                    chunk_resume.nonce_prefix,
                    now,
                    Some(stream_resume),
                    chunk_progress,
                    Arc::clone(&should_abort),
                )
                .await
                {
                    Ok((blob, ext)) => {
                        let serialized = {
                            let mut state = shared_state.lock().unwrap();
                            state.active_chunk = None;
                            state.completed_chunks.push(CompletedChunkResume {
                                extent_index: ext.extent_index,
                                blob_id: blob.id,
                                channel_id: blob.channel_id,
                                message_id: blob.message_id,
                                nonce_prefix: blob.nonce_prefix,
                                plain_size: blob.plain_size,
                                cipher_size: blob.cipher_size,
                                created_at: blob.created_at,
                            });
                            serde_json::to_vec(&*state).ok()
                        };
                        if let Some(bytes) = serialized {
                            on_checkpoint(offset.saturating_add(take), bytes);
                        }
                        return Ok((blob, ext));
                    }
                    Err(StorageError::Telegram(TelegramError::UploadPartsExpired))
                        if had_prior_parts && !retried_expired =>
                    {
                        retried_expired = true;
                        let serialized = {
                            let mut state = shared_state.lock().unwrap();
                            state.active_chunk = None;
                            serde_json::to_vec(&*state).ok()
                        };
                        if let Some(bytes) = serialized {
                            on_checkpoint(offset, bytes);
                        }
                        continue;
                    }
                    Err(err) => {
                        let serialized = {
                            let state = shared_state.lock().unwrap();
                            serde_json::to_vec(&*state).ok()
                        };
                        if let Some(bytes) = serialized {
                            let cipher_done =
                                last_cipher_done.load(std::sync::atomic::Ordering::Acquire);
                            let est_plain = cipher_done.min(take);
                            on_checkpoint(base_done.saturating_add(est_plain), bytes);
                        }
                        return Err(err);
                    }
                }
            }
        };

    if total_size == 0 {
        if pending_blobs.is_empty() {
            let (blob, ext) = upload_single_chunk(
                extent_index,
                0,
                0,
                Arc::clone(&shared_state),
                Arc::clone(&on_progress),
                Arc::clone(&on_checkpoint),
                should_abort,
            )
            .await?;
            pending_blobs.push((blob, ext));
        }
    } else {
        while offset < total_size {
            if should_abort() {
                return Err(StorageError::Telegram(TelegramError::Cancelled));
            }
            let take = (total_size - offset).min(chunk_limit);
            let (blob, ext) = upload_single_chunk(
                extent_index,
                offset,
                take,
                Arc::clone(&shared_state),
                Arc::clone(&on_progress),
                Arc::clone(&on_checkpoint),
                Arc::clone(&should_abort),
            )
            .await?;
            pending_blobs.push((blob, ext));
            offset = offset.saturating_add(take);
            extent_index += 1;
        }
    }

    let path = local_path.to_path_buf();
    let unchanged = tokio::task::spawn_blocking(move || ensure_unchanged(&path, &blake3_hash))
        .await
        .map_err(|err| StorageError::Io(std::io::Error::other(err.to_string())))?;

    let mut db = VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))?;
    let mut blob_ids = Vec::with_capacity(pending_blobs.len());
    let mut extents = Vec::with_capacity(pending_blobs.len());
    for (blob, ext) in pending_blobs {
        db.insert_blob(&blob)?;
        blob_ids.push(blob.id);
        extents.push(ext);
    }
    let stored = unchanged
        .and_then(|()| Ok(db.store_upload(&uploaded, StagedContent::Extents(&extents), now)?));
    // Yang tidak jadi dipakai dihapus dari Telegram.
    db.drop_unused_blobs(&blob_ids, now)?;
    if stored.is_err() {
        // Percobaan berikutnya tidak boleh melanjutkan dari potongan yang dihapus itu.
        on_checkpoint(0, Vec::new());
    }
    let node = stored?;
    maybe_generate_and_store_thumbnail(&db, root_key, &node.id, local_path, Some(&mime_type), now);
    on_progress(total_size);

    Ok(UploadOutcome {
        node,
        blake3_hash,
        deduplicated: false,
        blobs_uploaded: extents.len(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn encrypt_and_upload_stream_slice(
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    file: Box<dyn ReadSeek>,
    file_offset: u64,
    plain_size: u64,
    extent_index: u32,
    blob_id: [u8; BLOB_ID_LEN],
    nonce_prefix: [u8; NONCE_PREFIX_LEN],
    now: i64,
    resume: Option<StreamUploadResume>,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<(BlobRecord, FileExtentRecord), StorageError> {
    let dek = derive_blob_dek(root_key, &blob_id);
    let part_source =
        NdkbPartSource::new(file, file_offset, plain_size, *dek, blob_id, nonce_prefix);
    let total_cipher_size = ciphertext_size_for_plaintext(plain_size);
    let filename = format!("{}.ndkb", blake3::hash(&blob_id).to_hex());

    let uploaded = transport
        .upload_encrypted_stream(
            channel,
            &filename,
            total_cipher_size,
            Box::new(part_source),
            resume,
            on_progress,
            should_abort,
        )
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

    let modified_at = modified_secs(&fs::metadata(local_path)?);
    // Pass 1: hitung hash BLAKE3 streaming dan total ukuran file.
    let (blake3_hash, total_size) = hash_file_blake3(local_path)?;

    if let Some(existing) = db.find_active_file_by_hash(&blake3_hash)? {
        let mut dedup_node = db.deduplicate_file(parent_id, &file_name, &existing.id, now)?;
        keep_file_date(db, &mut dedup_node, modified_at)?;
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

    let mut node = db.create_file_node(
        parent_id,
        &file_name,
        total_size,
        Some(&mime_type),
        &blake3_hash,
        now,
    )?;
    keep_file_date(db, &mut node, modified_at)?;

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
#[path = "tests/storage.rs"]
mod tests;
