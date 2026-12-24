//! Encrypted LRU Disk Cache (default `5 GiB`), RAM Hot Plaintext Cache, dan
//! Sequential Read-Ahead Prefetcher untuk virtual drive Windows (`readonly`).
//!
//! Disk cache hanya menyimpan **ciphertext `NDKB` v1** (bukan plaintext) agar
//! tidak ada data terbuka yang tertinggal di perangkat lokal.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use nusadisk_core::crypto::{
    BLOB_ID_LEN, CIPHERTEXT_BLOCK_SIZE, RootKey, block_count_for_plaintext, decrypt_block,
    derive_blob_dek, locate_plaintext_offset,
};
use nusadisk_core::db::{BlobRecord, FileExtentRecord};
use nusadisk_core::telegram::{BlobTransport, TelegramChannelInfo};
use tracing::{debug, warn};
use zeroize::Zeroizing;

use crate::VfsError;

/// Jumlah blok `1 MiB` berikutnya yang di-prefetch saat pola baca sekuensial terdeteksi.
pub const DEFAULT_PREFETCH_BLOCKS: u64 = 3;

/// Kapasitas default RAM hot plaintext cache (24 blok ≈ 24 MiB).
pub const DEFAULT_HOT_CACHE_BLOCKS: usize = 24;

/// Identitas unik satu blok `1 MiB` di dalam blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockKey {
    pub blob_id: [u8; BLOB_ID_LEN],
    pub block_index: u64,
}

impl BlockKey {
    fn filename(&self) -> String {
        let hex = blake3::Hash::from_bytes(self.blob_id).to_hex();
        format!("{hex}_{}.ndc", self.block_index)
    }

    fn parse_filename(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".ndc")?;
        let (hex_part, idx_part) = stem.split_once('_')?;
        let hash = blake3::Hash::from_hex(hex_part).ok()?;
        let block_index = idx_part.parse::<u64>().ok()?;
        Some(Self {
            blob_id: *hash.as_bytes(),
            block_index,
        })
    }
}

/// Statistik pemakaian & efektivitas cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub used_bytes: u64,
    pub max_bytes: u64,
    pub entry_count: usize,
    pub hits: u64,
    pub misses: u64,
}

struct DiskCacheInner {
    cache_dir: PathBuf,
    max_bytes: u64,
    used_bytes: u64,
    /// Urutan dari paling lama dipakai (front) hingga paling baru (back).
    lru_order: VecDeque<BlockKey>,
    entries: HashMap<BlockKey, u64>,
    hits: u64,
    misses: u64,
}

impl DiskCacheInner {
    fn touch(&mut self, key: &BlockKey) {
        if let Some(pos) = self.lru_order.iter().position(|k| k == key) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(*key);
    }

    fn evict_to_fit(&mut self, incoming: u64) {
        while self.used_bytes.saturating_add(incoming) > self.max_bytes {
            let Some(oldest) = self.lru_order.pop_front() else {
                break;
            };
            if let Some(sz) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(sz);
                let _ = fs::remove_file(self.cache_dir.join(oldest.filename()));
            }
        }
    }
}

/// Cache disk LRU berbasis file untuk blok ciphertext `NDKB` v1.
pub struct EncryptedLruDiskCache {
    inner: Mutex<DiskCacheInner>,
}

impl EncryptedLruDiskCache {
    /// Membuka (atau membuat) direktori cache dan memindai entri existing.
    pub fn open(cache_dir: PathBuf, max_bytes: u64) -> Self {
        let _ = fs::create_dir_all(&cache_dir);
        let mut scanned: Vec<(SystemTime, BlockKey, u64)> = Vec::new();
        if let Ok(read_dir) = fs::read_dir(&cache_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.ends_with(".tmp") {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                let Some(key) = BlockKey::parse_filename(name) else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                scanned.push((modified, key, meta.len()));
            }
        }
        scanned.sort_by_key(|(t, _, _)| *t);

        let mut lru_order = VecDeque::with_capacity(scanned.len());
        let mut entries = HashMap::with_capacity(scanned.len());
        let mut used_bytes = 0u64;
        for (_, key, sz) in scanned {
            used_bytes = used_bytes.saturating_add(sz);
            lru_order.push_back(key);
            entries.insert(key, sz);
        }

        let mut inner = DiskCacheInner {
            cache_dir,
            max_bytes,
            used_bytes,
            lru_order,
            entries,
            hits: 0,
            misses: 0,
        };
        inner.evict_to_fit(0);
        Self {
            inner: Mutex::new(inner),
        }
    }

    pub fn contains(&self, key: &BlockKey) -> bool {
        self.inner
            .lock()
            .map(|g| g.entries.contains_key(key))
            .unwrap_or(false)
    }

    pub fn get(&self, key: &BlockKey) -> Option<Vec<u8>> {
        let path = {
            let mut inner = self.inner.lock().ok()?;
            if !inner.entries.contains_key(key) {
                inner.misses += 1;
                return None;
            }
            inner.cache_dir.join(key.filename())
        };

        match fs::read(&path) {
            Ok(bytes) => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.hits += 1;
                    inner.touch(key);
                }
                Some(bytes)
            }
            Err(_) => {
                if let Ok(mut inner) = self.inner.lock() {
                    if let Some(sz) = inner.entries.remove(key) {
                        inner.used_bytes = inner.used_bytes.saturating_sub(sz);
                    }
                    inner.lru_order.retain(|k| k != key);
                    inner.misses += 1;
                }
                None
            }
        }
    }

    pub fn put(&self, key: BlockKey, ciphertext: &[u8]) {
        let len = ciphertext.len() as u64;
        let (cache_dir, should_write) = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            if inner.max_bytes == 0 || len > inner.max_bytes {
                return;
            }
            (inner.cache_dir.clone(), true)
        };
        if !should_write {
            return;
        }

        let _ = fs::create_dir_all(&cache_dir);
        let final_path = cache_dir.join(key.filename());
        let tmp_path = cache_dir.join(format!("{}.tmp", key.filename()));
        if fs::write(&tmp_path, ciphertext).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        if fs::rename(&tmp_path, &final_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return;
        }

        if let Ok(mut inner) = self.inner.lock() {
            if let Some(old_sz) = inner.entries.remove(&key) {
                inner.used_bytes = inner.used_bytes.saturating_sub(old_sz);
                inner.lru_order.retain(|k| k != &key);
            }
            inner.evict_to_fit(len);
            if len <= inner.max_bytes {
                inner.used_bytes = inner.used_bytes.saturating_add(len);
                inner.entries.insert(key, len);
                inner.lru_order.push_back(key);
            } else {
                let _ = fs::remove_file(&final_path);
            }
        }
    }

    pub fn set_max_bytes(&self, max_bytes: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.max_bytes = max_bytes;
            inner.evict_to_fit(0);
        }
    }

    /// Menghapus seluruh blok cache disk milik `blob_id` tertentu.
    pub fn evict_blob(&self, blob_id: &[u8; BLOB_ID_LEN]) {
        if let Ok(mut inner) = self.inner.lock() {
            let keys: Vec<BlockKey> = inner
                .entries
                .keys()
                .filter(|k| &k.blob_id == blob_id)
                .copied()
                .collect();
            for key in keys {
                if let Some(sz) = inner.entries.remove(&key) {
                    inner.used_bytes = inner.used_bytes.saturating_sub(sz);
                }
                inner.lru_order.retain(|k| k != &key);
                let _ = fs::remove_file(inner.cache_dir.join(key.filename()));
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            for key in inner.entries.keys() {
                let _ = fs::remove_file(inner.cache_dir.join(key.filename()));
            }
            if let Ok(read_dir) = fs::read_dir(&inner.cache_dir) {
                for entry in read_dir.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("ndc")
                        || path.extension().and_then(|e| e.to_str()) == Some("tmp")
                    {
                        let _ = fs::remove_file(path);
                    }
                }
            }
            inner.entries.clear();
            inner.lru_order.clear();
            inner.used_bytes = 0;
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.inner
            .lock()
            .map(|g| CacheStats {
                used_bytes: g.used_bytes,
                max_bytes: g.max_bytes,
                entry_count: g.entries.len(),
                hits: g.hits,
                misses: g.misses,
            })
            .unwrap_or_default()
    }
}

struct HotCacheInner {
    capacity: usize,
    order: VecDeque<BlockKey>,
    entries: HashMap<BlockKey, Arc<Zeroizing<Vec<u8>>>>,
}

/// Cache RAM LRU sementara untuk blok plaintext agar bacaan 4–64 KB beruntun
/// dari Windows Explorer / VLC tidak mendekripsi ulang blok `1 MiB` yang sama.
pub struct HotPlaintextCache {
    inner: Mutex<HotCacheInner>,
}

impl HotPlaintextCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(HotCacheInner {
                capacity: capacity.max(1),
                order: VecDeque::with_capacity(capacity.max(1)),
                entries: HashMap::with_capacity(capacity.max(1)),
            }),
        }
    }

    pub fn get(&self, key: &BlockKey) -> Option<Arc<Zeroizing<Vec<u8>>>> {
        let mut inner = self.inner.lock().ok()?;
        let val = Arc::clone(inner.entries.get(key)?);
        if let Some(pos) = inner.order.iter().position(|k| k == key) {
            inner.order.remove(pos);
        }
        inner.order.push_back(*key);
        Some(val)
    }

    pub fn put(&self, key: BlockKey, plaintext: Vec<u8>) -> Arc<Zeroizing<Vec<u8>>> {
        let wrapped = Arc::new(Zeroizing::new(plaintext));
        if let Ok(mut inner) = self.inner.lock() {
            if inner.entries.contains_key(&key) {
                if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                    inner.order.remove(pos);
                }
            } else {
                while inner.entries.len() >= inner.capacity {
                    if let Some(oldest) = inner.order.pop_front() {
                        inner.entries.remove(&oldest);
                    } else {
                        break;
                    }
                }
            }
            inner.entries.insert(key, Arc::clone(&wrapped));
            inner.order.push_back(key);
        }
        wrapped
    }

    /// Menghapus seluruh blok RAM hot cache milik `blob_id` tertentu.
    pub fn evict_blob(&self, blob_id: &[u8; BLOB_ID_LEN]) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.retain(|k, _| &k.blob_id != blob_id);
            inner.order.retain(|k| &k.blob_id != blob_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.clear();
            inner.order.clear();
        }
    }
}

/// Detektor pola baca berurutan (*sequential*) vs *random seek* per file handle.
#[derive(Debug, Default)]
pub struct SequentialDetector {
    last_blob_id: Option<[u8; BLOB_ID_LEN]>,
    last_block_index: Option<u64>,
}

impl SequentialDetector {
    /// Mengembalikan `true` bila akses blok saat ini tergolong sekuensial.
    pub fn observe(&mut self, blob_id: [u8; BLOB_ID_LEN], block_index: u64) -> bool {
        let is_seq = match (self.last_blob_id, self.last_block_index) {
            (Some(prev_blob), Some(prev_idx)) if prev_blob == blob_id => {
                block_index == prev_idx
                    || block_index == prev_idx + 1
                    || block_index == prev_idx + 2
            }
            (None, None) => block_index == 0,
            _ => block_index == 0,
        };
        self.last_blob_id = Some(blob_id);
        self.last_block_index = Some(block_index);
        is_seq
    }
}

/// Spesifikasi satu blok berikutnya yang dijadwalkan untuk read-ahead prefetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefetchSpec {
    pub key: BlockKey,
    pub message_id: i64,
    pub cipher_offset: u64,
    pub cipher_len: usize,
}

/// Menghitung daftar blok `1 MiB` berikutnya untuk prefetch tanpa pernah melewati
/// batas akhir blob.
pub fn plan_prefetch_blocks(
    blob: &BlobRecord,
    current_block: u64,
    depth: u64,
) -> Vec<PrefetchSpec> {
    let total_blocks = block_count_for_plaintext(blob.plain_size);
    let mut specs = Vec::new();
    for step in 1..=depth {
        let next_idx = current_block.saturating_add(step);
        if next_idx >= total_blocks {
            break;
        }
        let cipher_offset = next_idx.saturating_mul(CIPHERTEXT_BLOCK_SIZE as u64);
        let is_final = next_idx + 1 == total_blocks;
        let cipher_len = if is_final {
            blob.cipher_size.saturating_sub(cipher_offset) as usize
        } else {
            CIPHERTEXT_BLOCK_SIZE
        };
        if cipher_len == 0 {
            continue;
        }
        specs.push(PrefetchSpec {
            key: BlockKey {
                blob_id: blob.id,
                block_index: next_idx,
            },
            message_id: blob.message_id,
            cipher_offset,
            cipher_len,
        });
    }
    specs
}

/// Pembaca blok terenkripsi terpadu dengan RAM hot cache, encrypted LRU disk cache,
/// dan deduplikasi prefetch sekuensial.
pub struct CachedBlockReader {
    disk: EncryptedLruDiskCache,
    hot: HotPlaintextCache,
    in_flight: Mutex<HashSet<BlockKey>>,
}

impl CachedBlockReader {
    pub fn new(cache_dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            disk: EncryptedLruDiskCache::open(cache_dir, max_bytes),
            hot: HotPlaintextCache::new(DEFAULT_HOT_CACHE_BLOCKS),
            in_flight: Mutex::new(HashSet::new()),
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.disk.stats()
    }

    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.disk.set_max_bytes(max_bytes);
    }

    pub fn clear_hot_memory(&self) {
        self.hot.clear();
    }

    pub fn clear_all(&self) {
        self.hot.clear();
        self.disk.clear();
    }

    /// Menghapus seluruh cache disk & RAM milik `blob_id` (dipanggil saat blob di-purge).
    pub fn evict_blob(&self, blob_id: &[u8; BLOB_ID_LEN]) {
        self.hot.evict_blob(blob_id);
        self.disk.evict_blob(blob_id);
    }

    fn mark_prefetch_in_flight(&self, key: BlockKey) -> bool {
        if self.disk.contains(&key) {
            return false;
        }
        self.in_flight
            .lock()
            .map(|mut set| set.insert(key))
            .unwrap_or(false)
    }

    fn unmark_prefetch_in_flight(&self, key: &BlockKey) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(key);
        }
    }

    /// Membaca rentang byte `[offset, offset + len)` dari daftar extent sebuah file,
    /// melayani dari RAM cache → disk cache terenkripsi → transport MTProto/Bot Pool.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_range(
        self: &Arc<Self>,
        extents: &[FileExtentRecord],
        get_blob: impl Fn(&[u8; BLOB_ID_LEN]) -> Result<Option<BlobRecord>, String>,
        transport: Arc<dyn BlobTransport>,
        root_key: &RootKey,
        channel: &TelegramChannelInfo,
        offset: u64,
        len: usize,
        seq_detector: Option<&Mutex<SequentialDetector>>,
        rt_handle: Option<&tokio::runtime::Handle>,
    ) -> Result<Vec<u8>, VfsError> {
        if len == 0 {
            return Ok(Vec::new());
        }

        let mut output = Vec::with_capacity(len);
        let request_end = offset.saturating_add(len as u64);
        let mut file_cursor = 0u64;

        for extent in extents {
            let ext_start = file_cursor;
            let ext_end = file_cursor.saturating_add(extent.length);
            file_cursor = ext_end;

            if ext_end <= offset || ext_start >= request_end {
                continue;
            }

            let blob = get_blob(&extent.blob_id)
                .map_err(VfsError::Io)?
                .ok_or_else(|| {
                    VfsError::Io("blob metadata not found in local database".to_owned())
                })?;
            let dek = derive_blob_dek(root_key, &blob.id);
            let total_blocks = block_count_for_plaintext(blob.plain_size);

            let local_start = offset.saturating_sub(ext_start);
            let local_end = request_end.min(ext_end).saturating_sub(ext_start);
            let mut cursor_in_blob = extent.blob_offset.saturating_add(local_start);
            let mut remaining = (local_end - local_start) as usize;

            while remaining > 0 {
                let loc = locate_plaintext_offset(cursor_in_blob);
                let is_final = loc.block_index + 1 == total_blocks;
                let key = BlockKey {
                    blob_id: blob.id,
                    block_index: loc.block_index,
                };

                let plaintext_block = if let Some(hit) = self.hot.get(&key) {
                    hit
                } else {
                    let ct = if let Some(disk_ct) = self.disk.get(&key) {
                        disk_ct
                    } else {
                        let ct_len = if is_final {
                            blob.cipher_size.saturating_sub(loc.ciphertext_offset) as usize
                        } else {
                            CIPHERTEXT_BLOCK_SIZE
                        };
                        let fetched = transport
                            .download_ciphertext_block(
                                channel,
                                blob.message_id,
                                loc.ciphertext_offset,
                                ct_len,
                            )
                            .await?;
                        self.disk.put(key, &fetched);
                        fetched
                    };
                    let decrypted = decrypt_block(
                        &dek,
                        &blob.id,
                        &blob.nonce_prefix,
                        loc.block_index,
                        is_final,
                        &ct,
                    )
                    .map_err(|err| VfsError::Io(err.to_string()))?;
                    self.hot.put(key, decrypted)
                };

                // Picu background read-ahead bila pola baca sekuensial terdeteksi.
                if let (Some(detector), Some(handle)) = (seq_detector, rt_handle) {
                    let is_seq = detector
                        .lock()
                        .map(|mut d| d.observe(blob.id, loc.block_index))
                        .unwrap_or(false);
                    if is_seq {
                        let specs =
                            plan_prefetch_blocks(&blob, loc.block_index, DEFAULT_PREFETCH_BLOCKS);
                        for spec in specs {
                            if self.mark_prefetch_in_flight(spec.key) {
                                let reader = Arc::clone(self);
                                let tp = Arc::clone(&transport);
                                let ch = channel.clone();
                                handle.spawn(async move {
                                    match tp
                                        .download_ciphertext_block(
                                            &ch,
                                            spec.message_id,
                                            spec.cipher_offset,
                                            spec.cipher_len,
                                        )
                                        .await
                                    {
                                        Ok(ct) => {
                                            reader.disk.put(spec.key, &ct);
                                            debug!(
                                                block = spec.key.block_index,
                                                "prefetched NDKB block"
                                            );
                                        }
                                        Err(err) => {
                                            warn!(
                                                block = spec.key.block_index,
                                                ?err,
                                                "read-ahead prefetch failed"
                                            );
                                        }
                                    }
                                    reader.unmark_prefetch_in_flight(&spec.key);
                                });
                            }
                        }
                    }
                }

                let avail = plaintext_block.len().saturating_sub(loc.in_block_offset);
                let take = avail.min(remaining);
                output.extend_from_slice(
                    &plaintext_block[loc.in_block_offset..loc.in_block_offset + take],
                );
                cursor_in_blob = cursor_in_blob.saturating_add(take as u64);
                remaining -= take;
            }
        }

        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nusadisk_core::crypto::{PLAINTEXT_BLOCK_SIZE, encrypt_block};
    use nusadisk_core::telegram::MockBlobTransport;
    use uuid::Uuid;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nusadisk-cache-{tag}-{}", Uuid::now_v7()))
    }

    #[test]
    fn lru_eviction_order_and_max_bytes_enforcement() {
        let dir = temp_cache_dir("evict");
        let cache = EncryptedLruDiskCache::open(dir.clone(), 20);

        let k1 = BlockKey {
            blob_id: [1u8; 32],
            block_index: 0,
        };
        let k2 = BlockKey {
            blob_id: [1u8; 32],
            block_index: 1,
        };
        let k3 = BlockKey {
            blob_id: [1u8; 32],
            block_index: 2,
        };

        cache.put(k1, &[0xAA; 10]);
        cache.put(k2, &[0xBB; 10]);
        assert_eq!(cache.stats().used_bytes, 20);
        // Akses k1 agar k2 menjadi entri paling lama tidak dipakai.
        assert_eq!(cache.get(&k1).unwrap(), vec![0xAA; 10]);
        // Masukkan k3 -> k2 harus ter-evict, k1 & k3 tetap ada.
        cache.put(k3, &[0xCC; 10]);
        assert_eq!(cache.stats().used_bytes, 20);
        assert!(cache.contains(&k1));
        assert!(!cache.contains(&k2));
        assert!(cache.contains(&k3));

        // Perkecil batas -> evict k1.
        cache.set_max_bytes(10);
        assert_eq!(cache.stats().used_bytes, 10);
        assert!(!cache.contains(&k1));
        assert!(cache.contains(&k3));

        // Bersihkan seluruh cache.
        cache.clear();
        assert_eq!(cache.stats().used_bytes, 0);
        assert_eq!(cache.stats().entry_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_ahead_boundary_handles_last_block_and_clamps() {
        let plain_size = (PLAINTEXT_BLOCK_SIZE as u64) * 2 + 500;
        let cipher_size = (CIPHERTEXT_BLOCK_SIZE as u64) * 2 + 516;
        let blob = BlobRecord {
            id: [7u8; 32],
            channel_id: 1,
            message_id: 10,
            nonce_prefix: [9u8; 16],
            plain_size,
            cipher_size,
            is_packfile: false,
            created_at: 1,
        };

        let specs = plan_prefetch_blocks(&blob, 0, 3);
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].key.block_index, 1);
        assert_eq!(specs[0].cipher_len, CIPHERTEXT_BLOCK_SIZE);
        assert_eq!(specs[1].key.block_index, 2);
        assert_eq!(specs[1].cipher_len, 516);

        assert!(plan_prefetch_blocks(&blob, 2, 3).is_empty());
    }

    #[test]
    fn sequential_detector_vs_random_seek() {
        let mut det = SequentialDetector::default();
        let b = [3u8; 32];
        assert!(det.observe(b, 0));
        assert!(det.observe(b, 1));
        assert!(det.observe(b, 3));
        // Random seek jauh ke depan -> bukan sekuensial.
        assert!(!det.observe(b, 20));
        assert!(det.observe(b, 21));
    }

    #[tokio::test]
    async fn cached_block_reader_hits_cache_and_triggers_prefetch() {
        let dir = temp_cache_dir("reader");
        let reader = Arc::new(CachedBlockReader::new(dir.clone(), 16 * 1024 * 1024));
        let root_key = RootKey::generate();
        let blob_id = [5u8; 32];
        let nonce_prefix = [6u8; 16];
        let dek = derive_blob_dek(&root_key, &blob_id);

        let total_plain = PLAINTEXT_BLOCK_SIZE * 2 + 1024;
        let payload: Vec<u8> = (0..total_plain).map(|i| ((i * 13) % 251) as u8).collect();
        let mut full_ct = Vec::new();
        for (idx, chunk) in payload.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
            let is_final = idx == 2;
            let block =
                encrypt_block(&dek, &blob_id, &nonce_prefix, idx as u64, is_final, chunk).unwrap();
            full_ct.extend_from_slice(&block);
        }

        let blob = BlobRecord {
            id: blob_id,
            channel_id: 42,
            message_id: 7,
            nonce_prefix,
            plain_size: payload.len() as u64,
            cipher_size: full_ct.len() as u64,
            is_packfile: false,
            created_at: 1,
        };
        let extents = vec![FileExtentRecord {
            node_id: "n1".to_owned(),
            extent_index: 0,
            blob_id,
            blob_offset: 0,
            length: payload.len() as u64,
        }];
        let channel = TelegramChannelInfo {
            channel_id: 42,
            access_hash: 1,
            title: "Vault".to_owned(),
        };
        let transport = Arc::new(MockBlobTransport::new());
        transport.seed_blob(42, 7, full_ct);

        let det = Mutex::new(SequentialDetector::default());
        let handle = tokio::runtime::Handle::current();

        // Baca 4 KB awal -> trigger download blok 0 + background prefetch blok 1 & 2.
        let slice1 = reader
            .read_range(
                &extents,
                |_| Ok(Some(blob.clone())),
                transport.clone(),
                &root_key,
                &channel,
                0,
                4096,
                Some(&det),
                Some(&handle),
            )
            .await
            .unwrap();
        assert_eq!(slice1.as_slice(), &payload[..4096]);

        // Tunggu sebentar agar background prefetch selesai.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let calls_after_prefetch = transport.download_call_count();
        assert_eq!(calls_after_prefetch, 3);

        // Baca blok 1 -> harus dilayani dari disk cache tanpa download jaringan baru!
        let offset = PLAINTEXT_BLOCK_SIZE as u64 + 10;
        let slice2 = reader
            .read_range(
                &extents,
                |_| Ok(Some(blob.clone())),
                transport.clone(),
                &root_key,
                &channel,
                offset,
                512,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            slice2.as_slice(),
            &payload[offset as usize..offset as usize + 512]
        );
        assert_eq!(transport.download_call_count(), calls_after_prefetch);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evict_blob_removes_only_target_blob_from_disk_and_hot_cache() {
        let dir = temp_cache_dir("evict-blob");
        let reader = CachedBlockReader::new(dir.clone(), 1024 * 1024);
        let target = [0xAAu8; 32];
        let keep = [0xBBu8; 32];
        let kt0 = BlockKey {
            blob_id: target,
            block_index: 0,
        };
        let kt1 = BlockKey {
            blob_id: target,
            block_index: 1,
        };
        let kk0 = BlockKey {
            blob_id: keep,
            block_index: 0,
        };

        reader.disk.put(kt0, b"aaaa");
        reader.disk.put(kt1, b"bbbb");
        reader.disk.put(kk0, b"cccc");
        reader.hot.put(kt0, b"plain-a".to_vec());
        reader.hot.put(kk0, b"plain-c".to_vec());

        reader.evict_blob(&target);

        assert!(!reader.disk.contains(&kt0));
        assert!(!reader.disk.contains(&kt1));
        assert!(reader.disk.contains(&kk0));
        assert!(reader.hot.get(&kt0).is_none());
        assert!(reader.hot.get(&kk0).is_some());
        assert_eq!(reader.stats().used_bytes, 4);

        let _ = fs::remove_dir_all(&dir);
    }
}
