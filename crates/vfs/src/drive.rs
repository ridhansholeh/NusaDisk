//! Aturan drive virtual yang sama di semua sistem operasi: membuka, menulis,
//! mengganti nama, menghapus ke Sampah, dan menahan tulisan saat disk penuh.
//!
//! Modul ini tidak mengenal WinFsp maupun FUSE. Penerjemahnya memanggil [`Drive`]
//! dan mengubah [`DriveError`] ke kode galat sistemnya.
//!
//! Seluruh operasi metadata dilayani 100% dari SQLite lokal (nol network call).
//! Tulisan ke file baru maupun lama ditampung di [`Staging`] yang terenkripsi lalu
//! diunggah engine di latar belakang. Pembacaan konten menggunakan
//! [`CachedBlockReader`] + [`BotWorkerPool`].
//!
//! [`Staging`]: nusadisk_core::staging::Staging
//! [`BotWorkerPool`]: nusadisk_core::workers::BotWorkerPool

use std::collections::{HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nusadisk_core::VaultReadHandle;
use nusadisk_core::db::{DbError, FileExtentRecord, NodeKind, NodeRecord, VaultDb};
use nusadisk_core::staging::{SEGMENT_SIZE, StagedFile, StagedRead, is_temp_name, new_staged_job};
use nusadisk_core::telegram::BlobTransport;
use tracing::warn;
use zeroize::Zeroizing;

use crate::VfsError;
use crate::cache::{CachedBlockReader, SequentialDetector};
use crate::path::{VirtualEntry, display_name, node_index_number, resolve_directory_entries};

pub(crate) const PIB: u64 = 1 << 50;

/// Penghapusan yang berjarak kurang dari ini dianggap satu perintah hapus.
const DELETE_BATCH_GAP: Duration = Duration::from_secs(10);

/// Tulisan besar disimpan per bagian sebesar ini.
const WRITE_STEP: u64 = 4 << 20;

/// Nama yang ditinggalkan suatu file lalu dipakai file lain dalam waktu ini
/// berarti file itu digantikan, seperti cara Office menyimpan.
const REPLACE_GAP: Duration = Duration::from_secs(30);

/// Sisa disk lokal yang tidak pernah dipakai penampungan.
const MIN_LOCAL_FREE: u64 = 1 << 30;
/// Penulisan ditahan paling lama sekian selama tidak ada ruang yang terbebas.
/// Explorer terbukti tetap menunggu lebih dari 10 menit.
/// Tes menulis dari proses yang sama; bila gagal di tengah penahanan, prosesnya
/// baru bisa berakhir setelah batas ini.
const MAX_WRITE_HOLD: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 600 });
/// Batas yang sama saat Telegram terputus.
const MAX_OFFLINE_HOLD: Duration = Duration::from_secs(30);

/// Jeda sebelum unggahan yang gagal dicoba lagi selama penulisan ditahan.
const UPLOAD_RETRY_SECS: i64 = 15;

/// Galat drive yang belum terikat ke sistem operasi mana pun.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriveError {
    NotFound,
    /// Folder induknya yang tidak ada.
    PathNotFound,
    Exists,
    NotEmpty,
    IsDirectory,
    NotADirectory,
    InvalidName,
    AccessDenied,
    /// Folder dipindah ke dalam dirinya sendiri.
    IntoItself,
    ReadOnly,
    NoSpace,
    Busy,
    /// Vault terkunci.
    NotReady,
    EndOfFile,
    Io,
}

pub(crate) type DriveResult<T> = Result<T, DriveError>;

/// Keterangan item yang ditampilkan ke sistem operasi.
pub(crate) struct Attrs {
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) created_at: i64,
    pub(crate) modified_at: i64,
    pub(crate) index_number: u64,
}

/// File atau folder yang sedang dibuka aplikasi.
pub(crate) struct Handle {
    /// `None` untuk root vault.
    pub(crate) node_id: Option<String>,
    pub(crate) is_dir: bool,
    size_bytes: u64,
    pub(crate) created_at: i64,
    pub(crate) modified_at: i64,
    pub(crate) index_number: u64,
    seq_detector: Mutex<SequentialDetector>,
    /// Terisi bila handle ini dibuka untuk menulis.
    writer: Option<Arc<StagedFile>>,
    /// File dibuat lewat handle ini.
    created: bool,
    /// Isi lama file ditimpa seluruhnya lewat handle ini.
    overwritten: AtomicBool,
}

/// Isi vault sebagai drive, tanpa bergantung pada cara drive dipasang.
///
/// Metode yang menerima `db` dipanggil dengan kunci [`Drive::db`] yang sama dengan
/// pemeriksaan namanya, supaya tidak ada yang menyelip di antaranya.
pub(crate) struct Drive {
    db: Mutex<VaultDb>,
    read_handle: VaultReadHandle,
    cache: Arc<CachedBlockReader>,
    pub(crate) created_at: i64,
    pub(crate) read_only: bool,
    recently_deleted: Mutex<DeleteBatch>,
    replacements: Mutex<Replacements>,
    /// Drive sedang dilepas; penulisan yang ditahan harus segera menyerah.
    stopping: AtomicBool,
    /// [`Self::finish`] sudah dijalankan. Penampungan bisa sudah dipakai drive yang
    /// dipasang berikutnya, jadi handle lama tidak boleh menyentuhnya lagi.
    finished: AtomicBool,
    /// Batas penampungan khusus tes; normalnya hanya dibatasi sisa disk.
    staging_limit: u64,
}

impl Drop for Drive {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Item yang dihapus beruntun lewat drive, untuk menyatukan folder dengan isinya
/// di Sampah.
#[derive(Default)]
struct DeleteBatch {
    last: Option<Instant>,
    ids: HashSet<String>,
}

/// Letak file: ID folder induk (`None` = root) dan namanya.
type Place = (Option<String>, String);

/// Mengenali aplikasi yang menyimpan dengan menyingkirkan file lama, memberi
/// namanya ke file baru, lalu menghapus yang lama.
#[derive(Default)]
struct Replacements {
    /// Nama yang baru ditinggalkan, beserta file yang tadinya memakainya.
    vacated: HashMap<Place, (String, String, Instant)>,
    /// File yang digantikan: tempat asalnya dan penggantinya.
    replaced: HashMap<String, (Place, String, Instant)>,
}

impl Replacements {
    fn key((parent, name): &Place) -> Place {
        (parent.clone(), name.to_lowercase())
    }

    fn left(&mut self, place: &Place, node_id: &str) {
        self.vacated
            .retain(|_, (_, _, at)| at.elapsed() < REPLACE_GAP);
        self.replaced
            .retain(|_, (_, _, at)| at.elapsed() < REPLACE_GAP);
        let entry = (node_id.to_owned(), place.1.clone(), Instant::now());
        self.vacated.insert(Self::key(place), entry);
    }

    /// Dipanggil saat `node_id` menempati `place`. Mengembalikan file yang
    /// digantikannya.
    fn taken(&mut self, place: &Place, node_id: &str) -> Option<String> {
        let (old, name, at) = self.vacated.remove(&Self::key(place))?;
        // Kembali ke nama semula: tidak ada yang digantikan.
        self.replaced.remove(node_id);
        if old == node_id || at.elapsed() >= REPLACE_GAP {
            return None;
        }
        let origin = (place.0.clone(), name);
        self.replaced
            .insert(old.clone(), (origin, node_id.to_owned(), Instant::now()));
        Some(old)
    }
}

impl Drive {
    pub(crate) fn new(
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
        read_only: bool,
        staging_limit: u64,
    ) -> Result<Self, VfsError> {
        let db =
            VaultDb::open(read_handle.db_path()).map_err(|err| VfsError::Io(err.to_string()))?;
        Ok(Self {
            db: Mutex::new(db),
            read_handle,
            cache,
            created_at: unix_now(),
            read_only,
            recently_deleted: Mutex::default(),
            replacements: Mutex::default(),
            stopping: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            staging_limit,
        })
    }

    pub(crate) fn db(&self) -> DriveResult<MutexGuard<'_, VaultDb>> {
        self.db.lock().map_err(io_error)
    }

    pub(crate) fn ensure_writable(&self) -> DriveResult<()> {
        if self.read_only {
            return Err(DriveError::ReadOnly);
        }
        Ok(())
    }

    /// Konteks handle untuk `node`, atau root vault bila `None`.
    fn handle(&self, node: Option<NodeRecord>) -> Handle {
        let (is_dir, size_bytes, created_at, modified_at) = match &node {
            Some(n) => (
                n.kind == NodeKind::Folder,
                n.size_bytes,
                n.created_at,
                n.modified_at,
            ),
            None => (true, 0, self.created_at, self.created_at),
        };
        let node_id = node.map(|n| n.id);
        Handle {
            index_number: node_index_number(node_id.as_deref()),
            node_id,
            is_dir,
            size_bytes,
            created_at,
            modified_at,
            seq_detector: Mutex::new(SequentialDetector::default()),
            writer: None,
            created: false,
            overwritten: AtomicBool::new(false),
        }
    }

    /// Membuka `node`, atau root vault bila `None`.
    pub(crate) fn open(
        &self,
        db: &VaultDb,
        node: Option<NodeRecord>,
        writes: bool,
    ) -> DriveResult<Handle> {
        let writer = match &node {
            Some(file) if writes && file.kind != NodeKind::Folder => {
                Some(self.begin_write(db, file)?)
            }
            _ => None,
        };
        Ok(Handle {
            writer,
            ..self.handle(node)
        })
    }

    pub(crate) fn create_folder(
        &self,
        db: &VaultDb,
        parent: Option<&str>,
        name: &str,
    ) -> DriveResult<Handle> {
        let node = db
            .create_folder(parent, name, unix_now())
            .map_err(io_error)?;
        self.read_handle.notify_drive_changed();
        Ok(self.handle(Some(node)))
    }

    pub(crate) fn create_file(
        &self,
        db: &mut VaultDb,
        parent: Option<String>,
        name: &str,
    ) -> DriveResult<Handle> {
        if self.read_handle.session().is_none() {
            return Err(DriveError::NotReady);
        }
        let node = db
            .create_staged_file(parent.as_deref(), name, unix_now())
            .map_err(io_error)?;
        self.name_taken(db, &(parent, name.to_owned()), &node.id)?;
        let writer = Some(self.begin_write(db, &node)?);
        self.read_handle.notify_drive_changed();
        Ok(Handle {
            writer,
            created: true,
            ..self.handle(Some(node))
        })
    }

    pub(crate) fn attrs(&self, handle: &Handle) -> Attrs {
        // Waktunya bisa sudah diubah lewat handle lain.
        let fresh = handle
            .node_id
            .as_deref()
            .and_then(|id| self.db().ok()?.get_node(id).ok()?);
        let (size, created_at, modified_at) = fresh.map_or(
            (handle.size_bytes, handle.created_at, handle.modified_at),
            |n| (n.size_bytes, n.created_at, n.modified_at),
        );
        let staged = self.staged_for(handle).ok().flatten();
        Attrs {
            is_dir: handle.is_dir,
            size: staged.map_or(size, |file| file.size()),
            created_at,
            modified_at,
            index_number: handle.index_number,
        }
    }

    /// Isi folder beserta ukuran terbarunya, termasuk yang belum terunggah.
    pub(crate) fn children(
        &self,
        db: &VaultDb,
        parent: Option<&str>,
    ) -> DriveResult<Vec<(VirtualEntry, u64)>> {
        let children = db.list_children(parent).map_err(io_error)?;
        let edited = db.edited_sizes(parent).map_err(io_error)?;
        Ok(resolve_directory_entries(children)
            .into_iter()
            .map(|entry| {
                let size = edited
                    .get(&entry.node.id)
                    .copied()
                    .unwrap_or(entry.node.size_bytes);
                (entry, size)
            })
            .collect())
    }

    pub(crate) fn read(
        &self,
        handle: &Handle,
        buffer: &mut [u8],
        offset: u64,
    ) -> DriveResult<usize> {
        if handle.is_dir {
            return Err(DriveError::IsDirectory);
        }
        let node_id = handle.node_id.as_deref().unwrap_or_default();
        let staged = self.staged_for(handle)?;
        let size = match &staged {
            Some(file) => file.size(),
            None => {
                let node = self.db()?.get_node(node_id).map_err(io_error)?;
                node.map_or(handle.size_bytes, |node| node.size_bytes)
            }
        };
        if offset >= size || buffer.is_empty() {
            return Err(DriveError::EndOfFile);
        }
        let left = usize::try_from(size - offset).unwrap_or(usize::MAX);
        let want = buffer.len().min(left);
        let buffer = &mut buffer[..want];
        let Some(file) = staged else {
            return self.read_uploaded(handle, node_id, buffer, offset);
        };
        let mut done = 0;
        while done < want {
            let (rest, at) = (&mut buffer[done..], offset + done as u64);
            let count = match file.read_at(rest, at).map_err(staging_error)? {
                StagedRead::Local(count) => count,
                StagedRead::Uploaded => self.read_departed(handle, node_id, rest, at)?,
                StagedRead::Base(count) => {
                    self.read_uploaded(handle, node_id, &mut rest[..count], at)?
                }
            };
            if count == 0 {
                break;
            }
            done += count;
        }
        Ok(done)
    }

    /// Penampungan milik handle yang dibuka untuk menulis.
    pub(crate) fn writer<'h>(&self, handle: &'h Handle) -> DriveResult<&'h Arc<StagedFile>> {
        self.ensure_writable()?;
        handle.writer.as_ref().ok_or(DriveError::AccessDenied)
    }

    pub(crate) fn write(&self, handle: &Handle, buffer: &[u8], mut offset: u64) -> DriveResult<()> {
        let file = self.writer(handle)?;
        if !buffer.is_empty() {
            self.begin_change(file)?;
        }
        // Satu tulisan bisa lebih besar dari ruang yang tersisa.
        let mut rest = buffer;
        while !rest.is_empty() {
            let step = WRITE_STEP - offset % WRITE_STEP;
            let (part, next) = rest.split_at(rest.len().min(step as usize));
            let end = offset + part.len() as u64;
            self.make_room(file, part.len() as u64)?;
            self.load_base(handle, file, offset, end)?;
            file.write_at(part, offset).map_err(staging_error)?;
            (rest, offset) = (next, end);
        }
        Ok(())
    }

    pub(crate) fn resize(&self, handle: &Handle, size: u64) -> DriveResult<()> {
        let file = self.writer(handle)?;
        if size != file.size() {
            if size == 0 {
                handle.overwritten.store(true, Ordering::Release);
            }
            self.begin_change(file)?;
            file.set_len(size).map_err(staging_error)?;
            self.db()?
                .set_staged_size(file.node_id(), size, file.base_len())
                .map_err(io_error)?;
        }
        Ok(())
    }

    pub(crate) fn flush(&self, handle: &Handle) -> DriveResult<()> {
        match &handle.writer {
            Some(file) => file.flush().map_err(staging_error),
            None => Ok(()),
        }
    }

    pub(crate) fn set_times(
        &self,
        node_id: &str,
        created_at: Option<i64>,
        modified_at: Option<i64>,
    ) -> DriveResult<()> {
        self.db()?
            .set_node_times(node_id, created_at, modified_at)
            .map_err(io_error)?;
        self.read_handle.notify_drive_changed();
        Ok(())
    }

    /// Memindahkan atau mengganti nama item; `replaced` adalah file atau folder
    /// kosong yang ditimpa.
    pub(crate) fn rename(
        &self,
        db: &mut VaultDb,
        node_id: &str,
        parent: Option<String>,
        name: &str,
        replaced: Option<NodeRecord>,
    ) -> DriveResult<()> {
        let replaced = match replaced {
            Some(folder) if folder.kind == NodeKind::Folder => {
                self.trash(db, true, &folder.id)?;
                None
            }
            replaced => replaced,
        };
        // Pindah tanpa ganti nama: pertahankan nama asli seperti "Foto:2026",
        // yang di Windows tampil sebagai "Foto_2026".
        let before = db.get_node(node_id).map_err(io_error)?;
        let original = before
            .as_ref()
            .map(|n| n.name.clone())
            .filter(|original| display_name(original) == name);
        db.relocate_node(
            node_id,
            parent.as_deref(),
            original.as_deref().unwrap_or(name),
            replaced.as_ref().map(|node| node.id.as_str()),
            unix_now(),
        )
        .map_err(|err| match err {
            DbError::NameTaken(_) => DriveError::Exists,
            DbError::MoveIntoDescendant(_) => DriveError::IntoItself,
            err => io_error(err),
        })?;
        // Wadah kosong yang dibuat Windows untuk `ReplaceFile` tidak perlu ke Sampah.
        if let Some(old) = replaced
            && (old.size_bytes == 0 || is_temp_name(&old.name))
            && db.awaits_first_upload(&old.id).map_err(io_error)?
        {
            self.read_handle
                .staging()
                .discard(db, &old.id, unix_now())
                .map_err(io_error)?;
        }
        if let Some(before) = before.filter(|node| node.kind != NodeKind::Folder) {
            self.name_taken(db, &(parent, name.to_owned()), node_id)?;
            let mut replacements = self.replacements.lock().map_err(io_error)?;
            replacements.left(&(before.parent_id, before.name), node_id);
        }
        self.read_handle.notify_drive_changed();
        Ok(())
    }

    pub(crate) fn delete(&self, handle: &Handle) -> DriveResult<()> {
        let Some(node_id) = handle.node_id.as_deref() else {
            return Err(DriveError::AccessDenied);
        };
        self.remove(handle, node_id)?;
        self.read_handle.notify_drive_changed();
        Ok(())
    }

    pub(crate) fn close(&self, handle: &Handle) {
        let Some(file) = &handle.writer else {
            return;
        };
        let closed = self.db().and_then(|mut db| {
            if self.finished.load(Ordering::Acquire) {
                return Ok(false);
            }
            self.read_handle
                .staging()
                .end_write(file, &mut db, unix_now())
                .map_err(staging_error)
        });
        match closed {
            Ok(true) => self.read_handle.notify_drive_changed(),
            Ok(false) => {}
            // Windows tidak menerima galat di tahap ini.
            Err(err) => warn!(?err, "a written file could not be finished"),
        }
    }

    /// Kapasitas total dan yang terpakai.
    pub(crate) fn capacity(&self) -> (u64, u64) {
        let used = self
            .db
            .lock()
            .ok()
            .and_then(|db| db.total_active_file_bytes().ok())
            .unwrap_or(0);
        (display_capacity(used), used)
    }

    /// Drive akan dilepas: penulisan yang sedang ditahan langsung menyerah.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Apakah isi file seluruhnya berasal dari `handle`: file baru, atau file lama
    /// yang dikosongkan dulu.
    #[cfg(target_os = "linux")]
    pub(crate) fn is_copy(&self, handle: &Handle) -> bool {
        handle.created || handle.overwritten.load(Ordering::Acquire)
    }

    /// Menyelesaikan file yang masih terbuka. Aman dipanggil dua kali.
    pub(crate) fn finish(&self) {
        if let Ok(mut db) = self.db.lock()
            && !self.finished.swap(true, Ordering::AcqRel)
        {
            self.read_handle
                .staging()
                .close_open_files(&mut db, unix_now());
        }
    }

    /// Isi file di balik `handle` yang belum selesai diunggah. Dilihat setiap kali,
    /// karena file bisa diubah atau selesai diunggah lewat handle lain.
    fn staged_for(&self, handle: &Handle) -> DriveResult<Option<Arc<StagedFile>>> {
        match (&handle.writer, &handle.node_id) {
            (Some(file), _) => Ok(Some(Arc::clone(file))),
            (None, Some(id)) if !handle.is_dir => self.staged(&*self.db()?, id),
            _ => Ok(None),
        }
    }

    /// Mencatat bahwa `node_id` kini memakai nama di `place`.
    fn name_taken(&self, db: &VaultDb, place: &Place, node_id: &str) -> DriveResult<()> {
        let mut replacements = self.replacements.lock().map_err(io_error)?;
        let Some(old) = replacements.taken(place, node_id) else {
            return Ok(());
        };
        if db.get_node(&old).map_err(io_error)?.is_none() {
            // Yang lama sudah lebih dulu dihapus.
            replacements.replaced.remove(&old);
            db.trash_as_version(&old, (place.0.as_deref(), &place.1), node_id, unix_now())
                .map_err(io_error)?;
        }
        Ok(())
    }

    fn staged(&self, db: &VaultDb, node_id: &str) -> DriveResult<Option<Arc<StagedFile>>> {
        let Some(session) = self.read_handle.session() else {
            return Ok(None);
        };
        self.read_handle
            .staging()
            .get(db, &session.root_key, node_id)
            .map_err(io_error)
    }

    /// Mendaftarkan handle penulis untuk file yang sudah ada.
    /// Mendaftarkan penulis. File lama baru ditandai berubah saat benar-benar
    /// ditulis, karena banyak aplikasi membuka untuk menulis tanpa mengubah apa pun.
    fn begin_write(&self, db: &VaultDb, node: &NodeRecord) -> DriveResult<Arc<StagedFile>> {
        self.ensure_writable()?;
        let Some(session) = self.read_handle.session() else {
            return Err(DriveError::ReadOnly);
        };
        let staging = self.read_handle.staging();
        let file = loop {
            let found = staging
                .edit(db, &session.root_key, node)
                .map_err(io_error)?;
            let Some(file) = found else {
                return Err(DriveError::NotFound);
            };
            if file.begin_write() {
                break file;
            }
        };
        Ok(file)
    }

    /// Dipanggil sebelum mengubah isi atau ukuran file.
    fn begin_change(&self, file: &StagedFile) -> DriveResult<()> {
        if file.is_open() {
            return Ok(());
        }
        let mut db = self.db()?;
        file.begin_change(&mut db, unix_now())
            .map_err(staging_error)
    }

    /// Menahan penulisan sampai penampungan muat, sambil mendorong bagian yang
    /// sudah lengkap ke Telegram.
    fn make_room(&self, file: &Arc<StagedFile>, incoming: u64) -> DriveResult<()> {
        let staging = self.read_handle.staging();
        let has_room = || {
            let staged = staging.used_bytes() + incoming;
            // Penampungan tidak pernah memakai lebih dari separuh ruang yang ada.
            staged <= self.staging_limit
                && local_free_bytes(self.read_handle.data_dir()).is_none_or(|free| {
                    free >= MIN_LOCAL_FREE.saturating_add(incoming) && staged <= free
                })
        };
        let (mut lowest, mut since) = (u64::MAX, Instant::now());
        for poll in 0u32.. {
            if has_room() {
                break;
            }
            let used = staging.used_bytes();
            if used < lowest {
                (lowest, since) = (used, Instant::now());
            }
            let online = self
                .read_handle
                .session()
                .is_some_and(|session| session.transport.can_upload());
            let limit = if online {
                MAX_WRITE_HOLD
            } else {
                MAX_OFFLINE_HOLD
            };
            if self.is_stopping()
                || since.elapsed() > limit
                // Ruang dicek 5x per detik, tetapi antrean cukup sekali.
                || (poll % 5 == 0 && !self.release_space(file)?)
            {
                warn!(used, online, "drive write refused: local disk is full");
                return Err(DriveError::NoSpace);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Membaca isi file yang seluruhnya tercatat di Telegram.
    fn read_uploaded(
        &self,
        handle: &Handle,
        node_id: &str,
        buffer: &mut [u8],
        offset: u64,
    ) -> DriveResult<usize> {
        let extents = self.db()?.get_file_extents(node_id).map_err(io_error)?;
        self.read_extents(handle, &extents, buffer, offset)
    }

    /// Memuat isi lama di sekitar `start..end`, karena penampungan menyimpan
    /// potongan utuh.
    fn load_base(
        &self,
        handle: &Handle,
        file: &StagedFile,
        start: u64,
        end: u64,
    ) -> DriveResult<()> {
        while let Some((offset, len)) = file.missing_base(start, end).map_err(staging_error)? {
            let mut old = Zeroizing::new(vec![0; len]);
            let mut done = 0;
            while done < len {
                let rest = &mut old[done..];
                match self.read_uploaded(handle, file.node_id(), rest, offset + done as u64)? {
                    0 => return Err(io_error("old content of the file is missing")),
                    count => done += count,
                }
            }
            file.fill_base(offset, &old).map_err(staging_error)?;
        }
        Ok(())
    }

    /// Mengantrekan semua yang bisa diunggah sekarang. `false` bila tidak ada lagi
    /// yang bisa mengosongkan penampungan.
    fn release_space(&self, file: &Arc<StagedFile>) -> DriveResult<bool> {
        let (id, now) = (file.node_id(), unix_now());
        self.read_handle.staging().free_uploaded();
        file.start_rolling();
        let mut db = self.db()?;
        self.read_handle
            .staging()
            .queue_uploads(&mut db, now, now)
            .map_err(io_error)?;
        let mut active = db.has_active_uploads(Some(id)).map_err(io_error)?;
        if file.can_free_space() {
            let name = db.get_node(id).map_err(io_error)?.map(|node| node.name);
            let job = new_staged_job(id, &name.unwrap_or_default(), file.size(), now);
            active |= db
                .ensure_staged_upload(&job, now - UPLOAD_RETRY_SECS)
                .map_err(io_error)?;
        }
        drop(db);
        self.read_handle.notify_drive_changed();
        Ok(active)
    }

    fn read_extents(
        &self,
        handle: &Handle,
        extents: &[FileExtentRecord],
        buffer: &mut [u8],
        offset: u64,
    ) -> DriveResult<usize> {
        let session = self.read_handle.session().ok_or(DriveError::Io)?;
        let channel = session.channel.ok_or(DriveError::Io)?;
        let rt_handle = self.read_handle.rt_handle().clone();
        let transport: Arc<dyn BlobTransport> = session.transport;
        let bytes = rt_handle.block_on(self.cache.read_range(
            extents,
            |blob_id| {
                let db = self
                    .db
                    .lock()
                    .map_err(|_| "database mutex poisoned".to_owned())?;
                db.get_blob(blob_id).map_err(|err| err.to_string())
            },
            transport,
            &session.root_key,
            &channel,
            offset,
            buffer.len(),
            Some(&handle.seq_detector),
            Some(&rt_handle),
        ));
        match bytes {
            Ok(data) => {
                let count = data.len().min(buffer.len());
                buffer[..count].copy_from_slice(&data[..count]);
                Ok(count)
            }
            Err(err) => {
                warn!(offset, len = buffer.len(), ?err, "VFS block read failed");
                Err(DriveError::Io)
            }
        }
    }

    /// Membaca bagian file dari penampungan yang isinya sudah di Telegram.
    fn read_departed(
        &self,
        handle: &Handle,
        node_id: &str,
        buffer: &mut [u8],
        offset: u64,
    ) -> DriveResult<usize> {
        let segments = {
            let db = self.db()?;
            if !db.is_staged(node_id).map_err(io_error)? {
                drop(db);
                return self.read_uploaded(handle, node_id, buffer, offset);
            }
            db.staged_segments(node_id).map_err(io_error)?
        };
        let segment = offset / SEGMENT_SIZE;
        let Some((extent, _)) = segments
            .iter()
            .find(|(extent, _)| u64::from(extent.extent_index) == segment)
        else {
            return Err(io_error("uploaded part of the file is missing"));
        };
        let start = offset % SEGMENT_SIZE;
        let len = buffer.len().min((extent.length - start) as usize);
        self.read_extents(
            handle,
            std::slice::from_ref(extent),
            &mut buffer[..len],
            start,
        )
    }

    /// Salinan yang batal dan file sementara langsung dibuang; selain itu ke Sampah.
    fn remove(&self, handle: &Handle, node_id: &str) -> DriveResult<()> {
        if !handle.is_dir {
            let mut db = self.db()?;
            let Some(node) = db.get_node(node_id).map_err(io_error)? else {
                return Ok(());
            };
            let staging = self.read_handle.staging();
            let unfinished = db.is_being_written(node_id).map_err(io_error)?;
            // Penyalinan yang batal: file lamanya tidak jadi diganti.
            if unfinished && handle.overwritten.load(Ordering::Acquire) {
                return staging
                    .discard(&mut db, node_id, unix_now())
                    .map_err(io_error);
            }
            let mut replacements = self.replacements.lock().map_err(io_error)?;
            if let Some((place, successor, at)) = replacements.replaced.remove(node_id)
                && at.elapsed() < REPLACE_GAP
                && !unfinished
                && db.get_node(&successor).map_err(io_error)?.is_some()
            {
                return db
                    .trash_as_version(
                        node_id,
                        (place.0.as_deref(), &place.1),
                        &successor,
                        unix_now(),
                    )
                    .map_err(io_error);
            }
            let is_new = db.awaits_first_upload(node_id).map_err(io_error)?;
            if is_new && ((handle.created && unfinished) || is_temp_name(&node.name)) {
                return staging
                    .discard(&mut db, node_id, unix_now())
                    .map_err(io_error);
            }
            replacements.left(&(node.parent_id, node.name), node_id);
        }
        self.trash(&mut *self.db()?, handle.is_dir, node_id)
    }

    /// Apakah file belum pernah terunggah dan tidak berisi apa pun yang perlu
    /// disimpan.
    #[cfg(target_os = "linux")]
    pub(crate) fn is_disposable(&self, db: &VaultDb, node: &NodeRecord) -> DriveResult<bool> {
        if !db.awaits_first_upload(&node.id).map_err(io_error)? {
            return Ok(false);
        }
        let staged = self.staged(db, &node.id)?;
        let size = staged.map_or(node.size_bytes, |file| file.size());
        Ok(size == 0 || is_temp_name(&node.name))
    }

    /// Membuang file yang belum pernah terunggah, tanpa lewat Sampah.
    #[cfg(target_os = "linux")]
    pub(crate) fn discard(&self, db: &mut VaultDb, node_id: &str) -> DriveResult<()> {
        self.read_handle
            .staging()
            .discard(db, node_id, unix_now())
            .map_err(io_error)?;
        self.read_handle.notify_drive_changed();
        Ok(())
    }

    pub(crate) fn trash(&self, db: &mut VaultDb, is_dir: bool, node_id: &str) -> DriveResult<()> {
        let mut batch = self.recently_deleted.lock().map_err(io_error)?;
        if batch.last.is_none_or(|at| at.elapsed() > DELETE_BATCH_GAP) {
            batch.ids.clear();
        }
        if is_dir {
            // Terisi lagi sejak Windows memeriksanya.
            if !db
                .list_children(Some(node_id))
                .map_err(io_error)?
                .is_empty()
            {
                return Err(DriveError::NotEmpty);
            }
            db.soft_delete_folder_with(node_id, &batch.ids, unix_now())
        } else {
            db.soft_delete_node(node_id, unix_now())
        }
        .map_err(io_error)?;
        batch.ids.insert(node_id.to_owned());
        batch.last = Some(Instant::now());
        Ok(())
    }
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Kapasitas yang ditampilkan Windows. Telegram tidak punya kuota tetap, jadi
/// mulai 1 PiB dan drive tidak pernah tampak terisi lebih dari separuh.
fn display_capacity(used: u64) -> u64 {
    used.saturating_mul(2).max(PIB)
}

/// Memeriksa nama yang diberikan aplikasi untuk item baru. Batas 255 unit UTF-16
/// menjaga nama tetap bisa dibuka di Windows.
#[cfg(target_os = "linux")]
pub(crate) fn check_new_name(name: &OsStr) -> DriveResult<&str> {
    name.to_str()
        .filter(|name| name.encode_utf16().count() <= 255)
        .ok_or(DriveError::InvalidName)
}

/// Sisa ruang disk tempat `path` berada.
#[cfg(target_os = "linux")]
fn local_free_bytes(path: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Sisa ruang disk tempat `path` berada.
#[cfg(windows)]
fn local_free_bytes(path: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut free = 0u64;
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

fn staging_error(err: std::io::Error) -> DriveError {
    match err.kind() {
        std::io::ErrorKind::StorageFull => DriveError::NoSpace,
        std::io::ErrorKind::ResourceBusy => DriveError::Busy,
        _ => io_error(err),
    }
}

pub(crate) fn io_error<E: std::fmt::Display>(err: E) -> DriveError {
    warn!(%err, "VFS metadata operation failed");
    DriveError::Io
}

#[cfg(test)]
#[path = "tests/drive.rs"]
mod tests;
