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

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use blake3::Hasher;
use blake3::hazmat::{
    ChainingValue, HasherExt as _, Mode, left_subtree_len, merge_subtrees_non_root,
    merge_subtrees_root,
};
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{BLOB_ID_LEN, NONCE_PREFIX_LEN, RootKey};
use crate::db::{
    DbError, FileExtentRecord, NodeRecord, StagedContent, TransferDirection, TransferJobRecord,
    TransferStatus, VaultDb,
};
use crate::storage::{
    FileMap, StorageError, encrypt_and_upload_stream_slice, load_file_map, read_map_range,
};
use crate::telegram::{BlobTransport, TelegramChannelInfo, TelegramError};
use crate::thumbnail::store_photo_thumbnail;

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

impl StagedFile {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn size(&self) -> u64 {
        self.state().size
    }

    /// Mendaftarkan penulis baru; `false` bila file baru saja selesai atau dihapus
    /// dan harus diambil ulang dari [`Staging`].
    pub fn begin_write(&self) -> bool {
        let mut state = self.state();
        if state.finished || state.discarded {
            return false;
        }
        state.writers += 1;
        true
    }

    /// Apakah file sedang diubah.
    pub fn is_open(&self) -> bool {
        self.state().phase == Phase::Open
    }

    /// Dipanggil sebelum mengubah isi atau ukuran file. Unggahan versi sebelumnya
    /// yang belum selesai diulang dari awal setelah file ditutup lagi.
    pub fn begin_change(&self, db: &mut VaultDb, now: i64) -> io::Result<()> {
        let mut state = self.state();
        if state.discarded || state.finished {
            return Err(io::ErrorKind::NotFound.into());
        }
        match state.phase {
            Phase::Open => return Ok(()),
            Phase::Clean => {
                // Sisa versi sebelumnya yang gagal terhapus tidak boleh terbaca.
                remove_dir(&self.dir, &self.used);
                if self.dir.exists() {
                    return Err(busy());
                }
            }
            Phase::Closed => {
                let gone = |(segment, reused): (&u32, &bool)| {
                    !reused && !self.segment_path(*segment).exists()
                };
                if state.uploaded.iter().any(gone) {
                    return Err(busy());
                }
            }
        }
        db.open_staged_file(&self.node_id, now)
            .map_err(io::Error::other)?;
        state.restarted |= state.uploading;
        state.uploaded.clear();
        state.leaving = None;
        state.rolling = false;
        state.phase = Phase::Open;
        Ok(())
    }

    /// Apakah unggahan yang sedang berjalan tidak lagi berguna.
    pub(crate) fn is_superseded(&self) -> bool {
        let state = self.state();
        state.restarted || state.discarded
    }

    /// Mencatat hasil unggahan bila file belum diubah lagi sejak itu.
    fn commit(
        &self,
        record: impl FnOnce(&mut State) -> Result<bool, DbError>,
    ) -> Result<bool, DbError> {
        let mut state = self.state();
        if state.restarted || state.discarded {
            return Ok(false);
        }
        record(&mut state)
    }

    /// Mengizinkan segmen yang sudah penuh diunggah sebelum file selesai ditulis.
    pub fn start_rolling(&self) {
        self.state().rolling = true;
    }

    /// Apakah masih ada segmen yang akan atau sedang berangkat.
    pub fn can_free_space(&self) -> bool {
        let state = self.state();
        state.leaving.is_some() || next_segment(&state).is_some()
    }

    pub fn write_at(&self, mut buf: &[u8], start: u64) -> io::Result<()> {
        let mut state = self.state();
        let end = start + buf.len() as u64;
        self.ensure_local(&state, start, end)?;
        if self.partial_base(&state, start, end)?.is_some() {
            return Err(io::Error::other("old content of the file is not loaded"));
        }
        let mut offset = start;
        while !buf.is_empty() {
            let (slot, at) = locate(offset);
            let len = buf.len().min(SLOT_SIZE - at);
            if len == SLOT_SIZE {
                if state.hot.as_ref().is_some_and(|hot| hot.slot == slot) {
                    state.hot = None;
                }
                self.store_slot(slot, &buf[..len])?;
            } else {
                let hot = self.load_hot(&mut state, slot)?;
                if hot.data.len() < at + len {
                    hot.data.resize(at + len, 0);
                }
                hot.data[at..at + len].copy_from_slice(&buf[..len]);
                hot.dirty = true;
            }
            offset += len as u64;
            state.size = state.size.max(offset);
            buf = &buf[len..];
        }
        if start <= state.contiguous {
            state.contiguous = state.contiguous.max(end);
        }
        Ok(())
    }

    /// Membaca sebanyak mungkin sampai akhir file atau sampai segmen yang isinya
    /// sudah di Telegram.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<StagedRead> {
        let mut state = self.state();
        if state.discarded {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            if at >= state.size {
                break;
            }
            let segment = segment_of(at);
            let remote = match state.uploaded.get(&segment) {
                Some(false) => !self.segment_path(segment).exists(),
                _ => state.finished,
            };
            if remote {
                if done == 0 {
                    return Ok(StagedRead::Uploaded);
                }
                break;
            }
            let (slot, in_slot) = locate(at);
            let left = usize::try_from(state.size - at).unwrap_or(usize::MAX);
            let len = (buf.len() - done).min(SLOT_SIZE - in_slot).min(left);
            let out = &mut buf[done..done + len];
            if !self.has_slot(&state, slot)? {
                if at < state.base_len {
                    if done == 0 {
                        return Ok(StagedRead::Base(len.min((state.base_len - at) as usize)));
                    }
                    break;
                }
                out.fill(0);
                done += len;
                continue;
            }
            let data = &self.load_hot(&mut state, slot)?.data;
            let stored = data.len().saturating_sub(in_slot).min(len);
            if stored > 0 {
                out[..stored].copy_from_slice(&data[in_slot..in_slot + stored]);
            }
            // Bagian yang belum pernah ditulis dibaca sebagai nol.
            out[stored..].fill(0);
            done += len;
        }
        Ok(StagedRead::Local(done))
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        let mut state = self.state();
        if size < state.size {
            self.ensure_local(&state, size, state.size)?;
            self.flush_hot(&mut state)?;
            state.hot = None;
            let (slot, keep) = locate(size);
            let mut data = self.load_slot(slot)?.unwrap_or_default();
            data.truncate(keep);
            let segment = segment_of(size);
            for later in segment + 1..=segment_of(state.size) {
                self.remove_segment(later);
            }
            // Slot sesudahnya dibuang supaya isinya tidak muncul lagi bila file
            // diperbesar kembali.
            if let Ok(file) = OpenOptions::new()
                .write(true)
                .open(self.segment_path(segment))
            {
                let old = file.metadata()?.len();
                let new = old.min((slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK);
                file.set_len(new)?;
                self.used.fetch_sub(old - new, Ordering::AcqRel);
            }
            if !data.is_empty() {
                self.store_slot(slot, &data)?;
            }
            state.contiguous = state.contiguous.min(size);
            state.base_len = state.base_len.min(size);
        }
        state.size = size;
        Ok(())
    }

    /// Menulis isi yang masih di RAM ke disk.
    pub fn flush(&self) -> io::Result<()> {
        self.flush_hot(&mut self.state())
    }

    /// Segmen yang isinya sudah berangkat tidak bisa diubah lagi.
    // ponytail: hanya terjadi saat disk hampir penuh dan aplikasi menulis mundur;
    // unduh ulang segmennya bila ternyata ada aplikasi yang membutuhkannya.
    fn ensure_local(&self, state: &State, start: u64, end: u64) -> io::Result<()> {
        let range = segment_of(start)..=segment_of(end.max(start + 1) - 1);
        if state.finished
            || state.discarded
            || state
                .leaving
                .is_some_and(|segment| range.contains(&segment))
            || state.uploaded.range(range).next().is_some()
        {
            return Err(busy());
        }
        Ok(())
    }

    /// Panjang isi lama yang masih berlaku.
    pub fn base_len(&self) -> u64 {
        self.state().base_len
    }

    /// Letak isi lama (offset, panjang) yang harus dimuat lewat
    /// [`Self::fill_base`] sebelum `start..end` boleh ditulis.
    pub fn missing_base(&self, start: u64, end: u64) -> io::Result<Option<(u64, usize)>> {
        self.partial_base(&self.state(), start, end)
    }

    /// Hanya slot pertama dan terakhir yang bisa tertulis sebagian.
    fn partial_base(
        &self,
        state: &State,
        start: u64,
        end: u64,
    ) -> io::Result<Option<(u64, usize)>> {
        if state.base_len == 0 || start >= end {
            return Ok(None);
        }
        for slot in [locate(start).0, locate(end - 1).0] {
            let (from, to) = base_in_slot(state, slot);
            let covered = from >= to || (start <= from && end >= to);
            if !covered && !self.has_slot(state, slot)? {
                return Ok(Some((from, (to - from) as usize)));
            }
        }
        Ok(None)
    }

    /// Menyimpan isi lama yang dimulai di awal slot `offset`. Slot yang sudah ada
    /// isinya tidak ditimpa.
    pub fn fill_base(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        let state = self.state();
        if state.finished || state.discarded {
            return Err(io::ErrorKind::NotFound.into());
        }
        for (slot, data) in (locate(offset).0..).zip(data.chunks(SLOT_SIZE)) {
            let (from, to) = base_in_slot(&state, slot);
            let len = data.len().min(to.saturating_sub(from) as usize);
            if len > 0 && !self.has_slot(&state, slot)? {
                self.store_slot(slot, &data[..len])?;
            }
        }
        Ok(())
    }

    /// Isi lama di `segment` yang belum ada di penampungan, paling banyak
    /// [`BASE_CHUNK`] sekaligus.
    fn next_missing(&self, segment: u32) -> io::Result<Option<(u64, usize)>> {
        let state = self.state();
        let first = u64::from(segment) * SLOTS_PER_SEGMENT;
        let mut found: Option<(u64, u64)> = None;
        for slot in first..first + SLOTS_PER_SEGMENT {
            let (from, to) = base_in_slot(&state, slot);
            let missing = from < to && !self.has_slot(&state, slot)?;
            found = match (found, missing) {
                (None, true) => Some((from, to)),
                (Some((start, _)), true) if to - start <= BASE_CHUNK => Some((start, to)),
                (Some(_), _) => break,
                (None, false) => None,
            };
        }
        Ok(found.map(|(from, to)| (from, (to - from) as usize)))
    }

    /// Apakah seluruh `segment` masih sama dengan isi lama.
    fn is_unchanged(&self, segment: u32) -> bool {
        let state = self.state();
        let start = u64::from(segment) * SEGMENT_SIZE;
        (start + SEGMENT_SIZE).min(state.size) <= state.base_len
            && !state
                .hot
                .as_ref()
                .is_some_and(|hot| hot.segment() == segment)
            && !self.segment_path(segment).exists()
    }

    fn drop_local(&self, state: &mut State, segment: u32) {
        if state
            .hot
            .as_ref()
            .is_some_and(|hot| hot.segment() == segment)
        {
            state.hot = None;
        }
        self.remove_segment(segment);
    }

    fn segment_path(&self, segment: u32) -> PathBuf {
        self.dir.join(format!("{segment}.seg"))
    }

    fn remove_segment(&self, segment: u32) {
        let path = self.segment_path(segment);
        let size = fs::metadata(&path).map_or(0, |meta| meta.len());
        if fs::remove_file(&path).is_ok() {
            self.used.fetch_sub(size, Ordering::AcqRel);
        }
    }

    fn flush_hot(&self, state: &mut State) -> io::Result<()> {
        if let Some(hot) = state.hot.as_mut().filter(|hot| hot.dirty) {
            self.store_slot(hot.slot, &hot.data)?;
            hot.dirty = false;
        }
        Ok(())
    }

    fn load_hot<'s>(&self, state: &'s mut State, slot: u64) -> io::Result<&'s mut Hot> {
        if state.hot.as_ref().is_none_or(|hot| hot.slot != slot) {
            self.flush_hot(state)?;
            state.hot = Some(Hot {
                slot,
                data: self.load_slot(slot)?.unwrap_or_default(),
                dirty: false,
            });
        }
        state
            .hot
            .as_mut()
            .ok_or_else(|| io::Error::other("staging slot is not loaded"))
    }

    fn aad(&self, slot: u64) -> Vec<u8> {
        [self.node_id.as_bytes(), &slot.to_le_bytes()].concat()
    }

    fn store_slot(&self, slot: u64, data: &[u8]) -> io::Result<()> {
        // Slot yang sama bisa ditulis berkali-kali, jadi nonce selalu baru.
        let mut nonce = [0u8; NONCE_LEN];
        rand::fill(&mut nonce);
        let sealed = XChaCha20Poly1305::new(&Key::from(*self.key))
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: data,
                    aad: &self.aad(slot),
                },
            )
            .map_err(|_| io::Error::other("staging encryption failed"))?;
        let mut record = Vec::with_capacity(SLOT_HEADER + sealed.len());
        record.extend_from_slice(&nonce);
        record.extend_from_slice(&(data.len() as u32).to_le_bytes());
        record.extend_from_slice(&sealed);

        fs::create_dir_all(&self.dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.segment_path((slot / SLOTS_PER_SEGMENT) as u32))?;
        let old = file.metadata()?.len();
        file.seek(SeekFrom::Start((slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK))?;
        let written = file.write_all(&record);
        let new = file.metadata()?.len();
        self.used
            .fetch_add(new.saturating_sub(old), Ordering::AcqRel);
        written
    }

    fn has_slot(&self, state: &State, slot: u64) -> io::Result<bool> {
        Ok(state.hot.as_ref().is_some_and(|hot| hot.slot == slot)
            || self.open_slot(slot)?.is_some())
    }

    /// Berkas segmen yang siap membaca isi `slot`, beserta header-nya; `None` bila
    /// belum pernah ditulis.
    fn open_slot(&self, slot: u64) -> io::Result<Option<(File, [u8; SLOT_HEADER])>> {
        let mut file = match File::open(self.segment_path((slot / SLOTS_PER_SEGMENT) as u32)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            file => file?,
        };
        let start = (slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK;
        if start >= file.metadata()?.len() {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut header = [0u8; SLOT_HEADER];
        file.read_exact(&mut header)?;
        Ok((header != [0u8; SLOT_HEADER]).then_some((file, header)))
    }

    /// Isi satu slot; `None` bila belum pernah ditulis.
    fn load_slot(&self, slot: u64) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let Some((mut file, header)) = self.open_slot(slot)? else {
            return Ok(None);
        };
        let (mut nonce, mut len) = ([0u8; NONCE_LEN], [0u8; 4]);
        nonce.copy_from_slice(&header[..NONCE_LEN]);
        len.copy_from_slice(&header[NONCE_LEN..]);
        let len = u32::from_le_bytes(len) as usize;
        if len > SLOT_SIZE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut sealed = vec![0u8; len + TAG_LEN];
        file.read_exact(&mut sealed)?;
        XChaCha20Poly1305::new(&Key::from(*self.key))
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed,
                    aad: &self.aad(slot),
                },
            )
            .map(|data| Some(Zeroizing::new(data)))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "staged data is damaged"))
    }

    /// Hash satu segmen, siap digabung dengan segmen lain. Untuk file satu segmen
    /// ini sudah hash akhirnya.
    fn hash_segment(self: &Arc<Self>, segment: u32) -> io::Result<ChainingValue> {
        let (start, size) = (u64::from(segment) * SEGMENT_SIZE, self.size());
        let mut reader = self.reader();
        reader.seek(SeekFrom::Start(start))?;
        let mut reader = reader.take(SEGMENT_SIZE);
        let mut hasher = segment_hasher(segment);
        let mut buf = Zeroizing::new(vec![0u8; SLOT_SIZE]);
        loop {
            match reader.read(&mut buf)? {
                0 => break,
                len => hasher.update(&buf[..len]),
            };
        }
        Ok(finish_segment(&hasher, size))
    }

    pub fn reader(self: &Arc<Self>) -> StagedReader {
        StagedReader {
            file: Arc::clone(self),
            pos: 0,
        }
    }
}

/// Membaca isi penampungan sebagai aliran biasa.
pub struct StagedReader {
    file: Arc<StagedFile>,
    pos: u64,
}

impl Read for StagedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.file.read_at(buf, self.pos)? {
            StagedRead::Local(len) => {
                self.pos += len as u64;
                Ok(len)
            }
            StagedRead::Uploaded | StagedRead::Base(_) => {
                Err(io::Error::other("staged data is not local"))
            }
        }
    }
}

impl Seek for StagedReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(by) => self.pos.checked_add_signed(by),
            SeekFrom::End(by) => self.file.size().checked_add_signed(by),
        };
        self.pos = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// Segmen berikutnya yang boleh diunggah. Selama file masih ditulis, segmen
/// pertama ditahan karena banyak format menulis ulang header di akhir.
fn next_segment(state: &State) -> Option<u32> {
    let mut range = if state.phase == Phase::Open {
        1..(state.contiguous / SEGMENT_SIZE) as u32
    } else {
        0..segment_count(state.size)
    };
    range.find(|segment| !state.uploaded.contains_key(segment))
}

impl Hot {
    fn segment(&self) -> u32 {
        (self.slot / SLOTS_PER_SEGMENT) as u32
    }
}

/// Bagian slot yang masih diisi oleh isi lama file.
fn base_in_slot(state: &State, slot: u64) -> (u64, u64) {
    let start = slot * SLOT_SIZE as u64;
    (start, (start + SLOT_SIZE as u64).min(state.base_len))
}

fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "this part of the file has already been uploaded",
    )
}

fn segment_hasher(segment: u32) -> Hasher {
    let mut hasher = Hasher::new();
    hasher.set_input_offset(u64::from(segment) * SEGMENT_SIZE);
    hasher
}

fn finish_segment(hasher: &Hasher, size: u64) -> ChainingValue {
    if size <= SEGMENT_SIZE {
        *hasher.finalize().as_bytes()
    } else {
        hasher.finalize_non_root()
    }
}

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
mod tests {
    use super::*;
    use crate::db::DriveBacklog;
    use crate::packfile::{
        DEFAULT_PACKFILE_TARGET_BYTES, PackfileInput, upload_packfile_batch_streaming,
    };
    use crate::storage::download_file_decrypted_with_progress;
    use crate::telegram::MockBlobTransport;

    const SEG: usize = SEGMENT_SIZE as usize;

    struct Vault {
        dir: PathBuf,
        db: VaultDb,
        staging: Arc<Staging>,
        key: RootKey,
        transport: Arc<MockBlobTransport>,
        channel: TelegramChannelInfo,
    }

    impl Vault {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nusadisk-staging-{}", Uuid::now_v7()));
            fs::create_dir_all(&dir).unwrap();
            Self {
                db: VaultDb::open(&dir.join("vault.db")).unwrap(),
                staging: Arc::new(Staging::new(dir.join("staging"))),
                key: RootKey::generate(),
                transport: Arc::new(MockBlobTransport::new()),
                channel: TelegramChannelInfo {
                    channel_id: 7,
                    access_hash: 1,
                    title: "Uji".to_owned(),
                },
                dir,
            }
        }

        fn db_path(&self) -> PathBuf {
            self.dir.join("vault.db")
        }

        fn create(&mut self, name: &str) -> Arc<StagedFile> {
            let node = self.db.create_staged_file(None, name, 100).unwrap();
            let file = self.get(&node.id);
            assert!(file.begin_write());
            file
        }

        fn get(&self, id: &str) -> Arc<StagedFile> {
            self.staging.get(&self.db, &self.key, id).unwrap().unwrap()
        }

        fn close(&mut self, file: &Arc<StagedFile>) {
            assert!(self.staging.end_write(file, &mut self.db, 100).unwrap());
        }

        /// Membuka file yang sudah ada untuk ditulis, seperti yang dilakukan drive.
        fn open(&mut self, id: &str) -> Arc<StagedFile> {
            let node = self.db.get_node(id).unwrap().unwrap();
            let file = self.staging.edit(&self.db, &self.key, &node).unwrap();
            let file = file.unwrap();
            assert!(file.begin_write());
            file
        }

        async fn write(&mut self, file: &StagedFile, bytes: &[u8], offset: u64) {
            file.begin_change(&mut self.db, 200).unwrap();
            let end = offset + bytes.len() as u64;
            while let Some((from, len)) = file.missing_base(offset, end).unwrap() {
                file.fill_base(from, &self.old(file, from, len).await)
                    .unwrap();
            }
            file.write_at(bytes, offset).unwrap();
        }

        async fn old(&self, file: &StagedFile, offset: u64, len: usize) -> Vec<u8> {
            let map = load_file_map(&self.db, file.node_id()).unwrap();
            let telegram = self.transport.as_ref();
            read_map_range(&map, telegram, &self.key, &self.channel, offset, len)
                .await
                .unwrap()
        }

        /// Isi file seperti yang terlihat di drive.
        async fn view(&self, file: &StagedFile) -> Vec<u8> {
            let mut out = vec![0; file.size() as usize];
            let mut done = 0;
            while done < out.len() {
                done += match file.read_at(&mut out[done..], done as u64).unwrap() {
                    StagedRead::Local(len) => len,
                    StagedRead::Base(len) => {
                        let old = self.old(file, done as u64, len).await;
                        out[done..done + len].copy_from_slice(&old);
                        len
                    }
                    StagedRead::Uploaded => panic!("belum diunggah"),
                };
            }
            out
        }

        async fn save(&mut self, id: &str, bytes: &[u8]) {
            let file = self.open(id);
            file.begin_change(&mut self.db, 200).unwrap();
            file.set_len(0).unwrap();
            self.write(&file, bytes, 0).await;
            self.close(&file);
            let claim = self.claim(id);
            self.upload(&claim, || false).await.unwrap();
        }

        async fn uploaded(&mut self, name: &str, bytes: &[u8]) -> String {
            let id = self.add(name, bytes);
            let claim = self.claim(&id);
            self.upload(&claim, || false).await.unwrap();
            id
        }

        fn versions(&self) -> Vec<NodeRecord> {
            let trash = self.db.list_trashed_nodes(None).unwrap();
            trash.into_iter().map(|item| item.node).collect()
        }

        fn deletes(&self) -> usize {
            self.db.count_pending_telegram_deletes().unwrap()
        }

        fn add(&mut self, name: &str, content: &[u8]) -> String {
            let file = self.create(name);
            file.write_at(content, 0).unwrap();
            self.close(&file);
            file.node_id().to_owned()
        }

        fn claim(&self, id: &str) -> UploadClaim {
            match self.staging.claim(&self.db, &self.key, id).unwrap() {
                ClaimOutcome::Ready(claim) => claim,
                _ => panic!("file cannot be claimed"),
            }
        }

        async fn upload(
            &self,
            claim: &UploadClaim,
            abort: impl Fn() -> bool + Send + Sync + 'static,
        ) -> Result<StagedUpload, StorageError> {
            upload_staged_file(
                &self.db_path(),
                &self.staging,
                self.transport.as_ref(),
                &self.key,
                &self.channel,
                claim,
                200,
                Arc::new(|_| {}),
                Arc::new(abort),
            )
            .await
        }

        async fn download(&self, id: &str) -> Vec<u8> {
            let dest = self.dir.join("hasil");
            download_file_decrypted_with_progress(
                &self.db_path(),
                self.transport.as_ref(),
                &self.key,
                &self.channel,
                id,
                &dest,
                Arc::new(|_| {}),
                Arc::new(|| false),
            )
            .await
            .unwrap();
            fs::read(dest).unwrap()
        }

        fn disk_bytes(&self) -> u64 {
            subdirs(self.staging.dir())
                .iter()
                .map(|d| dir_size(d))
                .sum()
        }
    }

    impl Drop for Vault {
        fn drop(&mut self) {
            // Windows menolak menghapus database yang masih terbuka.
            self.db = VaultDb::open_in_memory().unwrap();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn random(len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        rand::fill(&mut bytes[..]);
        bytes
    }

    fn content(file: &Arc<StagedFile>) -> Vec<u8> {
        let mut bytes = Vec::new();
        file.reader().read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn scattered_writes_and_resizes_behave_like_a_normal_file() {
        let mut vault = Vault::new();
        let file = vault.create("acak.bin");
        let mut model = Vec::new();
        for step in 0..150 {
            let offset = rand::random_range(0..3 * SEG);
            if step % 10 == 9 {
                file.set_len(offset as u64).unwrap();
                model.resize(offset, 0);
            } else {
                let len = [1, 700, 65_536, SLOT_SIZE][step % 4];
                let offset = if step % 3 == 0 {
                    offset - offset % SLOT_SIZE
                } else {
                    offset
                };
                let bytes = random(len);
                file.write_at(&bytes, offset as u64).unwrap();
                model.resize(model.len().max(offset + len), 0);
                model[offset..offset + len].copy_from_slice(&bytes);
            }
        }
        assert!(content(&file) == model);
        assert_eq!(file.size(), model.len() as u64);
        let id = file.node_id().to_owned();
        vault.close(&file);
        assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());

        // Dibuka lagi setelah aplikasi dimulai ulang.
        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());
        assert!(content(&vault.get(&id)) == model);
    }

    #[test]
    fn staged_data_is_encrypted_and_tampering_is_detected() {
        let mut vault = Vault::new();
        let secret = b"rahasia sekali ".repeat(200_000);
        let id = vault.add("rahasia.txt", &secret);
        let path = vault.dir.join("staging").join(&id).join("0.seg");
        let mut raw = fs::read(&path).unwrap();
        assert!(!raw.windows(15).any(|w| w == b"rahasia sekali "));

        // Menukar dua blok yang masing-masing sah tetap ketahuan.
        let (first, rest) = raw.split_at_mut(SLOT_ON_DISK as usize);
        first.swap_with_slice(&mut rest[..SLOT_ON_DISK as usize]);
        fs::write(&path, &raw).unwrap();
        vault.staging.lock();
        let mut out = [0u8; 8];
        let err = vault.get(&id).read_at(&mut out, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn small_files_stay_small_on_disk() {
        let mut vault = Vault::new();
        vault.add("kecil.txt", b"halo");
        assert!(vault.staging.used_bytes() < 100);
    }

    #[tokio::test]
    async fn uploaded_files_download_with_the_right_hash_at_every_size() {
        let mut vault = Vault::new();
        for size in [
            1,
            SLOT_SIZE,
            SEG,
            SEG + 1,
            2 * SEG,
            3 * SEG + 5,
            7 * SEG - 1,
        ] {
            let bytes = random(size);
            let id = vault.add(&format!("{size}.bin"), &bytes);
            let done = vault.upload(&vault.claim(&id), || false).await.unwrap();
            assert_eq!(done.hash, *blake3::hash(&bytes).as_bytes(), "{size}");
            assert!(!done.deduplicated);
            assert!(vault.download(&id).await == bytes, "{size}");
        }
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
    }

    #[tokio::test]
    async fn a_file_larger_than_the_free_space_leaves_while_it_is_being_written() {
        let mut vault = Vault::new();
        let bytes = random(6 * SEG + 1000);
        let file = vault.create("besar.iso");
        let id = file.node_id().to_owned();
        assert!(matches!(
            vault.staging.claim(&vault.db, &vault.key, &id).unwrap(),
            ClaimOutcome::Busy
        ));
        file.start_rolling();
        let claim = vault.claim(&id);
        let db_path = vault.db_path();
        let write = async {
            let mut most = 0;
            for (index, chunk) in bytes.chunks(SLOT_SIZE).enumerate() {
                file.write_at(chunk, (index * SLOT_SIZE) as u64).unwrap();
                while file.can_free_space() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                most = most.max(vault.staging.used_bytes());
            }
            // Header di awal file masih bisa ditulis ulang, tetapi segmen yang
            // sudah berangkat tidak.
            file.write_at(b"HEADER", 0).unwrap();
            assert!(file.write_at(b"x", SEGMENT_SIZE).is_err());
            assert!(file.set_len(SEGMENT_SIZE).is_err());
            let mut out = [0u8; 4];
            assert_eq!(
                file.read_at(&mut out, SEGMENT_SIZE).unwrap(),
                StagedRead::Uploaded
            );
            let mut db = VaultDb::open(&db_path).unwrap();
            assert!(vault.staging.end_write(&file, &mut db, 100).unwrap());
            most
        };
        let (most, done) = tokio::join!(write, vault.upload(&claim, || false));
        assert!(most <= 3 * SEGMENT_SIZE, "{most}");

        let mut expected = bytes.clone();
        expected[..6].copy_from_slice(b"HEADER");
        assert_eq!(done.unwrap().hash, *blake3::hash(&expected).as_bytes());
        assert!(vault.download(&id).await == expected);
        assert!(!file.begin_write());
    }

    #[tokio::test]
    async fn an_interrupted_upload_continues_after_a_restart() {
        let mut vault = Vault::new();
        let bytes = random(3 * SEG + 10);
        let id = vault.add("lanjut.bin", &bytes);
        let claim = vault.claim(&id);
        let file = Arc::clone(claim.file());
        let stop = move || !file.state().uploaded.is_empty();
        assert!(vault.upload(&claim, stop).await.is_err());
        drop(claim);

        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        vault.staging.recover(&mut vault.db, 300).unwrap();
        let done = vault.upload(&vault.claim(&id), || false).await.unwrap();
        assert_eq!(done.hash, *blake3::hash(&bytes).as_bytes());
        assert!(vault.download(&id).await == bytes);
        assert_eq!(vault.db.get_file_extents(&id).unwrap().len(), 4);
    }

    #[tokio::test]
    async fn small_files_share_one_blob_and_photos_get_a_thumbnail() {
        let mut vault = Vault::new();
        let mut photo = Vec::new();
        image::RgbImage::new(40, 30)
            .write_to(&mut io::Cursor::new(&mut photo), image::ImageFormat::Png)
            .unwrap();
        let known = random(5000);
        let old = vault.add("lama.bin", &known);
        vault.upload(&vault.claim(&old), || false).await.unwrap();

        let contents = [photo, random(SLOT_SIZE + 9), b"teks".to_vec(), known];
        let names = ["foto.png", "b.bin", "c.txt", "salinan.bin"];
        let ids: Vec<_> = names
            .iter()
            .zip(&contents)
            .map(|(name, bytes)| vault.add(name, bytes))
            .collect();
        let claims: Vec<_> = ids.iter().map(|id| vault.claim(id)).collect();
        let inputs: Vec<_> = claims
            .iter()
            .map(|claim| PackfileInput {
                local_path: PathBuf::new(),
                staged: Some(Arc::clone(claim.file())),
                parent_id: None,
                file_name: String::new(),
                mime_type: None,
            })
            .collect();
        let done = upload_packfile_batch_streaming(
            &vault.db_path(),
            &vault.staging,
            vault.transport.as_ref(),
            &vault.key,
            &vault.channel,
            &inputs,
            DEFAULT_PACKFILE_TARGET_BYTES,
            300,
            Arc::new(|_| {}),
            Arc::new(|| false),
        )
        .await
        .unwrap();
        assert_eq!((done.blobs_uploaded, done.deduplicated_count), (1, 1));
        for (id, bytes) in ids.iter().zip(&contents) {
            assert!(vault.download(id).await == *bytes);
        }
        let node = vault.db.get_node(&ids[0]).unwrap().unwrap();
        assert_eq!(node.mime_type.as_deref(), Some("image/png"));
        assert!(vault.db.get_thumbnail(&ids[0]).unwrap().is_some());
        assert_eq!(vault.db.list_children(None).unwrap().len(), 5);
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
    }

    #[test]
    fn a_failed_upload_waits_before_it_is_tried_again() {
        let mut vault = Vault::new();
        let id = vault.create("a.bin").node_id().to_owned();
        let ensure = |now, retry_before| {
            let job = new_staged_job(&id, "a.bin", 9, now);
            let active = vault.db.ensure_staged_upload(&job, retry_before).unwrap();
            (active, vault.db.list_transfer_jobs(10).unwrap())
        };
        let finish = |status, now| {
            let job = &vault.db.list_transfer_jobs(10).unwrap()[0].id;
            vault
                .db
                .update_transfer_job(job, status, 0, 9, None, None, now)
                .unwrap();
        };
        let (_, first) = ensure(100, 85);
        assert_eq!(ensure(101, 86), (true, first.clone()));
        finish(TransferStatus::Failed, 110);
        let (active, jobs) = ensure(112, 97);
        assert!(active && jobs.len() == 1 && jobs[0].status == TransferStatus::Failed);
        let (active, jobs) = ensure(130, 115);
        assert!(active && jobs.len() == 1 && jobs[0].status == TransferStatus::Queued);
        assert_ne!(jobs[0].id, first[0].id);
        finish(TransferStatus::Paused, 131);
        assert!(!ensure(200, 185).0);
    }

    #[tokio::test]
    async fn the_transfer_worker_uploads_what_the_drive_received() {
        let mut vault = Vault::new();
        // Di atas batas packfile, jadi berjalan sebagai unggahan tersendiri.
        let large = random(crate::packfile::PACKFILE_FILE_THRESHOLD_BYTES as usize + 1);
        let contents = [
            b"satu".to_vec(),
            large,
            b"tiga".to_vec(),
            b"dihapus".to_vec(),
        ];
        let ids: Vec<_> = ["a.txt", "b.bin", "c.txt", "d.txt"]
            .iter()
            .zip(&contents)
            .map(|(name, bytes)| vault.add(name, bytes))
            .collect();
        vault
            .staging
            .queue_uploads(&mut vault.db, 200, 200)
            .unwrap();
        vault.staging.discard(&mut vault.db, &ids[3], 200).unwrap();
        // Sedang dipegang unggahan lain: ditunggu, bukan dilewatkan.
        let claim = vault.claim(&ids[0]);
        let free_later = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(claim);
        });

        let (events, _events) = async_channel::unbounded();
        let (internal, _internal) = async_channel::unbounded();
        let uploaded = tokio::time::timeout(
            Duration::from_secs(60),
            crate::run_transfer_worker(
                vault.db_path(),
                RootKey::from_bytes(*vault.key.as_bytes()),
                vault.channel.clone(),
                vault.transport.clone(),
                Arc::new(crate::BotWorkerPool::new()),
                Arc::clone(&vault.staging),
                crate::TransferControl::new(),
                Arc::default(),
                events,
                internal,
            ),
        )
        .await
        .unwrap();
        assert!(uploaded);
        free_later.await.unwrap();
        for (id, bytes) in ids.iter().zip(&contents).take(3) {
            assert!(vault.download(id).await == *bytes);
        }
        assert!(vault.db.get_node(&ids[3]).unwrap().is_none());
        let jobs = vault.db.list_transfer_jobs(10).unwrap();
        assert_eq!(jobs.len(), 4);
        for job in jobs {
            let expected = match job.node_id == Some(ids[3].clone()) {
                true => TransferStatus::Cancelled,
                false => TransferStatus::Completed,
            };
            assert_eq!(job.status, expected);
        }
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
    }

    #[tokio::test]
    async fn an_identical_file_is_not_uploaded_twice() {
        let mut vault = Vault::new();
        let bytes = random(SEG + 1);
        let first = vault.add("a.bin", &bytes);
        vault.upload(&vault.claim(&first), || false).await.unwrap();
        let second = vault.add("b.bin", &bytes);
        let done = vault.upload(&vault.claim(&second), || false).await.unwrap();
        assert!(done.deduplicated);
        let blobs = |id: &str| -> Vec<_> {
            let extents = vault.db.get_file_extents(id).unwrap();
            extents.iter().map(|extent| extent.blob_id).collect()
        };
        assert_eq!(blobs(&first), blobs(&second));
        assert!(vault.download(&second).await == bytes);
    }

    #[tokio::test]
    async fn interrupted_copies_are_discarded_but_finished_files_are_kept() {
        let mut vault = Vault::new();
        let kept = vault.add("selesai.bin", b"penting");
        let file = vault.create("putus.bin");
        let cut = file.node_id().to_owned();
        file.write_at(&random(3 * SEG), 0).unwrap();
        file.start_rolling();
        let claim = vault.claim(&cut);
        let sent = Arc::clone(claim.file());
        let stop = move || !sent.state().uploaded.is_empty();
        assert!(vault.upload(&claim, stop).await.is_err());
        drop((claim, file));

        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        vault.staging.recover(&mut vault.db, 300).unwrap();
        assert!(vault.db.get_node(&cut).unwrap().is_none());
        // Segmen yang telanjur terkirim ikut dibersihkan dari Telegram.
        assert_eq!(vault.db.count_pending_telegram_deletes().unwrap(), 1);
        assert_eq!(content(&vault.get(&kept)), b"penting");
        assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());
    }

    #[tokio::test]
    async fn purging_a_file_during_its_upload_stops_it_cleanly() {
        let mut vault = Vault::new();
        let id = vault.add("hapus.bin", &random(2 * SEG));
        let claim = vault.claim(&id);
        vault
            .db
            .purge_nodes(std::slice::from_ref(&id), 300)
            .unwrap();
        assert!(vault.upload(&claim, || false).await.is_err());
        assert_eq!(vault.db.count_pending_telegram_deletes().unwrap(), 1);
        drop(claim);
        vault
            .staging
            .queue_uploads(&mut vault.db, 300, 300)
            .unwrap();
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
    }

    #[test]
    fn only_finished_files_with_real_names_are_queued() {
        let mut vault = Vault::new();
        let id = vault.add("laporan.docx", b"isi");
        let temp = vault.add("~$laporan.docx", b"kunci");
        let empty = vault.add("kosong.txt", b"");
        let _open = vault.create("masih-ditulis.bin");
        let queue = |vault: &mut Vault, before| {
            let queued = vault.staging.queue_uploads(&mut vault.db, before, 300);
            queued.unwrap()
        };
        assert_eq!(queue(&mut vault, 99), 0);
        assert_eq!(queue(&mut vault, 100), 1);
        assert_eq!(queue(&mut vault, 100), 0);
        let jobs = vault.db.list_transfer_jobs(10).unwrap();
        assert_eq!(jobs[0].node_id.as_deref(), Some(id.as_str()));
        assert!(!vault.db.is_staged(&empty).unwrap());

        // Aplikasi mengganti nama file sementaranya menjadi nama akhir.
        vault
            .db
            .relocate_node(&temp, None, "final.docx", None, 300)
            .unwrap();
        assert_eq!(queue(&mut vault, 100), 1);

        // Dibuka untuk ditulis lagi: job lamanya ditarik.
        vault.open(&id).begin_change(&mut vault.db, 200).unwrap();
        assert_eq!(vault.db.list_transfer_jobs(10).unwrap().len(), 1);
        assert_eq!(queue(&mut vault, 100), 0);
    }

    #[tokio::test]
    async fn edits_keep_the_old_version_and_upload_only_what_changed() {
        let mut vault = Vault::new();
        let mut model = random(4 * SEG + 1000);
        let old = model.clone();
        let id = vault.uploaded("besar.bin", &old).await;
        let before = vault.db.get_node(&id).unwrap().unwrap();
        assert_eq!(vault.db.vault_stats().unwrap().telegram_blob_count, 5);

        // Dibuka untuk ditulis tetapi tidak diubah: tidak terjadi apa-apa.
        let file = vault.open(&id);
        assert!(!vault.staging.end_write(&file, &mut vault.db, 200).unwrap());
        assert!(!vault.db.is_staged(&id).unwrap());

        // Tulisan kecil di segmen ke-2, melintasi batas slot.
        let file = vault.open(&id);
        let at = SEG + SLOT_SIZE - 3;
        vault.write(&file, b"BERUBAH", at as u64).await;
        model[at..at + 7].copy_from_slice(b"BERUBAH");
        assert!(vault.view(&file).await == model);
        // Hanya dua slot yang tersimpan di komputer.
        assert!(vault.staging.used_bytes() <= 2 * SLOT_ON_DISK);
        vault.close(&file);

        // Sampai selesai diunggah, aplikasi tetap memakai isi lama.
        assert!(vault.download(&id).await == old);
        assert_eq!(
            vault.db.get_node(&id).unwrap().unwrap().blake3_hash,
            before.blake3_hash
        );
        // Unggahan dilanjutkan setelah aplikasi dimulai ulang.
        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        vault.staging.recover(&mut vault.db, 300).unwrap();
        let claim = vault.claim(&id);
        let done = vault.upload(&claim, || false).await.unwrap();
        assert_eq!(done.hash, *blake3::hash(&model).as_bytes());
        assert!(vault.download(&id).await == model);
        assert_eq!(vault.db.vault_stats().unwrap().telegram_blob_count, 6);
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));

        // Isi lama utuh di Sampah dan bisa dipulihkan.
        let [version] = &vault.versions()[..] else {
            panic!("harus ada satu versi lama");
        };
        assert_eq!(
            (&version.name, version.size_bytes, version.modified_at),
            (&before.name, before.size_bytes, before.modified_at)
        );
        vault.db.restore_node(&version.id, 300).unwrap();
        assert!(vault.download(&version.id).await == old);

        // Menghapus versi lama tidak menyentuh blob yang masih dipakai versi baru.
        vault
            .db
            .purge_nodes(std::slice::from_ref(&version.id), 300)
            .unwrap();
        assert_eq!(vault.deletes(), 1);
        assert!(vault.download(&id).await == model);
    }

    #[tokio::test]
    async fn scattered_edits_of_an_old_file_behave_like_a_normal_file() {
        for round in 0..6 {
            let mut vault = Vault::new();
            let mut model = random(2 * SEG + rand::random_range(0..SEG));
            let id = vault.uploaded("acak.bin", &model).await;
            let file = vault.open(&id);
            for step in 0..25 {
                let offset = rand::random_range(0..3 * SEG);
                if step % 8 == 7 - round {
                    file.begin_change(&mut vault.db, 200).unwrap();
                    file.set_len(offset as u64).unwrap();
                    model.resize(offset, 0);
                } else {
                    let bytes = random([1, 700, 65_536, SLOT_SIZE][step % 4]);
                    vault.write(&file, &bytes, offset as u64).await;
                    model.resize(model.len().max(offset + bytes.len()), 0);
                    model[offset..offset + bytes.len()].copy_from_slice(&bytes);
                }
                if step % 5 == 0 {
                    assert!(vault.view(&file).await == model, "{round} {step}");
                }
            }
            vault.close(&file);
            vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
            assert!(vault.view(&vault.get(&id)).await == model, "{round}");
            let claim = vault.claim(&id);
            let done = vault.upload(&claim, || false).await.unwrap();
            assert_eq!(done.hash, *blake3::hash(&model).as_bytes());
            assert!(vault.download(&id).await == model, "{round}");
        }
    }

    #[tokio::test]
    async fn an_interrupted_edit_leaves_the_old_file_alone() {
        let mut vault = Vault::new();
        let old = random(2 * SEG);
        let id = vault.uploaded("penting.bin", &old).await;
        let before = vault.db.get_node(&id).unwrap().unwrap();
        let file = vault.open(&id);
        file.begin_change(&mut vault.db, 200).unwrap();
        file.set_len(0).unwrap();
        vault.write(&file, b"setengah", 0).await;
        vault.db.set_node_times(&id, None, Some(999)).unwrap();
        drop(file);

        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        vault.staging.recover(&mut vault.db, 300).unwrap();
        assert_eq!(vault.db.get_node(&id).unwrap().unwrap(), before);
        assert!(vault.download(&id).await == old);
        assert!(vault.versions().is_empty());
        assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));

        // Terputus saat ditulis ulang setelah pernah selesai: tidak dibuang.
        let kept = vault.add("baru.txt", b"sudah selesai");
        let file = vault.open(&kept);
        vault.write(&file, b"S", 0).await;
        file.flush().unwrap();
        drop(file);
        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        vault.staging.recover(&mut vault.db, 300).unwrap();
        assert_eq!(content(&vault.get(&kept)), b"Sudah selesai");
        assert_eq!(
            vault
                .staging
                .queue_uploads(&mut vault.db, 300, 300)
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn saving_again_during_the_upload_replaces_it() {
        let mut vault = Vault::new();
        let id = vault.uploaded("kerja.bin", &random(3 * SEG)).await;
        let mut second = random(3 * SEG);
        let file = vault.open(&id);
        vault.write(&file, &second, 0).await;
        vault.close(&file);

        // Satu segmen sudah terkirim saat aplikasi menyimpan lagi.
        let claim = vault.claim(&id);
        let sent = Arc::clone(claim.file());
        let stop = move || !sent.state().uploaded.is_empty();
        assert!(vault.upload(&claim, stop).await.is_err());
        let file = vault.open(&id);
        vault.write(&file, b"SIMPAN LAGI", 0).await;
        second[..11].copy_from_slice(b"SIMPAN LAGI");
        assert!(vault.view(&file).await == second);
        // Unggahan yang masih berjalan tidak boleh menyelesaikan versi lamanya.
        assert!(vault.upload(&claim, || false).await.is_err());
        drop(claim);
        vault.close(&file);
        assert_eq!(vault.deletes(), 1);

        let claim = vault.claim(&id);
        vault.upload(&claim, || false).await.unwrap();
        assert!(vault.download(&id).await == second);
        assert_eq!(vault.versions().len(), 1);

        // Selesai diunggah selagi masih dipegang aplikasi, lalu diubah lagi.
        let file = vault.open(&id);
        vault.write(&file, b"tiga", 0).await;
        vault.close(&file);
        let holder = vault.open(&id);
        let claim = vault.claim(&id);
        vault.upload(&claim, || false).await.unwrap();
        drop(claim);
        vault.write(&holder, b"EMPAT", 0).await;
        second[..5].copy_from_slice(b"EMPAT");
        assert!(vault.view(&holder).await == second);
        vault.close(&holder);
        let claim = vault.claim(&id);
        vault.upload(&claim, || false).await.unwrap();
        assert!(vault.download(&id).await == second);
        assert_eq!(vault.versions().len(), 3);
    }

    #[tokio::test]
    async fn only_the_newest_old_versions_are_kept() {
        let mut vault = Vault::new();
        let id = vault.uploaded("catatan.txt", b"versi 0").await;
        // Menyimpan tanpa perubahan bukan versi baru.
        vault.save(&id, b"versi 0").await;
        assert!(vault.versions().is_empty() && vault.deletes() == 0);
        for number in 1..=7 {
            vault.save(&id, format!("versi {number}").as_bytes()).await;
        }
        let versions = vault.versions();
        assert_eq!((versions.len(), vault.deletes()), (5, 2));
        let mut kept = Vec::new();
        for version in &versions {
            let node = vault.db.restore_node(&version.id, 300).unwrap();
            kept.push(String::from_utf8(vault.download(&node.id).await).unwrap());
        }
        kept.sort();
        assert_eq!(
            kept,
            ["versi 2", "versi 3", "versi 4", "versi 5", "versi 6"]
        );
        assert_eq!(vault.download(&id).await, b"versi 7");

        // Aplikasi yang menyimpan lewat file baru + ganti nama ikut dihitung.
        let mut current = id;
        for number in 10..18 {
            let bytes = format!("versi {number}");
            let next = vault.uploaded("x.tmp", bytes.as_bytes()).await;
            vault
                .db
                .relocate_node(&next, None, "catatan.txt", Some(&current), 400)
                .unwrap();
            current = next;
        }
        assert_eq!(vault.versions().len(), 5);
        // Yang sudah dipulihkan pengguna tidak ikut terhapus.
        for version in &versions {
            assert!(vault.db.get_node(&version.id).unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn small_edits_go_through_a_shared_blob_too() {
        let mut vault = Vault::new();
        let (one, two) = (
            vault.uploaded("satu.txt", b"isi satu lama").await,
            vault.uploaded("dua.txt", b"isi dua lama").await,
        );
        for id in [&one, &two] {
            let file = vault.open(id);
            vault.write(&file, b"ISI", 0).await;
            vault.close(&file);
        }
        // Setelah dimulai ulang, bagian lama harus diunduh dulu.
        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        let claims = [vault.claim(&one), vault.claim(&two)];
        let inputs = claims.each_ref().map(|claim| PackfileInput {
            local_path: PathBuf::new(),
            staged: Some(Arc::clone(claim.file())),
            parent_id: None,
            file_name: String::new(),
            mime_type: None,
        });
        // File kedua disimpan lagi selagi paketnya diunggah.
        let again = vault.open(&two);
        vault.write(&again, b"LAGI", 0).await;
        let db_path = vault.db_path();
        let sent = upload_packfile_batch_streaming(
            &db_path,
            &vault.staging,
            vault.transport.as_ref(),
            &vault.key,
            &vault.channel,
            &inputs,
            DEFAULT_PACKFILE_TARGET_BYTES,
            200,
            Arc::new(|_| {}),
            Arc::new(|| false),
        );
        sent.await.unwrap();
        assert_eq!(vault.download(&one).await, b"ISI satu lama");
        assert_eq!(vault.download(&two).await, b"isi dua lama");
        assert_eq!(vault.view(&again).await, b"LAGIdua lama");
        assert_eq!(vault.versions().len(), 1);
    }

    #[tokio::test]
    async fn index_backups_keep_the_old_content_of_files_being_edited() {
        let mut vault = Vault::new();
        let id = vault.uploaded("surat.txt", b"isi lama").await;
        let before = vault.db.get_node(&id).unwrap().unwrap();
        let file = vault.open(&id);
        vault.write(&file, b"isi baru yang panjang", 0).await;
        vault.close(&file);
        vault.db.set_node_times(&id, None, Some(999)).unwrap();
        let copy = vault.dir.join("snapshot.db");
        vault.db.vacuum_into(&copy).unwrap();
        let snapshot = VaultDb::open(&copy).unwrap();
        snapshot.sanitize_for_snapshot().unwrap();
        assert_eq!(snapshot.get_node(&id).unwrap().unwrap(), before);
        assert!(!snapshot.is_staged(&id).unwrap());
        assert_eq!(snapshot.get_file_extents(&id).unwrap().len(), 1);
    }

    #[test]
    fn drive_backlog_separates_open_waiting_and_failed_files() {
        let mut vault = Vault::new();
        assert_eq!(vault.db.drive_backlog().unwrap(), DriveBacklog::default());
        let saved = vault.add("laporan.docx", b"isi");
        // File kunci Office tidak pernah diunggah, jadi tidak ditunggu.
        vault.add("~$laporan.docx", b"kunci");
        let open = vault.create("menyalin.bin");
        open.write_at(b"isi", 0).unwrap();
        let backlog = vault.db.drive_backlog().unwrap();
        assert_eq!((backlog.writing, backlog.waiting), (1, 1));
        assert_eq!(backlog.failed, 0);

        vault.close(&open);
        vault
            .staging
            .queue_uploads(&mut vault.db, 300, 300)
            .unwrap();
        let jobs = vault.db.list_transfer_jobs(10).unwrap();
        let job = jobs
            .iter()
            .find(|job| job.node_id.as_deref() == Some(saved.as_str()))
            .unwrap();
        vault
            .db
            .update_transfer_job(&job.id, TransferStatus::Failed, 0, 3, None, None, 300)
            .unwrap();
        assert_eq!(
            vault.db.drive_backlog().unwrap(),
            DriveBacklog {
                writing: 0,
                waiting: 2,
                failed: 1,
            }
        );

        vault.db.retry_failed_drive_uploads(301).unwrap();
        assert_eq!(vault.db.drive_backlog().unwrap().failed, 0);
        let job = vault.db.get_transfer_job(&job.id).unwrap().unwrap();
        assert_eq!(job.status, TransferStatus::Queued);

        // Ditulis lagi setelah selesai: dihitung sebagai masih ditulis.
        vault.open(&saved).begin_change(&mut vault.db, 400).unwrap();
        let backlog = vault.db.drive_backlog().unwrap();
        assert_eq!((backlog.writing, backlog.waiting), (1, 1));
        assert_eq!(backlog.failed, 0);
    }

    #[test]
    fn index_backups_leave_out_files_that_are_only_on_this_computer() {
        let mut vault = Vault::new();
        let folder = vault.db.create_folder(None, "Folder", 100).unwrap();
        vault.add("lokal.bin", b"isi");
        let copy = vault.dir.join("snapshot.db");
        vault.db.vacuum_into(&copy).unwrap();
        let snapshot = VaultDb::open(&copy).unwrap();
        snapshot.sanitize_for_snapshot().unwrap();
        let ids: Vec<_> = snapshot
            .list_children(None)
            .unwrap()
            .into_iter()
            .map(|node| node.id)
            .collect();
        assert_eq!(ids, [folder.id]);
        assert_eq!(vault.db.list_children(None).unwrap().len(), 2);
    }
}
