//! Penampungan lokal untuk file yang ditulis lewat drive virtual sebelum sampai
//! di Telegram.
//!
//! Isi file dipecah per segmen [`SEGMENT_SIZE`] dan selalu terenkripsi di disk;
//! plaintext hanya ada di RAM. Satu segmen menjadi satu blob Telegram, lalu
//! segmen lokalnya dihapus. Karena itu file yang lebih besar dari sisa disk tetap
//! bisa disalin: segmen awal berangkat selagi segmen berikutnya masih ditulis.
//!
//! File lama bisa diedit dengan cara yang sama. Hanya bagian yang berubah yang
//! ditampung dan diunggah; sisanya tetap memakai blob lama. Isi lama tidak
//! disentuh sampai versi barunya selesai diunggah.

mod file;
mod upload;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::RootKey;
use crate::db::{
    DbError, NodeRecord, StagedContent, TransferDirection, TransferJobRecord, TransferStatus,
    VaultDb,
};

pub use file::StagedReader;
use file::{finish_segment, next_segment, segment_hasher};
pub use upload::{StagedUpload, upload_staged_file};
pub(crate) use upload::{fetch_base, finish_staged};

/// Ukuran satu segmen. Harus pangkat dua supaya hash per segmen bisa digabung
/// menjadi hash BLAKE3 file utuh.
pub const SEGMENT_SIZE: u64 = if cfg!(test) { 2 } else { 64 } * 1024 * 1024;

/// Satuan enkripsi di dalam segmen; sama dengan ukuran tulis Explorer.
const SLOT_SIZE: usize = 1024 * 1024;
const SLOTS_PER_SEGMENT: u64 = SEGMENT_SIZE / SLOT_SIZE as u64;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// Nonce acak lalu panjang isi (`u32` LE).
const SLOT_HEADER: usize = NONCE_LEN + 4;
const SLOT_ON_DISK: u64 = (SLOT_HEADER + SLOT_SIZE + TAG_LEN) as u64;
const STAGING_KEY_CONTEXT: &str = "nusadisk-staging-v1";

/// File baru diunggah setelah sekian detik tertutup, karena banyak aplikasi
/// menutup lalu langsung membukanya lagi.
pub const UPLOAD_DELAY_SECS: i64 = 2;
/// Isi lama yang diunduh sekali jalan saat menyiapkan unggahan.
const BASE_CHUNK: u64 = 8 * SLOT_SIZE as u64;
/// Foto yang lebih besar dari ini tidak dibuatkan thumbnail.
const MAX_THUMBNAIL_SOURCE: u64 = SEGMENT_SIZE;

/// Nama sementara aplikasi: ditampung, tetapi baru diunggah setelah diganti nama.
pub fn is_temp_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("~$")
        || [".tmp", ".part", ".crdownload"]
            .iter()
            .any(|ext| name.ends_with(ext))
        || (cfg!(target_os = "linux") && is_linux_temp_name(&name))
}

/// Penyimpanan GNOME, kunci LibreOffice, dan swap vim. Berkas uji vim (`4913`)
/// sengaja tidak termasuk: file pengguna bernama itu tidak akan pernah terunggah.
fn is_linux_temp_name(name: &str) -> bool {
    name.starts_with(".goutputstream-")
        || (name.starts_with(".~lock.") && name.ends_with('#'))
        || name
            .strip_prefix('.')
            .and_then(|rest| rest.strip_suffix(".swp"))
            .is_some_and(|stem| !stem.is_empty())
}

/// Hasil membaca penampungan.
#[derive(Debug, PartialEq, Eq)]
pub enum StagedRead {
    Local(usize),
    /// Isinya sudah berada di Telegram.
    Uploaded,
    /// Sekian byte berikutnya belum berubah dari isi lama file.
    Base(usize),
}

/// Seluruh file yang belum selesai diunggah.
pub struct Staging {
    dir: PathBuf,
    used: Arc<AtomicU64>,
    files: Mutex<HashMap<String, Arc<StagedFile>>>,
}

/// Satu file di penampungan. Aman dipakai banyak handle sekaligus.
pub struct StagedFile {
    node_id: String,
    dir: PathBuf,
    key: Zeroizing<[u8; 32]>,
    used: Arc<AtomicU64>,
    state: Mutex<State>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    /// File lama yang dibuka untuk ditulis tetapi belum diubah.
    Clean,
    /// Sedang ditulis.
    Open,
    /// Selesai ditulis, menunggu atau sedang diunggah.
    #[default]
    Closed,
}

#[derive(Default)]
struct State {
    phase: Phase,
    size: u64,
    /// Panjang isi lama yang masih berlaku untuk bagian yang belum ditulis.
    base_len: u64,
    /// Byte yang sudah ditulis berurutan dari awal.
    contiguous: u64,
    writers: u32,
    uploading: bool,
    /// File diubah lagi selagi diunggah, jadi unggahan itu tidak boleh dipakai.
    restarted: bool,
    /// Segmen boleh berangkat walau file masih ditulis.
    rolling: bool,
    /// Segmen yang sedang diunggah selagi file masih ditulis.
    leaving: Option<u32>,
    /// Segmen yang sudah berada di Telegram; `true` bila memakai blob isi lama.
    uploaded: BTreeMap<u32, bool>,
    finished: bool,
    discarded: bool,
    hot: Option<Hot>,
}

struct Hot {
    slot: u64,
    data: Zeroizing<Vec<u8>>,
    dirty: bool,
}

/// Hak mengunggah satu file; dilepas saat di-drop.
pub struct UploadClaim(Arc<StagedFile>);

pub enum ClaimOutcome {
    Ready(UploadClaim),
    /// Masih ditulis atau sedang diunggah worker lain.
    Busy,
    /// Tidak ada lagi di penampungan.
    Gone,
}

impl Staging {
    pub fn new(dir: PathBuf) -> Self {
        let used = subdirs(&dir).iter().map(|dir| dir_size(dir)).sum();
        Self {
            dir,
            used: Arc::new(AtomicU64::new(used)),
            files: Mutex::default(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Byte yang sedang dipakai penampungan di disk lokal.
    pub fn used_bytes(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    // Urutan kunci selalu daftar file dulu, baru `StagedFile::state`.
    fn files(&self) -> MutexGuard<'_, HashMap<String, Arc<StagedFile>>> {
        self.files.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// File `node_id` bila masih di penampungan.
    pub fn get(
        &self,
        db: &VaultDb,
        root_key: &RootKey,
        node_id: &str,
    ) -> Result<Option<Arc<StagedFile>>, DbError> {
        self.entry(db, root_key, node_id, None)
    }

    /// Penampungan untuk menulis ke `node`, yang boleh sudah selesai diunggah.
    pub fn edit(
        &self,
        db: &VaultDb,
        root_key: &RootKey,
        node: &NodeRecord,
    ) -> Result<Option<Arc<StagedFile>>, DbError> {
        self.entry(db, root_key, &node.id, Some(node.size_bytes))
    }

    fn entry(
        &self,
        db: &VaultDb,
        root_key: &RootKey,
        node_id: &str,
        finished_size: Option<u64>,
    ) -> Result<Option<Arc<StagedFile>>, DbError> {
        let mut files = self.files();
        if let Some(file) = files.get(node_id) {
            return Ok(Some(Arc::clone(file)));
        }
        let state = if let Some((size, base_len)) = db.staged_size(node_id)? {
            State {
                phase: if db.is_being_written(node_id)? {
                    Phase::Open
                } else {
                    Phase::Closed
                },
                size,
                base_len,
                contiguous: size,
                uploaded: db
                    .staged_segments(node_id)?
                    .into_iter()
                    .map(|(extent, reused)| (extent.extent_index, reused))
                    .collect(),
                ..State::default()
            }
        } else if let Some(size) = finished_size {
            State::clean(size, 0)
        } else {
            return Ok(None);
        };
        let file = Arc::new(StagedFile {
            node_id: node_id.to_owned(),
            dir: self.dir.join(node_id),
            key: staging_key(root_key, node_id),
            used: Arc::clone(&self.used),
            state: Mutex::new(state),
        });
        files.insert(node_id.to_owned(), Arc::clone(&file));
        Ok(Some(file))
    }

    /// Melepas satu penulis. `true` bila itu yang terakhir dan perubahannya siap
    /// diunggah.
    pub fn end_write(
        &self,
        file: &Arc<StagedFile>,
        db: &mut VaultDb,
        now: i64,
    ) -> io::Result<bool> {
        let mut files = self.files();
        let mut state = file.state();
        let flushed = file.flush_hot(&mut state);
        state.writers = state.writers.saturating_sub(1);
        flushed?;
        if state.writers > 0 || state.discarded || state.phase == Phase::Closed {
            return Ok(false);
        }
        if state.phase == Phase::Clean {
            state.finished = true;
            files.remove(&file.node_id);
            return Ok(false);
        }
        db.close_staged_file(&file.node_id, state.size, state.base_len, now)
            .map_err(io::Error::other)?;
        state.phase = Phase::Closed;
        Ok(true)
    }

    pub fn claim(
        &self,
        db: &VaultDb,
        root_key: &RootKey,
        node_id: &str,
    ) -> Result<ClaimOutcome, DbError> {
        let Some(file) = self.get(db, root_key, node_id)? else {
            return Ok(ClaimOutcome::Gone);
        };
        let mut state = file.state();
        if state.discarded || state.finished {
            return Ok(ClaimOutcome::Gone);
        }
        if state.phase == Phase::Clean {
            return Ok(ClaimOutcome::Gone);
        }
        if state.uploading || (state.phase == Phase::Open && !state.rolling) {
            return Ok(ClaimOutcome::Busy);
        }
        state.uploading = true;
        state.restarted = false;
        drop(state);
        Ok(ClaimOutcome::Ready(UploadClaim(file)))
    }

    /// Membatalkan tulisan ke `node_id`, termasuk segmen yang telanjur berada di
    /// Telegram. File baru hilang, file lama kembali ke isi sebelumnya.
    pub fn discard(&self, db: &mut VaultDb, node_id: &str, now: i64) -> Result<(), DbError> {
        db.discard_staged_file(node_id, now)?;
        self.forget(&mut self.files(), node_id);
        Ok(())
    }

    /// Membereskan file yang masih ditulis saat drive dilepas: yang belum pernah
    /// selesai ditulis dibatalkan, sisanya disimpan apa adanya.
    pub fn close_open_files(&self, db: &mut VaultDb, now: i64) {
        let open: Vec<_> = self
            .files()
            .values()
            .filter(|file| file.state().writers > 0)
            .cloned()
            .collect();
        for file in open {
            let unfinished =
                file.is_open() && db.is_being_written(&file.node_id).unwrap_or_default();
            let done = if unfinished {
                self.discard(db, &file.node_id, now)
                    .map_err(io::Error::other)
            } else {
                file.state().writers = 1;
                self.end_write(&file, db, now).map(drop)
            };
            if let Err(err) = done {
                tracing::warn!(?err, "failed to settle an interrupted file");
            }
        }
    }

    /// Melupakan kunci dan isi yang masih di RAM saat vault dikunci.
    pub fn lock(&self) {
        self.files().retain(|_, file| {
            let mut state = file.state();
            if let Err(err) = file.flush_hot(&mut state) {
                tracing::warn!(?err, "failed to flush staged data");
            }
            state.uploading || state.writers > 0
        });
    }

    /// Dipanggil saat aplikasi mulai: membereskan tulisan yang terputus karena
    /// aplikasi berhenti, seperti [`Self::close_open_files`].
    pub fn recover(&self, db: &mut VaultDb, now: i64) -> Result<(), DbError> {
        for node_id in db.unfinished_staged_files()? {
            self.discard(db, &node_id, now)?;
        }
        db.close_interrupted_files(now)?;
        self.sweep(db)
    }

    /// Menghapus penampungan milik file yang sudah dihapus permanen.
    fn sweep(&self, db: &VaultDb) -> Result<(), DbError> {
        for dir in subdirs(&self.dir) {
            let Some(node_id) = dir.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let mut files = self.files();
            let clean = files
                .get(node_id)
                .is_some_and(|file| file.state().phase == Phase::Clean);
            if !clean && !db.is_staged(node_id)? {
                self.forget(&mut files, node_id);
            }
        }
        Ok(())
    }

    /// Menghapus isi lokal `node_id`.
    fn forget(&self, files: &mut HashMap<String, Arc<StagedFile>>, node_id: &str) {
        let file = files.remove(node_id);
        let mut state = file.as_ref().map(|file| file.state());
        if let Some(state) = state.as_mut() {
            state.discarded = true;
            state.hot = None;
        }
        remove_dir(&self.dir.join(node_id), &self.used);
    }

    /// Menghapus salinan lokal segmen yang sudah diunggah. Biasanya disimpan sampai
    /// seluruh file selesai, supaya file masih bisa diubah lagi.
    pub fn free_uploaded(&self) {
        for file in self.files().values() {
            let mut state = file.state();
            state.rolling = true;
            let uploaded: Vec<_> = state.uploaded.keys().copied().collect();
            for segment in uploaded {
                file.drop_local(&mut state, segment);
            }
        }
    }

    /// Memasukkan file yang tertutup paling lambat `closed_before` ke antrean
    /// unggah. Mengembalikan jumlah yang diantrekan.
    pub fn queue_uploads(
        &self,
        db: &mut VaultDb,
        closed_before: i64,
        now: i64,
    ) -> Result<usize, DbError> {
        self.sweep(db)?;
        let mut queued = 0;
        for node in db.staged_files_to_queue(closed_before)? {
            if is_temp_name(&node.name) {
                continue;
            }
            if node.size_bytes == 0 {
                // Tidak ada isi yang perlu diunggah.
                let hash = *blake3::hash(&[]).as_bytes();
                let mime = mime_of(&node.name);
                let content = StagedContent::Segments;
                let open = self.files().get(&node.id).cloned();
                match open {
                    Some(file) => self.finish(&file, || {
                        db.finish_staged_file(&node.id, &hash, &mime, content, now)
                    })?,
                    None => db.finish_staged_file(&node.id, &hash, &mime, content, now)?,
                };
                continue;
            }
            db.insert_transfer_job(&new_staged_job(&node.id, &node.name, node.size_bytes, now))?;
            queued += 1;
        }
        Ok(queued)
    }

    /// Menyelesaikan `file` dengan `record`, yang mencatat isinya di database.
    /// `false` bila file diubah lagi atau dihapus selagi diunggah.
    pub(crate) fn finish(
        &self,
        file: &Arc<StagedFile>,
        record: impl FnOnce() -> Result<bool, DbError>,
    ) -> Result<bool, DbError> {
        let mut files = self.files();
        let mut state = file.state();
        if state.restarted || state.discarded || !record()? {
            return Ok(false);
        }
        remove_dir(&file.dir, &file.used);
        if state.writers > 0 {
            // Masih dipegang aplikasi, jadi siap diedit lagi.
            *state = State {
                uploading: state.uploading,
                ..State::clean(state.size, state.writers)
            };
        } else {
            state.finished = true;
            state.hot = None;
            files.remove(&file.node_id);
        }
        Ok(true)
    }
}

impl State {
    /// File yang seluruh isinya sudah di Telegram.
    fn clean(size: u64, writers: u32) -> Self {
        Self {
            phase: Phase::Clean,
            size,
            base_len: size,
            contiguous: size,
            writers,
            ..Self::default()
        }
    }
}

/// Job unggah untuk file di penampungan; `local_path` hanya untuk nama tampilan.
pub fn new_staged_job(node_id: &str, name: &str, size: u64, now: i64) -> TransferJobRecord {
    TransferJobRecord {
        id: Uuid::now_v7().to_string(),
        direction: TransferDirection::Upload,
        node_id: Some(node_id.to_owned()),
        local_path: name.to_owned(),
        target_parent: None,
        status: TransferStatus::Queued,
        bytes_total: size,
        bytes_done: 0,
        resume_state: None,
        error_message: None,
        updated_at: now,
    }
}

fn mime_of(name: &str) -> String {
    mime_guess::from_path(name)
        .first_or_octet_stream()
        .essence_str()
        .to_owned()
}

impl UploadClaim {
    pub fn file(&self) -> &Arc<StagedFile> {
        &self.0
    }
}

impl Drop for UploadClaim {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.uploading = false;
        state.leaving = None;
    }
}

fn staging_key(root_key: &RootKey, node_id: &str) -> Zeroizing<[u8; 32]> {
    let material = Zeroizing::new([root_key.as_bytes().as_slice(), node_id.as_bytes()].concat());
    Zeroizing::new(blake3::derive_key(STAGING_KEY_CONTEXT, &material))
}

fn segment_of(offset: u64) -> u32 {
    (offset / SEGMENT_SIZE) as u32
}

fn segment_count(size: u64) -> u32 {
    size.div_ceil(SEGMENT_SIZE) as u32
}

fn locate(offset: u64) -> (u64, usize) {
    let slot = SLOT_SIZE as u64;
    (offset / slot, (offset % slot) as usize)
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn dir_size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

fn remove_dir(dir: &Path, used: &AtomicU64) {
    let size = dir_size(dir);
    if fs::remove_dir_all(dir).is_ok() {
        used.fetch_sub(size, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "tests/staging.rs"]
mod tests;
