//! Mengunggah file dari penampungan dan menyelesaikan versi barunya.

use std::io::Read as _;
use std::time::Duration;

use blake3::hazmat::{
    ChainingValue, Mode, left_subtree_len, merge_subtrees_non_root, merge_subtrees_root,
};

use crate::crypto::{BLOB_ID_LEN, NONCE_PREFIX_LEN};
use crate::db::FileExtentRecord;
use crate::storage::{
    FileMap, StorageError, encrypt_and_upload_stream_slice, load_file_map, read_map_range,
};
use crate::telegram::{BlobTransport, TelegramChannelInfo, TelegramError};
use crate::thumbnail::store_photo_thumbnail;

use super::*;

/// Isi lama satu file yang sedang diedit, dibaca dari Telegram.
struct Base<'a> {
    map: FileMap,
    transport: &'a dyn BlobTransport,
    root_key: &'a RootKey,
    channel: &'a TelegramChannelInfo,
    should_abort: &'a (dyn Fn() -> bool + Send + Sync),
}

impl Base<'_> {
    async fn read(&self, offset: u64, len: usize) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        if (self.should_abort)() {
            return Err(StorageError::Telegram(TelegramError::Cancelled));
        }
        let (transport, key, channel) = (self.transport, self.root_key, self.channel);
        let data = read_map_range(&self.map, transport, key, channel, offset, len).await?;
        if data.len() != len {
            return Err(StorageError::BlobNotFound);
        }
        Ok(Zeroizing::new(data))
    }

    /// Melengkapi segmen yang baru berubah sebagian.
    async fn fill(&self, file: &StagedFile, segment: u32) -> Result<(), StorageError> {
        while let Some((offset, len)) = file.next_missing(segment)? {
            file.fill_base(offset, &self.read(offset, len).await?)?;
        }
        Ok(())
    }

    async fn hash(&self, file: &Arc<StagedFile>, segment: u32) -> Result<[u8; 32], StorageError> {
        if !file.is_unchanged(segment) {
            self.fill(file, segment).await?;
            let source = Arc::clone(file);
            return blocking(move || Ok(source.hash_segment(segment)?)).await;
        }
        let size = file.size();
        let mut hasher = segment_hasher(segment);
        let mut offset = u64::from(segment) * SEGMENT_SIZE;
        let end = (offset + SEGMENT_SIZE).min(size);
        while offset < end {
            let len = (end - offset).min(BASE_CHUNK);
            hasher.update(&self.read(offset, len as usize).await?);
            offset += len;
        }
        Ok(finish_segment(&hasher, size))
    }

    /// Letak `segment` di dalam satu blob lama, bila seluruhnya masih sama.
    // ponytail: segmen yang terbelah dua blob (sekali per 1 GiB) diunggah ulang.
    fn reusable(&self, file: &StagedFile, segment: u32) -> Option<FileExtentRecord> {
        if !file.is_unchanged(segment) {
            return None;
        }
        let start = u64::from(segment) * SEGMENT_SIZE;
        let end = (start + SEGMENT_SIZE).min(file.size());
        let mut from = 0;
        for (extent, _) in &self.map {
            let to = from + extent.length;
            if from <= start && end <= to {
                return Some(FileExtentRecord {
                    extent_index: segment,
                    blob_offset: extent.blob_offset + (start - from),
                    length: end - start,
                    ..extent.clone()
                });
            }
            from = to;
        }
        None
    }
}

/// Mengunduh isi lama yang belum ada di penampungan, supaya `file` bisa dibaca
/// sebagai aliran biasa.
pub(crate) async fn fetch_base(
    db_path: &Path,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    file: &StagedFile,
    should_abort: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), StorageError> {
    if file.base_len() == 0 {
        return Ok(());
    }
    let base = Base {
        map: load_file_map(&VaultDb::open_existing(db_path)?, file.node_id())?,
        transport,
        root_key,
        channel,
        should_abort,
    };
    for segment in 0..segment_count(file.size()) {
        base.fill(file, segment).await?;
    }
    Ok(())
}

pub struct StagedUpload {
    pub hash: [u8; 32],
    pub deduplicated: bool,
}

/// Mengunggah satu file dari penampungan sampai selesai. Bila file masih ditulis,
/// menunggu segmen berikutnya penuh.
#[allow(clippy::too_many_arguments)]
pub async fn upload_staged_file(
    db_path: &Path,
    staging: &Staging,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    claim: &UploadClaim,
    now: i64,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<StagedUpload, StorageError> {
    const CANCELLED: StorageError = StorageError::Telegram(TelegramError::Cancelled);
    let file = claim.file();
    let node_id = file.node_id();
    let should_abort: Arc<dyn Fn() -> bool + Send + Sync> = {
        let file = Arc::clone(file);
        Arc::new(move || should_abort() || file.is_superseded())
    };
    let (mut hashes, map) = {
        let db = VaultDb::open_existing(db_path)?;
        (
            db.staged_segment_hashes(node_id)?,
            load_file_map(&db, node_id)?,
        )
    };
    let base = Base {
        map,
        transport,
        root_key,
        channel,
        should_abort: should_abort.as_ref(),
    };
    let mut looked_for_duplicate = false;

    loop {
        if should_abort() {
            return Err(CANCELLED);
        }
        let (segment, writing, size, untouched) = {
            let mut state = file.state();
            let segment = next_segment(&state);
            let writing = state.phase == Phase::Open;
            state.leaving = segment.filter(|_| writing);
            (segment, writing, state.size, state.uploaded.is_empty())
        };

        if !writing && untouched && !looked_for_duplicate {
            looked_for_duplicate = true;
            for segment in 0..segment_count(size) {
                if should_abort() {
                    return Err(CANCELLED);
                }
                hashes.insert(segment, base.hash(file, segment).await?);
            }
            let hash = file_hash(node_id, &hashes, size)?;
            let source = VaultDb::open_existing(db_path)?.find_active_file_by_hash(&hash)?;
            if let Some(source) = source {
                let content = StagedContent::SameAs(&source.id);
                finish_upload(db_path, staging, root_key, file, &hash, content, now)?;
                on_progress(size);
                return Ok(StagedUpload {
                    hash,
                    deduplicated: true,
                });
            }
        }

        let Some(segment) = segment else {
            if writing {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            let hash = file_hash(node_id, &hashes, size)?;
            let content = StagedContent::Segments;
            finish_upload(db_path, staging, root_key, file, &hash, content, now)?;
            return Ok(StagedUpload {
                hash,
                deduplicated: false,
            });
        };

        let hash = match hashes.get(&segment) {
            Some(hash) => *hash,
            None => base.hash(file, segment).await?,
        };
        let reused = base.reusable(file, segment);
        let (blob, extent) = if let Some(extent) = &reused {
            (None, extent.clone())
        } else {
            let start = u64::from(segment) * SEGMENT_SIZE;
            let len = (size - start).min(SEGMENT_SIZE);
            let sent = file.state().uploaded.len() as u64 * SEGMENT_SIZE;
            let total_progress = Arc::clone(&on_progress);
            let (mut blob_id, mut nonce_prefix) = ([0u8; BLOB_ID_LEN], [0u8; NONCE_PREFIX_LEN]);
            rand::fill(&mut blob_id);
            rand::fill(&mut nonce_prefix);
            let uploaded = encrypt_and_upload_stream_slice(
                transport,
                root_key,
                channel,
                Box::new(file.reader()),
                start,
                len,
                segment,
                blob_id,
                nonce_prefix,
                now,
                None,
                Arc::new(move |done| total_progress(sent + done.min(len))),
                Arc::clone(&should_abort),
            )
            .await;
            match uploaded {
                Ok((blob, extent)) => (Some(blob), extent),
                // Isinya berubah selagi dibaca.
                Err(_) if file.is_superseded() => return Err(CANCELLED),
                Err(err) => return Err(err),
            }
        };

        let mut db = VaultDb::open_existing(db_path)?;
        let saved = file.commit(|state| {
            let saved = db.add_staged_segment(node_id, blob.as_ref(), &extent, &hash)?;
            state.uploaded.insert(segment, reused.is_some());
            state.leaving = None;
            if state.rolling {
                file.drop_local(state, segment);
            }
            Ok(saved)
        })?;
        if !saved {
            if let Some(blob) = &blob {
                db.forget_uploaded_blob(blob)?;
            }
            return Err(CANCELLED);
        }
        hashes.insert(segment, hash);
    }
}

fn finish_upload(
    db_path: &Path,
    staging: &Staging,
    root_key: &RootKey,
    file: &Arc<StagedFile>,
    hash: &[u8; 32],
    content: StagedContent<'_>,
    now: i64,
) -> Result<(), StorageError> {
    let mut db = VaultDb::open_existing(db_path)?;
    if !finish_staged(&mut db, staging, root_key, file, hash, content, now)? {
        return Err(StorageError::Telegram(TelegramError::Cancelled));
    }
    Ok(())
}

/// Mencatat bahwa seluruh isi `file` kini di Telegram dan membuat thumbnail-nya.
/// `false` bila file diubah lagi atau dihapus selagi diunggah.
pub(crate) fn finish_staged(
    db: &mut VaultDb,
    staging: &Staging,
    root_key: &RootKey,
    file: &Arc<StagedFile>,
    hash: &[u8; 32],
    content: StagedContent<'_>,
    now: i64,
) -> Result<bool, DbError> {
    let node_id = file.node_id();
    let mime = staged_mime(db, node_id)?;
    let photo = staged_photo(file, &mime);
    let done = staging.finish(file, || {
        db.finish_staged_file(node_id, hash, &mime, content, now)
    })?;
    if let (Some(photo), true) = (photo, done) {
        store_photo_thumbnail(db, root_key, node_id, &photo, now);
    }
    Ok(done)
}

/// Nama bisa sudah diganti sejak file dibuat, jadi jenisnya dilihat di akhir.
fn staged_mime(db: &VaultDb, node_id: &str) -> Result<String, DbError> {
    let node = db.get_node(node_id)?;
    Ok(mime_of(&node.map(|node| node.name).unwrap_or_default()))
}

/// Isi foto untuk dibuatkan thumbnail dari RAM. Video dilewati karena `ffmpeg`
/// membutuhkan file tak terenkripsi di disk.
fn staged_photo(file: &Arc<StagedFile>, mime: &str) -> Option<Zeroizing<Vec<u8>>> {
    let size = file.size();
    if size > MAX_THUMBNAIL_SOURCE || !mime.starts_with("image/") {
        return None;
    }
    let mut photo = Zeroizing::new(Vec::with_capacity(size as usize));
    file.reader().read_to_end(&mut photo).ok()?;
    Some(photo)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| StorageError::Io(io::Error::other(err.to_string())))?
}

/// Hash BLAKE3 file utuh dari hash tiap segmennya.
fn file_hash(
    node_id: &str,
    segments: &HashMap<u32, ChainingValue>,
    size: u64,
) -> Result<[u8; 32], StorageError> {
    let hashes: Option<Vec<_>> = (0..segment_count(size))
        .map(|segment| segments.get(&segment).copied())
        .collect();
    match hashes.as_deref() {
        None | Some([]) => Err(StorageError::MissingHash(node_id.to_owned())),
        Some([only]) => Ok(*only),
        Some(hashes) => {
            let (left, right) = split_hashes(hashes, size);
            Ok(*merge_subtrees_root(&left, &right, Mode::Hash).as_bytes())
        }
    }
}

fn split_hashes(segments: &[ChainingValue], size: u64) -> (ChainingValue, ChainingValue) {
    fn subtree(segments: &[ChainingValue], size: u64) -> ChainingValue {
        if let [only] = segments {
            return *only;
        }
        let (left, right) = split_hashes(segments, size);
        merge_subtrees_non_root(&left, &right, Mode::Hash)
    }
    let left_size = left_subtree_len(size);
    let (left, right) = segments.split_at((left_size / SEGMENT_SIZE) as usize);
    (subtree(left, left_size), subtree(right, size - left_size))
}
