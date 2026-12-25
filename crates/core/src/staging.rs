//! Penampungan lokal untuk file yang ditulis lewat drive virtual sebelum sampai
//! di Telegram.
//!
//! Isi file dipecah per segmen [`SEGMENT_SIZE`] dan selalu terenkripsi di disk;
//! plaintext hanya ada di RAM. Satu segmen menjadi satu blob Telegram, lalu
//! segmen lokalnya dihapus. Karena itu file yang lebih besar dari sisa disk tetap
//! bisa disalin: segmen awal berangkat selagi segmen berikutnya masih ditulis.

use std::collections::{BTreeSet, HashMap};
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
use crate::db::{DbError, TransferDirection, TransferJobRecord, TransferStatus, VaultDb};
use crate::storage::{StorageError, encrypt_and_upload_stream_slice};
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

#[derive(Default)]
struct State {
    size: u64,
    /// Byte yang sudah ditulis berurutan dari awal.
    contiguous: u64,
    writers: u32,
    uploading: bool,
    /// Segmen boleh berangkat walau file masih ditulis.
    rolling: bool,
    /// Segmen yang sedang diunggah selagi file masih ditulis.
    leaving: Option<u32>,
    /// Segmen yang sudah berada di Telegram.
    uploaded: BTreeSet<u32>,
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
        let mut files = self.files();
        if let Some(file) = files.get(node_id) {
            return Ok(Some(Arc::clone(file)));
        }
        if !db.is_staged(node_id)? {
            return Ok(None);
        }
        let size = db.get_node(node_id)?.map_or(0, |node| node.size_bytes);
        let uploaded = db.get_file_extents(node_id)?;
        let file = Arc::new(StagedFile {
            node_id: node_id.to_owned(),
            dir: self.dir.join(node_id),
            key: staging_key(root_key, node_id),
            used: Arc::clone(&self.used),
            state: Mutex::new(State {
                size,
                contiguous: size,
                uploaded: uploaded.iter().map(|extent| extent.extent_index).collect(),
                ..State::default()
            }),
        });
        files.insert(node_id.to_owned(), Arc::clone(&file));
        Ok(Some(file))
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
        if state.uploading || (state.writers > 0 && !state.rolling) {
            return Ok(ClaimOutcome::Busy);
        }
        state.uploading = true;
        drop(state);
        Ok(ClaimOutcome::Ready(UploadClaim(file)))
    }

    /// Membuang file yang belum pernah selesai ditulis, termasuk segmen yang
    /// telanjur berada di Telegram.
    pub fn discard(&self, db: &mut VaultDb, node_id: &str, now: i64) -> Result<(), DbError> {
        db.purge_nodes(&[node_id.to_owned()], now)?;
        self.forget(node_id);
        Ok(())
    }

    /// Membuang salinan yang terputus karena drive dilepas saat file ditulis.
    pub fn discard_open_files(&self, db: &mut VaultDb, now: i64) {
        let open: Vec<_> = self
            .files()
            .values()
            .filter(|file| file.state().writers > 0)
            .map(|file| file.node_id.clone())
            .collect();
        for node_id in open {
            if let Err(err) = self.discard(db, &node_id, now) {
                tracing::warn!(?err, "failed to discard an interrupted file");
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

    /// Dipanggil saat aplikasi mulai: membuang salinan yang terputus karena
    /// aplikasi berhenti.
    pub fn recover(&self, db: &mut VaultDb, now: i64) -> Result<(), DbError> {
        for node_id in db.unfinished_staged_files()? {
            self.discard(db, &node_id, now)?;
        }
        self.sweep(db)
    }

    /// Menghapus penampungan milik file yang sudah dihapus permanen.
    fn sweep(&self, db: &VaultDb) -> Result<(), DbError> {
        // Folder didaftar lebih dulu: baris database selalu dibuat sebelum
        // foldernya, jadi file yang baru dibuat tidak mungkin ikut terhapus.
        for dir in subdirs(&self.dir) {
            if let Some(node_id) = dir.file_name().and_then(|name| name.to_str())
                && !db.is_staged(node_id)?
            {
                self.forget(node_id);
            }
        }
        Ok(())
    }

    /// Menghapus isi lokal `node_id`.
    fn forget(&self, node_id: &str) {
        let file = self.files().remove(node_id);
        let mut state = file.as_ref().map(|file| file.state());
        if let Some(state) = state.as_mut() {
            state.discarded = true;
            state.hot = None;
        }
        remove_dir(&self.dir.join(node_id), &self.used);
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
                db.finish_staged_file(&node.id, &hash, &mime_of(&node.name), &[])?;
                self.files().remove(&node.id);
                continue;
            }
            db.insert_transfer_job(&new_staged_job(&node.id, &node.name, node.size_bytes, now))?;
            queued += 1;
        }
        Ok(queued)
    }

    /// Dipanggil setelah seluruh isi `file` tercatat di database.
    pub(crate) fn finish(&self, file: &StagedFile) {
        let mut state = file.state();
        state.finished = true;
        state.hot = None;
        remove_dir(&file.dir, &file.used);
        drop(state);
        self.files().remove(&file.node_id);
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

    /// Mendaftarkan penulis baru; `false` bila file sedang atau sudah diunggah.
    pub fn begin_write(&self) -> bool {
        let mut state = self.state();
        if state.uploading || state.finished || state.discarded || !state.uploaded.is_empty() {
            return false;
        }
        state.writers += 1;
        true
    }

    /// Melepas satu penulis. `true` bila itu yang terakhir dan isinya sudah aman
    /// di disk.
    pub fn end_write(&self) -> io::Result<bool> {
        let mut state = self.state();
        let flushed = self.flush_hot(&mut state);
        state.writers = state.writers.saturating_sub(1);
        flushed?;
        Ok(state.writers == 0 && !state.discarded)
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
            if state.finished || state.uploaded.contains(&segment_of(at)) {
                if done == 0 {
                    return Ok(StagedRead::Uploaded);
                }
                break;
            }
            let (slot, in_slot) = locate(at);
            let left = usize::try_from(state.size - at).unwrap_or(usize::MAX);
            let len = (buf.len() - done).min(SLOT_SIZE - in_slot).min(left);
            let data = &self.load_hot(&mut state, slot)?.data;
            let stored = data.len().saturating_sub(in_slot).min(len);
            let out = &mut buf[done..done + len];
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
            let mut data = self.load_slot(slot)?;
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
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "this part of the file has already been uploaded",
            ));
        }
        Ok(())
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
                data: self.load_slot(slot)?,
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

    /// Isi satu slot; kosong bila belum pernah ditulis.
    fn load_slot(&self, slot: u64) -> io::Result<Zeroizing<Vec<u8>>> {
        let mut file = match File::open(self.segment_path((slot / SLOTS_PER_SEGMENT) as u32)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Zeroizing::default()),
            file => file?,
        };
        let start = (slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK;
        if start >= file.metadata()?.len() {
            return Ok(Zeroizing::default());
        }
        file.seek(SeekFrom::Start(start))?;
        let mut header = [0u8; SLOT_HEADER];
        file.read_exact(&mut header)?;
        if header == [0u8; SLOT_HEADER] {
            return Ok(Zeroizing::default());
        }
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
            .map(Zeroizing::new)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "staged data is damaged"))
    }

    /// Hash satu segmen, siap digabung dengan segmen lain. Untuk file satu segmen
    /// ini sudah hash akhirnya.
    fn hash_segment(self: &Arc<Self>, segment: u32) -> io::Result<ChainingValue> {
        let (start, size) = (u64::from(segment) * SEGMENT_SIZE, self.size());
        let mut reader = self.reader();
        reader.seek(SeekFrom::Start(start))?;
        let mut reader = reader.take(SEGMENT_SIZE);
        let mut hasher = Hasher::new();
        hasher.set_input_offset(start);
        let mut buf = Zeroizing::new(vec![0u8; SLOT_SIZE]);
        loop {
            match reader.read(&mut buf)? {
                0 => break,
                len => hasher.update(&buf[..len]),
            };
        }
        Ok(if size <= SEGMENT_SIZE {
            *hasher.finalize().as_bytes()
        } else {
            hasher.finalize_non_root()
        })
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
            StagedRead::Uploaded => Err(io::Error::other("staged data is no longer local")),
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
    let mut range = if state.writers > 0 {
        1..(state.contiguous / SEGMENT_SIZE) as u32
    } else {
        0..segment_count(state.size)
    };
    range.find(|segment| !state.uploaded.contains(segment))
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
    let mut hashes = VaultDb::open_existing(db_path)?.staged_segment_hashes(node_id)?;
    let mut looked_for_duplicate = false;

    loop {
        if should_abort() {
            return Err(CANCELLED);
        }
        let (segment, writing, size, untouched) = {
            let mut state = file.state();
            if state.discarded {
                return Err(CANCELLED);
            }
            let segment = next_segment(&state);
            let writing = state.writers > 0;
            state.leaving = segment.filter(|_| writing);
            (segment, writing, state.size, state.uploaded.is_empty())
        };

        if !writing && untouched && !looked_for_duplicate {
            looked_for_duplicate = true;
            let (source, abort) = (Arc::clone(file), Arc::clone(&should_abort));
            hashes = blocking(move || {
                let hash = |segment| match abort() {
                    true => Err(CANCELLED),
                    false => Ok((segment, source.hash_segment(segment)?)),
                };
                (0..segment_count(size)).map(hash).collect()
            })
            .await?;
            let hash = file_hash(node_id, &hashes, size)?;
            let mut db = VaultDb::open_existing(db_path)?;
            store_staged_thumbnail(&db, root_key, file, now);
            if let Some(source) = db.find_active_file_by_hash(&hash)? {
                let mime = staged_mime(&db, node_id)?;
                db.finish_staged_as_copy(node_id, &source.id, &hash, &mime)?;
                staging.finish(file);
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
            let mut db = VaultDb::open_existing(db_path)?;
            let mime = staged_mime(&db, node_id)?;
            if !db.finish_staged_file(node_id, &hash, &mime, &[])? {
                return Err(CANCELLED);
            }
            staging.finish(file);
            return Ok(StagedUpload {
                hash,
                deduplicated: false,
            });
        };

        let hash = match hashes.get(&segment) {
            Some(hash) => *hash,
            None => {
                let source = Arc::clone(file);
                blocking(move || Ok(source.hash_segment(segment)?)).await?
            }
        };
        let start = u64::from(segment) * SEGMENT_SIZE;
        let len = (size - start).min(SEGMENT_SIZE);
        let sent = file.state().uploaded.len() as u64 * SEGMENT_SIZE;
        let total_progress = Arc::clone(&on_progress);
        let (mut blob_id, mut nonce_prefix) = ([0u8; BLOB_ID_LEN], [0u8; NONCE_PREFIX_LEN]);
        rand::fill(&mut blob_id);
        rand::fill(&mut nonce_prefix);
        let (blob, extent) = encrypt_and_upload_stream_slice(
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
        .await?;

        if !VaultDb::open_existing(db_path)?.add_staged_segment(node_id, &blob, &extent, &hash)? {
            return Err(CANCELLED);
        }
        hashes.insert(segment, hash);
        let mut state = file.state();
        state.uploaded.insert(segment);
        state.leaving = None;
        if state
            .hot
            .as_ref()
            .is_some_and(|hot| hot.slot / SLOTS_PER_SEGMENT == u64::from(segment))
        {
            state.hot = None;
        }
        file.remove_segment(segment);
    }
}

/// Nama bisa sudah diganti sejak file dibuat, jadi jenisnya dilihat di akhir.
pub(crate) fn staged_mime(db: &VaultDb, node_id: &str) -> Result<String, DbError> {
    let node = db.get_node(node_id)?;
    Ok(mime_of(&node.map(|node| node.name).unwrap_or_default()))
}

/// Thumbnail foto dibuat dari RAM. Video dilewati karena `ffmpeg` membutuhkan
/// file tak terenkripsi di disk.
pub(crate) fn store_staged_thumbnail(
    db: &VaultDb,
    root_key: &RootKey,
    file: &Arc<StagedFile>,
    now: i64,
) {
    let size = file.size();
    let is_photo = staged_mime(db, file.node_id()).is_ok_and(|mime| mime.starts_with("image/"));
    if size > MAX_THUMBNAIL_SOURCE || !is_photo {
        return;
    }
    let mut photo = Zeroizing::new(Vec::with_capacity(size as usize));
    if file.reader().read_to_end(&mut photo).is_ok() {
        store_photo_thumbnail(db, root_key, file.node_id(), &photo, now);
    }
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

        fn close(&mut self, file: &StagedFile) {
            assert!(file.end_write().unwrap());
            self.db
                .close_staged_file(file.node_id(), file.size(), 100)
                .unwrap();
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
            assert!(file.end_write().unwrap());
            VaultDb::open(&db_path)
                .unwrap()
                .close_staged_file(&id, file.size(), 100)
                .unwrap();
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
        assert!(!vault.get(&id).begin_write());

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
        assert!(vault.get(&id).begin_write());
        vault.db.reopen_staged_file(&id).unwrap();
        assert_eq!(vault.db.list_transfer_jobs(10).unwrap().len(), 1);
        assert_eq!(queue(&mut vault, 100), 0);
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
