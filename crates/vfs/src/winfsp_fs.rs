//! Implementasi filesystem Windows native berbasis WinFsp (`0.13`).
//!
//! Seluruh operasi metadata (membuka, menampilkan, membuat folder, mengganti
//! nama, memindahkan, menghapus ke Sampah) dilayani 100% dari SQLite lokal (nol
//! network call). Tulisan ke file baru maupun lama ditampung di [`Staging`] yang
//! terenkripsi lalu diunggah engine di latar belakang.
//! Pembacaan konten menggunakan [`CachedBlockReader`] + [`BotWorkerPool`].

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use nusadisk_core::VaultReadHandle;
use nusadisk_core::db::{DbError, FileExtentRecord, NodeKind, NodeRecord, VaultDb};
use nusadisk_core::staging::{SEGMENT_SIZE, StagedFile, StagedRead, is_temp_name, new_staged_job};
use nusadisk_core::telegram::BlobTransport;
use tracing::{info, warn};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
    FILE_WRITE_DATA, GetDiskFreeSpaceExW,
};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use winfsp::constants::FspCleanupFlags;
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo as _,
};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::{FspError, FspInit, Result as FspResult, U16CStr};
use zeroize::Zeroizing;

use crate::cache::{CachedBlockReader, SequentialDetector};
use crate::path::{
    ResolvedNode, is_os_junk, node_index_number, resolve_directory_entries, resolve_virtual_path,
    sanitize_windows_name, split_parent, unix_to_win_filetime, win_filetime_to_unix,
};
use crate::{MountConfig, VfsError};

const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
const STATUS_OBJECT_NAME_INVALID: i32 = 0xC000_0033_u32 as i32;
const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035_u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;
const STATUS_SHARING_VIOLATION: i32 = 0xC000_0043_u32 as i32;
const STATUS_DISK_FULL: i32 = 0xC000_007F_u32 as i32;
const STATUS_DEVICE_NOT_READY: i32 = 0xC000_00A3_u32 as i32;
const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101_u32 as i32;
const STATUS_END_OF_FILE: i32 = 0xC000_0011_u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2_u32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BA_u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;
const STATUS_UNEXPECTED_IO_ERROR: i32 = 0xC000_00E9_u32 as i32;

const SECTOR_SIZE: u16 = 4096;
const PIB: u64 = 1 << 50;

const FILE_DIRECTORY_FILE: u32 = 0x1;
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

static WINFSP_INIT: OnceLock<Result<FspInit, String>> = OnceLock::new();

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_winfsp_install_dir(subkey: &str) -> Option<PathBuf> {
    let subkey_w = to_wide_null(subkey);
    let value_w = to_wide_null("InstallDir");
    let mut buf = [0u16; 512];
    let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    if status != 0 {
        return None;
    }
    let u16_len = (byte_len as usize) / std::mem::size_of::<u16>();
    let trimmed = &buf[..u16_len];
    let end = trimmed
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(trimmed.len());
    Some(PathBuf::from(String::from_utf16_lossy(&trimmed[..end])))
}

fn preload_system_winfsp_dll() {
    let dll_name = if cfg!(target_arch = "x86_64") {
        "winfsp-x64.dll"
    } else if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else {
        "winfsp-x86.dll"
    };

    let mut candidates = Vec::new();
    if let Some(dir) = read_winfsp_install_dir(r"SOFTWARE\WOW6432Node\WinFsp")
        .or_else(|| read_winfsp_install_dir(r"SOFTWARE\WinFsp"))
    {
        candidates.push(dir.join("bin").join(dll_name));
    }
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin").join(dll_name));
    candidates.push(PathBuf::from(r"C:\Program Files\WinFsp\bin").join(dll_name));

    for path in candidates {
        if path.exists() {
            let wide = to_wide_null(&path.to_string_lossy());
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !module.is_null() {
                info!(dll = %path.display(), "preloaded WinFsp runtime DLL");
                return;
            }
        }
    }
}

fn ensure_winfsp_initialized() -> Result<FspInit, VfsError> {
    let res = WINFSP_INIT.get_or_init(|| {
        preload_system_winfsp_dll();
        winfsp::winfsp_init().map_err(|err| format!("WinFsp init failed: {err}"))
    });
    res.clone().map_err(VfsError::MountFailed)
}

fn align_up_4096(size: u64) -> u64 {
    let rem = size % u64::from(SECTOR_SIZE);
    if rem == 0 {
        size
    } else {
        size.saturating_add(u64::from(SECTOR_SIZE) - rem)
    }
}

fn unix_now() -> i64 {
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

/// Sisa ruang disk tempat `path` berada.
fn local_free_bytes(path: &Path) -> Option<u64> {
    let mut free = 0u64;
    let wide = to_wide_null(&path.to_string_lossy());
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

fn staging_error(err: std::io::Error) -> FspError {
    match err.kind() {
        std::io::ErrorKind::StorageFull => FspError::NTSTATUS(STATUS_DISK_FULL),
        std::io::ErrorKind::ResourceBusy => FspError::NTSTATUS(STATUS_SHARING_VIOLATION),
        _ => io_error(err),
    }
}

fn nt<T>(status: i32) -> FspResult<T> {
    Err(FspError::NTSTATUS(status))
}

fn io_error<E: std::fmt::Display>(err: E) -> FspError {
    warn!(%err, "VFS metadata operation failed");
    FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR)
}

fn attributes(is_dir: bool, read_only: bool) -> u32 {
    let kind = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_ARCHIVE
    };
    kind | if read_only {
        FILE_ATTRIBUTE_READONLY
    } else {
        0
    }
}

fn populate_file_info(
    info: &mut FileInfo,
    is_dir: bool,
    read_only: bool,
    size_bytes: u64,
    created_at: i64,
    modified_at: i64,
    index_number: u64,
) {
    info.file_attributes = attributes(is_dir, read_only);
    info.reparse_tag = 0;
    info.file_size = if is_dir { 0 } else { size_bytes };
    info.allocation_size = if is_dir { 0 } else { align_up_4096(size_bytes) };
    let ctime = unix_to_win_filetime(created_at);
    let mtime = unix_to_win_filetime(modified_at);
    info.creation_time = ctime;
    info.last_access_time = mtime;
    info.last_write_time = mtime;
    info.change_time = mtime;
    info.index_number = index_number;
    info.hard_links = 0;
    info.ea_size = 0;
}

pub struct NusaFileContext {
    node_id: Option<String>,
    is_dir: bool,
    size_bytes: u64,
    created_at: i64,
    modified_at: i64,
    index_number: u64,
    dir_buffer: DirBuffer,
    seq_detector: Mutex<SequentialDetector>,
    /// Terisi bila handle ini dibuka untuk menulis.
    writer: Option<Arc<StagedFile>>,
    /// File dibuat lewat handle ini.
    created: bool,
    /// Isi lama file ditimpa seluruhnya lewat handle ini.
    overwritten: AtomicBool,
}

pub struct NusaDiskFs {
    db: Mutex<VaultDb>,
    read_handle: VaultReadHandle,
    cache: Arc<CachedBlockReader>,
    volume_label: String,
    created_at: i64,
    read_only: bool,
    recently_deleted: Mutex<DeleteBatch>,
    replacements: Mutex<Replacements>,
    /// Drive sedang dilepas; penulisan yang ditahan harus segera menyerah.
    stopping: Arc<AtomicBool>,
    /// Batas penampungan khusus tes; normalnya hanya dibatasi sisa disk.
    staging_limit: u64,
}

impl Drop for NusaDiskFs {
    fn drop(&mut self) {
        if let Ok(mut db) = self.db.lock() {
            self.read_handle
                .staging()
                .close_open_files(&mut db, unix_now());
        }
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

impl NusaDiskFs {
    fn db(&self) -> FspResult<MutexGuard<'_, VaultDb>> {
        self.db.lock().map_err(io_error)
    }

    fn ensure_writable(&self) -> FspResult<()> {
        if self.read_only {
            return nt(STATUS_MEDIA_WRITE_PROTECTED);
        }
        Ok(())
    }

    /// Konteks handle untuk `node`, atau root vault bila `None`.
    fn context(&self, node: Option<NodeRecord>) -> NusaFileContext {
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
        NusaFileContext {
            index_number: node_index_number(node_id.as_deref()),
            node_id,
            is_dir,
            size_bytes,
            created_at,
            modified_at,
            dir_buffer: DirBuffer::new(),
            seq_detector: Mutex::new(SequentialDetector::default()),
            writer: None,
            created: false,
            overwritten: AtomicBool::new(false),
        }
    }

    /// Isi file di balik `context` yang belum selesai diunggah. Dilihat setiap kali,
    /// karena file bisa diubah atau selesai diunggah lewat handle lain.
    fn staged_for(&self, context: &NusaFileContext) -> FspResult<Option<Arc<StagedFile>>> {
        match (&context.writer, &context.node_id) {
            (Some(file), _) => Ok(Some(Arc::clone(file))),
            (None, Some(id)) if !context.is_dir => self.staged(&*self.db()?, id),
            _ => Ok(None),
        }
    }

    /// Mencatat bahwa `node_id` kini memakai nama di `place`.
    fn name_taken(&self, db: &VaultDb, place: &Place, node_id: &str) -> FspResult<()> {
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

    fn staged(&self, db: &VaultDb, node_id: &str) -> FspResult<Option<Arc<StagedFile>>> {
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
    fn begin_write(&self, db: &VaultDb, node: &NodeRecord) -> FspResult<Arc<StagedFile>> {
        self.ensure_writable()?;
        let Some(session) = self.read_handle.session() else {
            return nt(STATUS_MEDIA_WRITE_PROTECTED);
        };
        let staging = self.read_handle.staging();
        let file = loop {
            let found = staging
                .edit(db, &session.root_key, node)
                .map_err(io_error)?;
            let Some(file) = found else {
                return nt(STATUS_OBJECT_NAME_NOT_FOUND);
            };
            if file.begin_write() {
                break file;
            }
        };
        Ok(file)
    }

    /// Dipanggil sebelum mengubah isi atau ukuran file.
    fn begin_change(&self, file: &StagedFile) -> FspResult<()> {
        if file.is_open() {
            return Ok(());
        }
        let mut db = self.db()?;
        file.begin_change(&mut db, unix_now())
            .map_err(staging_error)
    }

    /// Menahan penulisan sampai penampungan muat, sambil mendorong bagian yang
    /// sudah lengkap ke Telegram.
    fn make_room(&self, file: &Arc<StagedFile>, incoming: u64) -> FspResult<()> {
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
            if self.stopping.load(Ordering::Acquire)
                || since.elapsed() > limit
                // Ruang dicek 5x per detik, tetapi antrean cukup sekali.
                || (poll % 5 == 0 && !self.release_space(file)?)
            {
                warn!(used, online, "drive write refused: local disk is full");
                return nt(STATUS_DISK_FULL);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Membaca isi file yang seluruhnya tercatat di Telegram.
    fn read_uploaded(
        &self,
        context: &NusaFileContext,
        node_id: &str,
        buffer: &mut [u8],
        offset: u64,
    ) -> FspResult<usize> {
        let extents = self.db()?.get_file_extents(node_id).map_err(io_error)?;
        self.read_extents(context, &extents, buffer, offset)
    }

    /// Memuat isi lama di sekitar `start..end`, karena penampungan menyimpan
    /// potongan utuh.
    fn load_base(
        &self,
        context: &NusaFileContext,
        file: &StagedFile,
        start: u64,
        end: u64,
    ) -> FspResult<()> {
        while let Some((offset, len)) = file.missing_base(start, end).map_err(staging_error)? {
            let mut old = Zeroizing::new(vec![0; len]);
            let mut done = 0;
            while done < len {
                let rest = &mut old[done..];
                match self.read_uploaded(context, file.node_id(), rest, offset + done as u64)? {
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
    fn release_space(&self, file: &Arc<StagedFile>) -> FspResult<bool> {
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
        context: &NusaFileContext,
        extents: &[FileExtentRecord],
        buffer: &mut [u8],
        offset: u64,
    ) -> FspResult<usize> {
        let session = self
            .read_handle
            .session()
            .ok_or(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
        let channel = session
            .channel
            .ok_or(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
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
            Some(&context.seq_detector),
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
                Err(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))
            }
        }
    }

    /// Membaca bagian file dari penampungan yang isinya sudah di Telegram.
    fn read_departed(
        &self,
        context: &NusaFileContext,
        node_id: &str,
        buffer: &mut [u8],
        offset: u64,
    ) -> FspResult<usize> {
        let segments = {
            let db = self.db()?;
            if !db.is_staged(node_id).map_err(io_error)? {
                drop(db);
                return self.read_uploaded(context, node_id, buffer, offset);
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
            context,
            std::slice::from_ref(extent),
            &mut buffer[..len],
            start,
        )
    }

    fn fill_info(&self, context: &NusaFileContext, info: &mut FileInfo) {
        // Waktunya bisa sudah diubah lewat handle lain.
        let fresh = context
            .node_id
            .as_deref()
            .and_then(|id| self.db().ok()?.get_node(id).ok()?);
        let (size, created_at, modified_at) = fresh.map_or(
            (context.size_bytes, context.created_at, context.modified_at),
            |n| (n.size_bytes, n.created_at, n.modified_at),
        );
        let staged = self.staged_for(context).ok().flatten();
        populate_file_info(
            info,
            context.is_dir,
            self.read_only,
            staged.map_or(size, |file| file.size()),
            created_at,
            modified_at,
            context.index_number,
        );
    }

    /// ID folder induk (`None` = root) dan nama akhir dari path yang akan dibuat.
    fn target_of<'p>(&self, db: &VaultDb, path: &'p str) -> FspResult<(Option<String>, &'p str)> {
        let Some((parent, name)) = split_parent(path) else {
            return nt(STATUS_OBJECT_NAME_COLLISION);
        };
        if sanitize_windows_name(name) != name {
            return nt(STATUS_OBJECT_NAME_INVALID);
        }
        match resolve_virtual_path(db, parent).map_err(io_error)? {
            Some(ResolvedNode::Root) => Ok((None, name)),
            Some(ResolvedNode::Entry(entry)) if entry.node.kind == NodeKind::Folder => {
                Ok((Some(entry.node.id), name))
            }
            _ => nt(STATUS_OBJECT_PATH_NOT_FOUND),
        }
    }

    /// Salinan yang batal dan file sementara langsung dibuang; selain itu ke Sampah.
    fn delete(&self, context: &NusaFileContext, node_id: &str) -> FspResult<()> {
        if !context.is_dir {
            let mut db = self.db()?;
            let Some(node) = db.get_node(node_id).map_err(io_error)? else {
                return Ok(());
            };
            let staging = self.read_handle.staging();
            let unfinished = db.is_being_written(node_id).map_err(io_error)?;
            // Penyalinan yang batal: file lamanya tidak jadi diganti.
            if unfinished && context.overwritten.load(Ordering::Acquire) {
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
            if is_new && ((context.created && unfinished) || is_temp_name(&node.name)) {
                return staging
                    .discard(&mut db, node_id, unix_now())
                    .map_err(io_error);
            }
            replacements.left(&(node.parent_id, node.name), node_id);
        }
        self.move_to_trash(context, node_id)
    }

    fn move_to_trash(&self, context: &NusaFileContext, node_id: &str) -> FspResult<()> {
        let mut db = self.db()?;
        let mut batch = self.recently_deleted.lock().map_err(io_error)?;
        if batch.last.is_none_or(|at| at.elapsed() > DELETE_BATCH_GAP) {
            batch.ids.clear();
        }
        if context.is_dir {
            // Terisi lagi sejak Windows memeriksanya.
            if !db
                .list_children(Some(node_id))
                .map_err(io_error)?
                .is_empty()
            {
                return nt(STATUS_DIRECTORY_NOT_EMPTY);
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

impl FileSystemContext for NusaDiskFs {
    type FileContext = NusaFileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> FspResult<FileSecurity> {
        let path_str = file_name.to_string_lossy();
        let db = self
            .db
            .lock()
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
        let resolved = resolve_virtual_path(&db, &path_str)
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;

        let is_dir = match resolved {
            Some(ResolvedNode::Root) => true,
            Some(ResolvedNode::Entry(entry)) => entry.node.kind == NodeKind::Folder,
            None => return nt(STATUS_OBJECT_NAME_NOT_FOUND),
        };
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: 0,
            attributes: attributes(is_dir, self.read_only),
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        let db = self.db()?;
        let context =
            match resolve_virtual_path(&db, &file_name.to_string_lossy()).map_err(io_error)? {
                Some(ResolvedNode::Root) => self.context(None),
                Some(ResolvedNode::Entry(entry)) if entry.node.kind == NodeKind::Folder => {
                    self.context(Some(entry.node))
                }
                Some(ResolvedNode::Entry(entry)) => {
                    let writes = granted_access & (FILE_WRITE_DATA | FILE_APPEND_DATA) != 0;
                    let writer = if writes {
                        Some(self.begin_write(&db, &entry.node)?)
                    } else {
                        None
                    };
                    NusaFileContext {
                        writer,
                        ..self.context(Some(entry.node))
                    }
                }
                None => return nt(STATUS_OBJECT_NAME_NOT_FOUND),
            };
        drop(db);
        self.fill_info(&context, file_info.as_mut());
        Ok(context)
    }

    fn close(&self, context: Self::FileContext) {
        let Some(file) = &context.writer else {
            return;
        };
        let closed = self.db().and_then(|mut db| {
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

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, flags: u32) {
        let (Some(node_id), false) = (context.node_id.as_deref(), self.read_only) else {
            return;
        };
        if !FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            // Tidak diminta bila aplikasi sudah mengatur waktunya sendiri.
            if context.writer.is_some()
                && FspCleanupFlags::FspCleanupSetLastWriteTime.is_flagged(flags)
            {
                let _ = self.db().and_then(|db| {
                    db.set_node_times(node_id, None, Some(unix_now()))
                        .map_err(io_error)
                });
            }
            return;
        }
        // Windows tidak menerima galat di tahap ini; penyebabnya sudah tercatat.
        if self.delete(context, node_id).is_ok() {
            self.read_handle.notify_drive_changed();
        }
    }

    fn flush(
        &self,
        context: Option<&Self::FileContext>,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        if let Some(context) = context {
            if let Some(file) = &context.writer {
                file.flush().map_err(staging_error)?;
            }
            self.fill_info(context, file_info);
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.fill_info(context, file_info);
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> FspResult<u32> {
        if !context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY));
        }
        if let Ok(lock) = context.dir_buffer.acquire(marker.is_none(), None) {
            if marker.is_none() {
                let (children, edited) = {
                    let db = self.db()?;
                    let parent = context.node_id.as_deref();
                    (
                        db.list_children(parent).map_err(io_error)?,
                        db.edited_sizes(parent).map_err(io_error)?,
                    )
                };
                let entries = resolve_directory_entries(children);

                for special in [".", ".."] {
                    let mut info = DirInfo::<255>::new();
                    populate_file_info(
                        info.file_info_mut(),
                        true,
                        self.read_only,
                        0,
                        context.created_at,
                        context.modified_at,
                        context.index_number,
                    );
                    let _ = info.set_name(special);
                    let _ = lock.write(&mut info);
                }

                for entry in entries {
                    let mut info = DirInfo::<255>::new();
                    populate_file_info(
                        info.file_info_mut(),
                        entry.node.kind == NodeKind::Folder,
                        self.read_only,
                        edited
                            .get(&entry.node.id)
                            .copied()
                            .unwrap_or(entry.node.size_bytes),
                        entry.node.created_at,
                        entry.node.modified_at,
                        node_index_number(Some(&entry.node.id)),
                    );
                    if info.set_name(&entry.virtual_name).is_ok() {
                        let _ = lock.write(&mut info);
                    }
                }
            }
            drop(lock);
        }

        Ok(context.dir_buffer.read(marker, buffer))
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> FspResult<u32> {
        if context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY));
        }
        let node_id = context.node_id.as_deref().unwrap_or_default();
        let staged = self.staged_for(context)?;
        let size = match &staged {
            Some(file) => file.size(),
            None => {
                let node = self.db()?.get_node(node_id).map_err(io_error)?;
                node.map_or(context.size_bytes, |node| node.size_bytes)
            }
        };
        if offset >= size || buffer.is_empty() {
            return Err(FspError::NTSTATUS(STATUS_END_OF_FILE));
        }
        let left = usize::try_from(size - offset).unwrap_or(usize::MAX);
        let want = buffer.len().min(left);
        let buffer = &mut buffer[..want];
        let Some(file) = staged else {
            return Ok(self.read_uploaded(context, node_id, buffer, offset)? as u32);
        };
        let mut done = 0;
        while done < want {
            let (rest, at) = (&mut buffer[done..], offset + done as u64);
            let count = match file.read_at(rest, at).map_err(staging_error)? {
                StagedRead::Local(count) => count,
                StagedRead::Uploaded => self.read_departed(context, node_id, rest, at)?,
                StagedRead::Base(count) => {
                    self.read_uploaded(context, node_id, &mut rest[..count], at)?
                }
            };
            if count == 0 {
                break;
            }
            done += count;
        }
        Ok(done as u32)
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> FspResult<()> {
        let used = self
            .db
            .lock()
            .ok()
            .and_then(|db| db.total_active_file_bytes().ok())
            .unwrap_or(0);
        out_volume_info.total_size = display_capacity(used);
        out_volume_info.free_size = out_volume_info.total_size - used;
        out_volume_info.set_volume_label(&self.volume_label);
        Ok(())
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        self.ensure_writable()?;
        let path = file_name.to_string_lossy();
        let mut db = self.db()?;
        let (parent_id, name) = self.target_of(&db, &path)?;
        if resolve_virtual_path(&db, &path)
            .map_err(io_error)?
            .is_some()
        {
            return nt(STATUS_OBJECT_NAME_COLLISION);
        }
        if is_os_junk(name) {
            return nt(STATUS_ACCESS_DENIED);
        }
        let context = if create_options & FILE_DIRECTORY_FILE != 0 {
            let node = db
                .create_folder(parent_id.as_deref(), name, unix_now())
                .map_err(io_error)?;
            self.context(Some(node))
        } else {
            if self.read_handle.session().is_none() {
                return nt(STATUS_DEVICE_NOT_READY);
            }
            let node = db
                .create_staged_file(parent_id.as_deref(), name, unix_now())
                .map_err(io_error)?;
            self.name_taken(&db, &(parent_id, name.to_owned()), &node.id)?;
            NusaFileContext {
                writer: Some(self.begin_write(&db, &node)?),
                created: true,
                ..self.context(Some(node))
            }
        };
        drop(db);
        self.read_handle.notify_drive_changed();
        self.fill_info(&context, file_info.as_mut());
        Ok(context)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        mut buffer: &[u8],
        mut offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<u32> {
        self.ensure_writable()?;
        let Some(file) = &context.writer else {
            return nt(STATUS_ACCESS_DENIED);
        };
        let size = file.size();
        if write_to_eof {
            offset = size;
        }
        if constrained_io {
            // Tulisan dari cache Windows tidak boleh memperbesar file.
            let left = usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX);
            buffer = &buffer[..buffer.len().min(left)];
        }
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
            self.load_base(context, file, offset, end)?;
            file.write_at(part, offset).map_err(staging_error)?;
            (rest, offset) = (next, end);
        }
        self.fill_info(context, file_info);
        Ok(buffer.len() as u32)
    }

    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        creation_time: u64,
        _last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.ensure_writable()?;
        // Atribut seperti Hidden tidak disimpan vault, jadi diabaikan.
        let times = (
            win_filetime_to_unix(creation_time),
            win_filetime_to_unix(last_write_time),
        );
        if let (Some(node_id), true) = (&context.node_id, times != (None, None)) {
            self.db()?
                .set_node_times(node_id, times.0, times.1)
                .map_err(io_error)?;
            self.read_handle.notify_drive_changed();
        }
        self.fill_info(context, file_info);
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.ensure_writable()?;
        let Some(file) = &context.writer else {
            return nt(STATUS_ACCESS_DENIED);
        };
        let size = file.size();
        // Memesan ruang tidak mengubah ukuran, kecuali bila lebih kecil dari isinya.
        if new_size < size || (new_size > size && !set_allocation_size) {
            if new_size == 0 {
                context.overwritten.store(true, Ordering::Release);
            }
            self.begin_change(file)?;
            file.set_len(new_size).map_err(staging_error)?;
            self.db()?
                .set_staged_size(file.node_id(), new_size, file.base_len())
                .map_err(io_error)?;
        }
        self.fill_info(context, file_info);
        Ok(())
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> FspResult<()> {
        self.ensure_writable()?;
        let Some(node_id) = context.node_id.as_deref() else {
            return nt(STATUS_ACCESS_DENIED);
        };
        let path = new_file_name.to_string_lossy();
        let mut db = self.db()?;
        let (parent_id, name) = self.target_of(&db, &path)?;
        let replaced = match resolve_virtual_path(&db, &path).map_err(io_error)? {
            Some(ResolvedNode::Entry(entry)) if entry.node.id != node_id => {
                if !replace_if_exists {
                    return nt(STATUS_OBJECT_NAME_COLLISION);
                }
                if context.is_dir || entry.node.kind == NodeKind::Folder {
                    return nt(STATUS_ACCESS_DENIED);
                }
                Some(entry.node)
            }
            _ => None,
        };
        // Pindah tanpa ganti nama: pertahankan nama asli seperti "Foto:2026",
        // yang di Windows tampil sebagai "Foto_2026".
        let before = db.get_node(node_id).map_err(io_error)?;
        let original = before
            .as_ref()
            .map(|n| n.name.clone())
            .filter(|original| sanitize_windows_name(original) == name);
        db.relocate_node(
            node_id,
            parent_id.as_deref(),
            original.as_deref().unwrap_or(name),
            replaced.as_ref().map(|node| node.id.as_str()),
            unix_now(),
        )
        .map_err(|err| match err {
            DbError::NameTaken(_) => FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION),
            DbError::MoveIntoDescendant(_) => FspError::NTSTATUS(STATUS_ACCESS_DENIED),
            err => io_error(err),
        })?;
        // Wadah kosong yang dibuat Windows untuk `ReplaceFile` tidak perlu ke Sampah.
        if let Some(old) = replaced
            && (old.size_bytes == 0 || is_temp_name(&old.name))
            && db.awaits_first_upload(&old.id).map_err(io_error)?
        {
            self.read_handle
                .staging()
                .discard(&mut db, &old.id, unix_now())
                .map_err(io_error)?;
        }
        if let (Some(before), false) = (before, context.is_dir) {
            self.name_taken(&db, &(parent_id, name.to_owned()), node_id)?;
            let mut replacements = self.replacements.lock().map_err(io_error)?;
            replacements.left(&(before.parent_id, before.name), node_id);
        }
        self.read_handle.notify_drive_changed();
        Ok(())
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> FspResult<()> {
        self.ensure_writable()?;
        let Some(node_id) = context.node_id.as_deref() else {
            return nt(STATUS_ACCESS_DENIED);
        };
        // Hanya izin; pemindahan ke Sampah terjadi di `cleanup`.
        if delete_file
            && context.is_dir
            && !self
                .db()?
                .list_children(Some(node_id))
                .map_err(io_error)?
                .is_empty()
        {
            return nt(STATUS_DIRECTORY_NOT_EMPTY);
        }
        Ok(())
    }

    fn overwrite(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.set_file_size(context, 0, false, file_info)
    }
}

pub struct MountedHost {
    host: FileSystemHost<NusaDiskFs>,
    stopping: Arc<AtomicBool>,
}

impl MountedHost {
    pub fn mount(
        config: &MountConfig,
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
    ) -> Result<Self, VfsError> {
        Self::mount_limited(config, read_handle, cache, u64::MAX)
    }

    fn mount_limited(
        config: &MountConfig,
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
        staging_limit: u64,
    ) -> Result<Self, VfsError> {
        let _init = ensure_winfsp_initialized()?;
        let db =
            VaultDb::open(read_handle.db_path()).map_err(|err| VfsError::Io(err.to_string()))?;

        let created_at = unix_now();

        let fs = NusaDiskFs {
            db: Mutex::new(db),
            read_handle,
            cache,
            volume_label: config.volume_label().to_owned(),
            created_at,
            read_only: config.is_readonly(),
            recently_deleted: Mutex::default(),
            replacements: Mutex::default(),
            stopping: Arc::default(),
            staging_limit,
        };
        let stopping = Arc::clone(&fs.stopping);

        let mut volume_params = VolumeParams::new();
        volume_params
            .sector_size(SECTOR_SIZE)
            .sectors_per_allocation_unit(1)
            .volume_creation_time(unix_to_win_filetime(created_at))
            .volume_serial_number(0x4E55_5341)
            .file_info_timeout(1000)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .read_only_volume(config.is_readonly())
            // Tanpa ini Windows menunda `close` selama isinya masih di cache, dan
            // file baru tidak kunjung diunggah.
            .flush_and_purge_on_cleanup(true)
            .filesystem_name("NusaDisk");

        let mut host: FileSystemHost<NusaDiskFs> = FileSystemHost::new(volume_params, fs)
            .map_err(|err| VfsError::MountFailed(format!("FileSystemHost::new failed: {err}")))?;
        let mount_point = format!("{}:", config.drive_letter());
        host.mount(mount_point)
            .map_err(|err| VfsError::MountFailed(format!("WinFsp mount failed: {err}")))?;
        if let Err(err) = host.start() {
            host.unmount();
            return Err(VfsError::MountFailed(format!(
                "WinFsp dispatcher start failed: {err}"
            )));
        }

        info!(
            drive = %config.drive_letter(),
            label = %config.volume_label(),
            read_only = config.is_readonly(),
            "NusaDisk WinFsp drive mounted"
        );
        Ok(Self { host, stopping })
    }

    pub fn unmount(mut self) {
        self.stopping.store(true, Ordering::Release);
        self.host.unmount();
        self.host.stop();
        info!("NusaDisk WinFsp drive unmounted");
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, FileTimes, OpenOptions};
    use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use nusadisk_core::db::{TransferDirection, TransferStatus};
    use nusadisk_core::staging::{ClaimOutcome, upload_staged_file};
    use nusadisk_core::telegram::{MockBlobTransport, TelegramChannelInfo};
    use nusadisk_core::vault::VaultState;
    use nusadisk_core::{EngineCommand, EngineEvent, EngineHandle};
    use windows_sys::Win32::Foundation::GENERIC_WRITE;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_DELETE_ON_CLOSE, GetDiskFreeSpaceExW, ReplaceFileW,
    };

    use super::*;
    use crate::available_drive_letters;

    const ERROR_WRITE_PROTECT: i32 = 19;
    const ERROR_DISK_FULL: i32 = 112;
    const MIB: u64 = 1 << 20;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;

    #[test]
    fn capacity_shows_the_contents_but_never_fills_up() {
        assert_eq!(display_capacity(0), PIB);
        assert_eq!(display_capacity(40 << 30), PIB);
        assert_eq!(display_capacity(PIB), 2 * PIB);
        assert!(display_capacity(i64::MAX as u64) > i64::MAX as u64);
    }

    /// Kapasitas total dan ruang kosong seperti yang dilihat Windows.
    fn capacity(root: &Path) -> (u64, u64) {
        let wide = to_wide_null(&root.to_string_lossy());
        let (mut total, mut free) = (0u64, 0u64);
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), &mut total, &mut free)
        };
        assert_ne!(ok, 0);
        (total, free)
    }

    /// Memasang drive sungguhan dengan vault sementara dan memakainya lewat API
    /// file Windows biasa.
    #[test]
    #[ignore = "butuh driver WinFsp: cargo test -p nusadisk-vfs -- --ignored"]
    fn mounted_drive_manages_folders_and_names() {
        let dir = std::env::temp_dir().join(format!("nusadisk-drive-{}", std::process::id()));
        let engine = EngineHandle::start_with_data_dir(dir.clone()).unwrap();
        let mount = |readonly| {
            let letter = available_drive_letters()[0];
            let config = MountConfig::new(letter, "Uji")
                .unwrap()
                .with_readonly(readonly);
            let cache = Arc::new(CachedBlockReader::new(dir.join("cache"), 1024 * 1024));
            let host = MountedHost::mount(&config, engine.read_handle(), cache).unwrap();
            (host, PathBuf::from(format!("{letter}:\\")))
        };
        // Vault kosong pun tetap terbaca sebagai drive yang sah.
        let (host, root) = mount(true);
        assert_eq!(capacity(&root), (PIB, PIB));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        host.unmount();

        let (host, root) = mount(false);
        let mut db = VaultDb::open(engine.read_handle().db_path()).unwrap();
        let add_file = |db: &VaultDb, folder: &Path, name: &str, hash: u8| {
            let path = folder.strip_prefix(&root).unwrap();
            let Some(ResolvedNode::Entry(parent)) =
                resolve_virtual_path(db, &path.to_string_lossy()).unwrap()
            else {
                panic!("folder {path:?} tidak ada di vault");
            };
            db.create_file_node(Some(&parent.node.id), name, 0, None, &[hash; 32], 1)
                .unwrap()
                .id
        };

        // Membuat folder.
        let (a, sub) = (root.join("A"), root.join("A").join("Sub"));
        fs::create_dir_all(&sub).unwrap();
        let taken = fs::create_dir(root.join("a")).unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        assert!(fs::create_dir(root.join("$RECYCLE.BIN")).is_err());
        assert!(fs::create_dir(root.join("Tidak Ada").join("X")).is_err());

        // Vault terkunci tidak menerima file baru, dan file lama tidak tersentuh.
        let one = add_file(&db, &a, "satu.txt", 1);
        assert!(fs::write(root.join("baru.txt"), b"x").is_err());
        assert!(!root.join("baru.txt").exists());
        let write_old = fs::write(a.join("satu.txt"), b"x").unwrap_err();
        assert_eq!(write_old.raw_os_error(), Some(ERROR_WRITE_PROTECT));
        assert!(db.get_node(&one).unwrap().is_some());

        // Pindah + ganti nama, ganti huruf besar/kecil, dan menimpa.
        fs::rename(a.join("satu.txt"), sub.join("dua.txt")).unwrap();
        fs::rename(sub.join("dua.txt"), sub.join("DUA.txt")).unwrap();
        assert_eq!(db.get_node(&one).unwrap().unwrap().name, "DUA.txt");
        let two = add_file(&db, &a, "pengganti.txt", 2);
        fs::rename(a.join("pengganti.txt"), sub.join("DUA.txt")).unwrap();
        assert!(db.get_node(&one).unwrap().is_none(), "yang lama di Sampah");
        assert!(fs::rename(&a, sub.join("A")).is_err(), "ke dalam dirinya");

        // Waktu ubah.
        let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .open(sub.join("DUA.txt"))
            .unwrap()
            .set_times(FileTimes::new().set_modified(time))
            .unwrap();
        assert_eq!(
            fs::metadata(sub.join("DUA.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            time
        );

        // Folder berisi ditolak; hapus rekursif menjadi satu entri Sampah yang utuh.
        let not_empty = fs::remove_dir(&a).unwrap_err();
        assert_eq!(not_empty.kind(), ErrorKind::DirectoryNotEmpty);
        let Some(ResolvedNode::Entry(folder)) = resolve_virtual_path(&db, "A").unwrap() else {
            panic!("A harus masih ada");
        };
        // Lewati pergantian detik, supaya pengelompokan benar-benar diuji.
        fs::remove_file(sub.join("DUA.txt")).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        fs::remove_dir_all(&a).unwrap();
        assert!(!a.exists());
        let trash = db.list_trashed_nodes(None).unwrap();
        let whole = trash.iter().find(|t| t.node.id == folder.node.id).unwrap();
        // Entri kedua adalah file yang tadi ditimpa.
        assert_eq!((trash.len(), whole.descendant_count), (2, 2));
        db.restore_node(&folder.node.id, 1).unwrap();
        assert!(db.get_node(&two).unwrap().is_some());
        let used = 5 * 1024 * 1024 * 1024;
        db.create_file_node(Some(&folder.node.id), "besar.bin", used, None, &[9; 32], 1)
            .unwrap();
        std::thread::sleep(Duration::from_millis(1100)); // cache info Windows: 1 detik
        assert!(sub.join("DUA.txt").exists());
        // Bagian terpakai yang tampil di Explorer sama dengan isi vault.
        assert_eq!(capacity(&root), (PIB, PIB - used));
        host.unmount();

        // Mode hanya baca.
        let (host, root) = mount(true);
        assert_eq!(capacity(&root), (PIB, PIB - used));
        assert!(fs::create_dir(root.join("B")).is_err());
        assert!(fs::rename(root.join("A"), root.join("B")).is_err());
        assert!(fs::remove_dir_all(root.join("A")).is_err());
        assert!(root.join("A").join("Sub").join("DUA.txt").exists());
        host.unmount();
        drop((db, engine));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Vault terbuka dengan Telegram tiruan.
    fn open_vault(dir: &Path) -> (EngineHandle, Arc<MockBlobTransport>) {
        let engine = EngineHandle::start_with_data_dir(dir.to_owned()).unwrap();
        let events = engine.events();
        engine
            .send(EngineCommand::InitializeVault {
                passphrase: "hanya-untuk-tes".to_owned(),
                channel: Some(TelegramChannelInfo {
                    channel_id: 7,
                    access_hash: 1,
                    title: "Uji".to_owned(),
                }),
            })
            .unwrap();
        while !matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        ) {}
        let telegram = Arc::new(MockBlobTransport::new());
        while engine.read_handle().session().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let session = engine.read_handle().session().unwrap();
        session.transport.set_fallback(Some(telegram.clone()));
        (engine, telegram)
    }

    /// Menggantikan worker engine: mengunggah semua yang ada di antrean.
    async fn upload_queue(handle: &VaultReadHandle, telegram: &MockBlobTransport) {
        let db = VaultDb::open(handle.db_path()).unwrap();
        let session = handle.session().unwrap();
        for job in db.list_transfer_jobs(100).unwrap() {
            if job.status != TransferStatus::Queued {
                continue;
            }
            assert_eq!(job.direction, TransferDirection::Upload);
            let id = job.node_id.as_deref().unwrap();
            let claim = handle.staging().claim(&db, &session.root_key, id).unwrap();
            let ClaimOutcome::Ready(claim) = claim else {
                continue;
            };
            let set = |status| {
                let (done, total) = (job.bytes_done, job.bytes_total);
                db.update_transfer_job(&job.id, status, done, total, None, None, 1)
                    .unwrap();
            };
            set(TransferStatus::Running);
            let done = upload_staged_file(
                handle.db_path(),
                handle.staging(),
                telegram,
                &session.root_key,
                session.channel.as_ref().unwrap(),
                &claim,
                1,
                Arc::new(|_| {}),
                Arc::new(|| false),
            )
            .await;
            set(if done.is_ok() {
                TransferStatus::Completed
            } else {
                TransferStatus::Failed
            });
        }
    }

    fn db_jobs(handle: &VaultReadHandle) -> Vec<nusadisk_core::db::TransferJobRecord> {
        let db = VaultDb::open(handle.db_path()).unwrap();
        db.list_transfer_jobs(100).unwrap()
    }

    fn pause(handle: &VaultReadHandle, id: &str) {
        let db = VaultDb::open(handle.db_path()).unwrap();
        db.update_transfer_job(id, TransferStatus::Paused, 0, 0, None, None, 1)
            .unwrap();
    }

    fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
        for _ in 0..1200 {
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("tidak terjadi: {what}");
    }

    #[test]
    #[ignore = "memasang drive WinFsp sungguhan; jalankan dengan --ignored"]
    fn mounted_drive_edits_uploaded_files() {
        let dir = std::env::temp_dir().join(format!("nusadisk-edit-{}", std::process::id()));
        let (engine, telegram) = open_vault(&dir);
        let handle = engine.read_handle();
        let mount = || {
            // Huruf lain dari tes yang berjalan bersamaan.
            let letters = available_drive_letters();
            let letter = letters[letters.len() / 2];
            let config = MountConfig::new(letter, "Uji").unwrap();
            let cache = Arc::new(CachedBlockReader::new(dir.join("cache"), 64 * MIB));
            // Lebih kecil dari file yang diedit.
            let host = MountedHost::mount_limited(&config, engine.read_handle(), cache, 140 * MIB)
                .unwrap();
            (host, PathBuf::from(format!("{letter}:\\")))
        };
        let (host, root) = mount();
        let db = VaultDb::open(handle.db_path()).unwrap();
        let find = |name: &str| match resolve_virtual_path(&db, name).unwrap() {
            Some(ResolvedNode::Entry(entry)) => Some(entry.node),
            _ => None,
        };
        // Menunggu semua tulisan terunggah.
        let settle = || {
            wait_until("semua terunggah", || {
                handle
                    .rt_handle()
                    .block_on(upload_queue(&handle, &telegram));
                handle.staging().used_bytes() == 0
                    && fs::read_dir(&root).unwrap().flatten().all(|entry| {
                        let name = entry.file_name().into_string().unwrap();
                        find(&name).is_some_and(|node| !db.is_staged(&node.id).unwrap())
                    })
            });
        };
        let trash = || {
            let mut names: Vec<_> = db
                .list_trashed_nodes(None)
                .unwrap()
                .into_iter()
                .map(|item| (item.node.name, item.node.size_bytes))
                .collect();
            names.sort();
            names
        };
        let clear = || {
            let mut db = VaultDb::open(handle.db_path()).unwrap();
            db.empty_trash(1).unwrap();
        };
        let version = |name: &str, size: usize| (name.to_owned(), size as u64);

        let note = root.join("catatan.txt");
        fs::write(&note, b"baris satu\n").unwrap();
        settle();
        let id = find("catatan.txt").unwrap().id;

        // Dibuka baca-tulis tanpa mengubah apa pun: tidak ada versi baru.
        drop(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&note)
                .unwrap(),
        );
        assert!(!db.is_staged(&id).unwrap());

        // Menambah di akhir; handle lain dan daftar folder langsung ikut berubah.
        let mut reader = fs::File::open(&note).unwrap();
        let mut append = OpenOptions::new().append(true).open(&note).unwrap();
        append.write_all(b"baris dua\n").unwrap();
        drop(append);
        assert_eq!(fs::read(&note).unwrap(), b"baris satu\nbaris dua\n");
        let mut seen = String::new();
        reader.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "baris satu\nbaris dua\n");
        drop(reader);
        let listed = fs::read_dir(&root).unwrap().next().unwrap().unwrap();
        assert_eq!(listed.metadata().unwrap().len(), 21);
        // Aplikasi NusaDisk masih memakai isi lama sampai selesai diunggah.
        assert_eq!(find("catatan.txt").unwrap().size_bytes, 11);
        settle();
        let node = find("catatan.txt").unwrap();
        assert_eq!((&node.id, node.size_bytes), (&id, 21));
        assert_eq!(fs::read(&note).unwrap(), b"baris satu\nbaris dua\n");
        assert_eq!(trash(), [version("catatan.txt", 11)]);

        // Menimpa seluruh isi, dua kali sebelum sempat diunggah.
        fs::write(&note, b"satu").unwrap();
        fs::write(&note, b"isi baru").unwrap();
        settle();
        assert_eq!(fs::read(&note).unwrap(), b"isi baru");
        assert_eq!(trash().len(), 2);
        clear();

        // Penyalinan yang batal menghapus tujuannya: isi lama tetap ada.
        let mut cancelled = OpenOptions::new()
            .access_mode(GENERIC_WRITE | DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&note)
            .unwrap();
        cancelled.set_len(0).unwrap();
        cancelled.write_all(b"setengah").unwrap();
        drop(cancelled);
        assert_eq!(fs::read(&note).unwrap(), b"isi baru");
        assert!(trash().is_empty());

        // Office: singkirkan yang lama, beri namanya ke yang baru, hapus yang lama.
        fs::write(root.join("~WRD0001.tmp"), b"isi dari Word").unwrap();
        fs::rename(&note, root.join("~WRL0002.tmp")).unwrap();
        fs::rename(root.join("~WRD0001.tmp"), &note).unwrap();
        fs::remove_file(root.join("~WRL0002.tmp")).unwrap();
        settle();
        assert_eq!(fs::read(&note).unwrap(), b"isi dari Word");
        assert_eq!(trash(), [version("catatan.txt", 8)]);

        // ReplaceFile, dipakai banyak aplikasi untuk simpan aman.
        fs::write(root.join("baru.tmp"), b"isi pengganti").unwrap();
        let (to, from) = (
            to_wide_null(&note.to_string_lossy()),
            to_wide_null(&root.join("baru.tmp").to_string_lossy()),
        );
        let replaced = unsafe {
            ReplaceFileW(
                to.as_ptr(),
                from.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_ne!(replaced, 0, "{}", std::io::Error::last_os_error());
        settle();
        assert_eq!(fs::read(&note).unwrap(), b"isi pengganti");
        assert_eq!(
            trash(),
            [version("catatan.txt", 8), version("catatan.txt", 13)]
        );

        // Hapus dulu, lalu buat lagi dengan nama yang sama; paling banyak 5 versi.
        for number in 0..6 {
            fs::remove_file(&note).unwrap();
            fs::write(&note, format!("ulang {number}")).unwrap();
            settle();
        }
        assert_eq!(trash().len(), 5);
        clear();

        // Ganti nama biasa oleh pengguna bukan simpanan aplikasi.
        fs::rename(&note, root.join("arsip.txt")).unwrap();
        fs::remove_file(root.join("arsip.txt")).unwrap();
        assert_eq!(trash(), [version("arsip.txt", 7)]);
        clear();

        // File yang lebih besar dari penampungan: edit kecil, lalu ditimpa.
        let big = root.join("besar.bin");
        let mut bytes: Vec<u8> = (0..200 * MIB / 8 + 1)
            .flat_map(|n: u64| n.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes())
            .collect();
        let while_uploading = |work: &mut dyn FnMut()| {
            let stop = AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let started = Instant::now();
                    while !stop.load(Ordering::Acquire) && started.elapsed().as_secs() < 30 {
                        handle
                            .rt_handle()
                            .block_on(upload_queue(&handle, &telegram));
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
                work();
                wait_until("penampungan kosong", || handle.staging().used_bytes() == 0);
                stop.store(true, Ordering::Release);
            });
        };
        while_uploading(&mut || fs::write(&big, &bytes).unwrap());
        settle();
        let blobs = db.vault_stats().unwrap().telegram_blob_count;
        let mut edit = OpenOptions::new().write(true).open(&big).unwrap();
        for at in [5usize, 70 << 20, bytes.len() - 3] {
            edit.seek(SeekFrom::Start(at as u64)).unwrap();
            edit.write_all(b"EDIT").unwrap();
            bytes.resize(bytes.len().max(at + 4), 0);
            bytes[at..at + 4].copy_from_slice(b"EDIT");
        }
        drop(edit);
        assert!(handle.staging().used_bytes() < 20 * MIB);
        assert!(fs::read(&big).unwrap() == bytes);
        // Segmen pertama tidak disentuh lagi: hanya yang berubah yang diunggah.
        settle();
        assert!(fs::read(&big).unwrap() == bytes);
        assert_eq!(
            find("besar.bin").unwrap().blake3_hash,
            Some(*blake3::hash(&bytes).as_bytes())
        );
        assert_eq!(db.vault_stats().unwrap().telegram_blob_count, blobs + 3);
        let mut tail = OpenOptions::new().append(true).open(&big).unwrap();
        tail.write_all(b"ekor").unwrap();
        drop(tail);
        bytes.extend_from_slice(b"ekor");
        settle();
        assert_eq!(db.vault_stats().unwrap().telegram_blob_count, blobs + 4);
        assert!(fs::read(&big).unwrap() == bytes);
        bytes.reverse();
        while_uploading(&mut || fs::write(&big, &bytes).unwrap());
        settle();
        assert!(fs::read(&big).unwrap() == bytes);

        // Drive dilepas di tengah pengeditan: isi lama tetap ada.
        let mut cut = OpenOptions::new().write(true).open(&big).unwrap();
        cut.set_len(0).unwrap();
        cut.write_all(b"putus").unwrap();
        host.unmount();
        drop(cut);
        let (host, root) = mount();
        assert!(fs::read(root.join("besar.bin")).unwrap() == bytes);
        assert_eq!(handle.staging().used_bytes(), 0);
        host.unmount();
        drop((db, engine));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "memasang drive WinFsp sungguhan; jalankan dengan --ignored"]
    fn mounted_drive_stores_new_files() {
        let dir = std::env::temp_dir().join(format!("nusadisk-tulis-{}", std::process::id()));
        let (engine, telegram) = open_vault(&dir);
        let handle = engine.read_handle();
        let mount = |limit| {
            let letter = *available_drive_letters().last().unwrap();
            let config = MountConfig::new(letter, "Uji").unwrap();
            let cache = Arc::new(CachedBlockReader::new(dir.join("cache"), 64 * MIB));
            let host =
                MountedHost::mount_limited(&config, engine.read_handle(), cache, limit).unwrap();
            (host, PathBuf::from(format!("{letter}:\\")))
        };
        let (host, root) = mount(u64::MAX);
        let db = VaultDb::open(handle.db_path()).unwrap();
        let find = |name: &str| match resolve_virtual_path(&db, name).unwrap() {
            Some(ResolvedNode::Entry(entry)) => Some(entry.node),
            _ => None,
        };
        let queued = |name: &str| {
            db_jobs(&handle)
                .iter()
                .any(|job| job.local_path == name && job.status == TransferStatus::Queued)
        };
        let upload = || {
            handle
                .rt_handle()
                .block_on(upload_queue(&handle, &telegram))
        };

        // Tulis, baca kembali, dan tambahi sebelum diunggah.
        let note = root.join("catatan.txt");
        fs::write(&note, b"baris satu\n").unwrap();
        let mut append = OpenOptions::new().append(true).open(&note).unwrap();
        append.write_all(b"baris dua\n").unwrap();
        drop(append);
        assert_eq!(fs::read(&note).unwrap(), b"baris satu\nbaris dua\n");
        assert_eq!(fs::metadata(&note).unwrap().len(), 21);
        fs::write(root.join("kosong.txt"), b"").unwrap();

        // Simpan ala editor: file sementara tidak diunggah sampai diganti nama.
        fs::write(root.join("surat.tmp"), b"isi surat").unwrap();
        fs::write(root.join("buang.tmp"), b"x").unwrap();
        fs::remove_file(root.join("buang.tmp")).unwrap();
        wait_until("catatan masuk antrean", || queued("catatan.txt"));
        assert!(!queued("surat.tmp"));
        fs::rename(root.join("surat.tmp"), root.join("surat.txt")).unwrap();
        wait_until("surat masuk antrean", || queued("surat.txt"));
        assert!(db.list_trashed_nodes(None).unwrap().is_empty());

        upload();
        for (name, text) in [
            ("catatan.txt", "baris satu\nbaris dua\n"),
            ("surat.txt", "isi surat"),
        ] {
            assert!(find(name).unwrap().blake3_hash.is_some(), "{name}");
            assert_eq!(fs::read_to_string(root.join(name)).unwrap(), text);
        }
        assert_eq!(handle.staging().used_bytes(), 0);

        // File kosong yang sudah selesai (menu New) masih bisa diisi.
        wait_until("file kosong selesai", || {
            !db.is_staged(&find("kosong.txt").unwrap().id).unwrap()
        });
        fs::write(root.join("kosong.txt"), b"diisi").unwrap();
        wait_until("isian masuk antrean", || queued("kosong.txt"));
        upload();
        assert_eq!(fs::read(root.join("kosong.txt")).unwrap(), b"diisi");

        // Dihapus sebelum sempat diunggah: ke Sampah, dan tetap diunggah.
        fs::write(root.join("sayang.txt"), b"jangan hilang").unwrap();
        let kept = find("sayang.txt").unwrap().id;
        fs::remove_file(root.join("sayang.txt")).unwrap();
        wait_until("sayang masuk antrean", || queued("sayang.txt"));
        upload();
        let kept = db.list_trashed_nodes(None).unwrap()[0].node.id == kept;
        assert!(kept && handle.staging().used_bytes() == 0);

        // Drive dilepas saat file masih ditulis.
        let mut cut = fs::File::create(root.join("putus.bin")).unwrap();
        cut.write_all(b"setengah").unwrap();
        host.unmount();
        drop(cut);
        assert!(find("putus.bin").is_none());

        // Penampungan hanya 140 MiB, file-nya 200 MiB.
        let (host, root) = mount(140 * MIB);
        let source = dir.join("besar.bin");
        let bytes: Vec<u8> = (0..200 * MIB / 8 + 1)
            .flat_map(|n: u64| n.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes())
            .collect();
        fs::write(&source, &bytes).unwrap();
        // Tidak ada yang mengunggah: ditolak, dan sisa salinannya tidak tertinggal.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_until("besar mulai berangkat", || queued("penuh.bin"));
                for job in db_jobs(&handle) {
                    if job.local_path == "penuh.bin" {
                        pause(&handle, &job.id);
                    }
                }
            });
            let full = fs::copy(&source, root.join("penuh.bin")).unwrap_err();
            assert_eq!(full.raw_os_error(), Some(ERROR_DISK_FULL));
        });
        wait_until("sisa salinan dibuang", || find("penuh.bin").is_none());
        assert_eq!(handle.staging().used_bytes(), 0);
        assert_eq!(db.list_trashed_nodes(None).unwrap().len(), 1);

        let stop = AtomicBool::new(false);
        let most = std::thread::scope(|scope| {
            let uploader = scope.spawn(|| {
                let mut most = 0;
                while !stop.load(Ordering::Acquire) {
                    most = most.max(handle.staging().used_bytes());
                    upload();
                    std::thread::sleep(Duration::from_millis(50));
                }
                most
            });
            fs::copy(&source, root.join("besar.bin")).unwrap();
            // Sebagian sudah di Telegram, sebagian masih di penampungan.
            assert!(fs::read(root.join("besar.bin")).unwrap() == bytes);
            wait_until("besar selesai", || {
                find("besar.bin").unwrap().blake3_hash.is_some()
            });
            stop.store(true, Ordering::Release);
            uploader.join().unwrap()
        });
        assert!(most <= 140 * MIB, "{most}");
        let hash = find("besar.bin").unwrap().blake3_hash;
        assert_eq!(hash, Some(*blake3::hash(&bytes).as_bytes()));
        assert!(fs::read(root.join("besar.bin")).unwrap() == bytes);
        host.unmount();
        drop((db, engine));
        let _ = fs::remove_dir_all(&dir);
    }
}
