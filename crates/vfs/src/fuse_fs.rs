//! Penerjemah FUSE untuk Linux: mengubah permintaan kernel menjadi panggilan ke
//! [`Drive`] dan [`DriveError`] menjadi kode galat Linux.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::{
    BackgroundSession, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation,
    INodeNo, InitFlags, KernelConfig, LockOwner, Mode, MountOption, OpenAccMode, OpenFlags, Owner,
    RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyStatfs, ReplyWrite, Request, SecurityContext, Session, SessionACL,
    SessionUnmounter, SetAttr, TimeOrNow, WriteFlags,
};
use nusadisk_core::VaultReadHandle;
use nusadisk_core::db::{NodeKind, NodeRecord, VaultDb};
use rustix::fs::OFlags;
use tracing::{info, warn};

use crate::cache::CachedBlockReader;
use crate::drive::{Drive, DriveError, DriveResult, Handle, check_new_name, io_error, unix_now};
use crate::mount_point;
use crate::path::{display_name, is_os_junk, node_index_number};
use crate::{MountConfig, VfsError};

/// Atribut dan nama boleh disimpan kernel selama ini, sama seperti WinFsp.
const TTL: Duration = Duration::from_secs(1);

/// Tulisan besar tiba dalam satu permintaan, sebesar satuan enkripsi penampungan.
const MAX_WRITE: u32 = 1 << 20;

/// Nama terpanjang yang diterima kernel; satu saja yang lebih panjang membuat
/// seluruh folder gagal dibaca.
const MAX_NAME_BYTES: usize = 1024;

const BLOCK: u32 = 4096;

// ponytail: 8 penulis yang ditahan bersamaan karena disk penuh ikut menahan
// pembacaan; balas dari thread terpisah bila itu terjadi di pemakaian nyata.
const THREADS: usize = 8;

impl From<DriveError> for Errno {
    fn from(err: DriveError) -> Self {
        match err {
            DriveError::NotFound | DriveError::PathNotFound => Errno::ENOENT,
            DriveError::Exists => Errno::EEXIST,
            DriveError::NotEmpty => Errno::ENOTEMPTY,
            DriveError::IsDirectory => Errno::EISDIR,
            DriveError::NotADirectory => Errno::ENOTDIR,
            DriveError::InvalidName | DriveError::IntoItself => Errno::EINVAL,
            DriveError::AccessDenied => Errno::EACCES,
            DriveError::ReadOnly | DriveError::NotReady => Errno::EROFS,
            DriveError::NoSpace => Errno::ENOSPC,
            DriveError::Busy => Errno::EBUSY,
            DriveError::EndOfFile | DriveError::Io => Errno::EIO,
        }
    }
}

struct OpenFile {
    handle: Handle,
    /// Waktu tulisan terakhir yang belum dicatat di vault; `0` bila tidak ada.
    written_at: AtomicI64,
    /// Ada tulisan yang belum disimpan lewat `flush` (dikirim setiap `close`) atau
    /// `fsync`.
    dirty: AtomicBool,
}

impl OpenFile {
    /// Salinan yang terputus karena drive dilepas. Dibatalkan, bukan disimpan
    /// separuh; suntingan pada file lama selalu disimpan.
    fn is_interrupted_copy(&self, drive: &Drive) -> bool {
        self.dirty.load(Ordering::Acquire) && drive.is_copy(&self.handle)
    }

    fn node_id(&self) -> &str {
        self.handle.node_id.as_deref().unwrap_or_default()
    }

    /// Mencatat waktu tulisan terakhir, kecuali aplikasi sudah mengatur waktunya
    /// sendiri sesudah itu.
    fn save_written_at(&self, drive: &Drive) -> DriveResult<()> {
        match self.written_at.swap(0, Ordering::AcqRel) {
            0 => Ok(()),
            at => drive.set_times(self.node_id(), None, Some(at)),
        }
    }
}

type OpenFiles = Mutex<HashMap<u64, Arc<OpenFile>>>;

type Listing = Vec<(INodeNo, FileType, String)>;

/// Urutan kunci: `gate`, lalu [`Drive::db`], lalu isi struct ini.
struct FuseFs {
    drive: Arc<Drive>,
    /// Dipegang selama vault diubah, supaya tidak ada tulisan yang masih berjalan
    /// saat drive selesai dilepas.
    gate: Arc<RwLock<()>>,
    /// ID node untuk tiap inode yang pernah dilihat kernel.
    // ponytail: tumbuh seiring item yang pernah dilihat; pakai `forget` bila
    // memorinya terasa.
    nodes: Mutex<HashMap<u64, String>>,
    files: Arc<OpenFiles>,
    /// Isi folder saat dibuka, supaya urutannya tetap selama dibaca.
    folders: Mutex<HashMap<u64, Arc<Listing>>>,
    /// File yang dihapus selagi terbuka dan dibuang begitu ditutup.
    discard_on_close: Mutex<HashSet<String>>,
    next_handle: AtomicU64,
    uid: u32,
    gid: u32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn time_of(secs: i64) -> SystemTime {
    let distance = Duration::from_secs(secs.unsigned_abs());
    if secs < 0 {
        UNIX_EPOCH - distance
    } else {
        UNIX_EPOCH + distance
    }
}

fn secs_of(time: TimeOrNow) -> i64 {
    let time = match time {
        TimeOrNow::SpecificTime(time) => time,
        TimeOrNow::Now => SystemTime::now(),
    };
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    }
}

fn kind_of(node: &NodeRecord) -> FileType {
    match node.kind {
        NodeKind::Folder => FileType::Directory,
        _ => FileType::RegularFile,
    }
}

impl FuseFs {
    fn new(drive: Arc<Drive>, gate: Arc<RwLock<()>>) -> Self {
        Self {
            drive,
            gate,
            nodes: Mutex::default(),
            files: Arc::default(),
            folders: Mutex::default(),
            discard_on_close: Mutex::default(),
            next_handle: AtomicU64::new(1),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
        }
    }

    /// Setelah drive dilepas, file yang masih dipegang aplikasi lain tidak dilayani.
    fn ensure_mounted(&self) -> DriveResult<()> {
        if self.drive.is_stopping() {
            return Err(DriveError::Io);
        }
        Ok(())
    }

    /// Menahan pelepasan drive selama nilai kembaliannya hidup.
    fn hold(&self) -> DriveResult<RwLockReadGuard<'_, ()>> {
        let guard = self.gate.read().map_err(io_error)?;
        self.ensure_mounted()?;
        Ok(guard)
    }

    /// Izin mengubah vault, berlaku selama nilai kembaliannya hidup.
    fn change(&self) -> DriveResult<RwLockReadGuard<'_, ()>> {
        self.drive.ensure_writable()?;
        self.hold()
    }

    /// ID node di balik `ino`; `None` untuk root.
    fn node_id(&self, ino: INodeNo) -> DriveResult<Option<String>> {
        if ino == INodeNo::ROOT {
            return Ok(None);
        }
        let id = lock(&self.nodes).get(&ino.0).cloned();
        id.map(Some).ok_or(DriveError::NotFound)
    }

    fn file(&self, fh: FileHandle) -> DriveResult<Arc<OpenFile>> {
        let file = lock(&self.files).get(&fh.0).cloned();
        file.ok_or(DriveError::Io)
    }

    fn open_files(&self, node_id: &str) -> Vec<Arc<OpenFile>> {
        lock(&self.files)
            .values()
            .filter(|file| file.node_id() == node_id)
            .cloned()
            .collect()
    }

    fn next_handle(&self) -> u64 {
        self.next_handle.fetch_add(1, Ordering::Relaxed)
    }

    fn add_file(&self, handle: Handle) -> FileHandle {
        let fh = self.next_handle();
        let file = OpenFile {
            dirty: AtomicBool::new(self.drive.is_copy(&handle)),
            handle,
            written_at: AtomicI64::new(0),
        };
        lock(&self.files).insert(fh, Arc::new(file));
        FileHandle(fh)
    }

    /// Item yang tampil persis sebagai `name` di folder `parent`.
    fn find(&self, db: &VaultDb, parent: Option<&str>, name: &OsStr) -> DriveResult<NodeRecord> {
        let name = name.to_str().ok_or(DriveError::NotFound)?;
        // Tanpa membaca seluruh isi folder, yang membuat `ls -l` di folder besar
        // sangat lambat. Aman, karena nama asli tidak pernah tampil pada item lain.
        let named = db.find_child_by_name(parent, name).map_err(io_error)?;
        if let Some(node) = named
            && node.name == name
            && display_name(name) == name
        {
            return Ok(node);
        }
        self.drive
            .children(db, parent)?
            .into_iter()
            .find(|(entry, _)| entry.virtual_name == name)
            .map(|(entry, _)| entry.node)
            .ok_or(DriveError::NotFound)
    }

    /// Item di `parent` yang namanya bentrok dengan `name`, beserta nama tampilnya.
    /// Vault tidak membedakan huruf besar dan kecil.
    fn find_clash(
        &self,
        db: &VaultDb,
        parent: Option<&str>,
        name: &str,
    ) -> DriveResult<Option<(NodeRecord, String)>> {
        let wanted = name.to_lowercase();
        Ok(self
            .drive
            .children(db, parent)?
            .into_iter()
            .find(|(entry, _)| entry.virtual_name.to_lowercase() == wanted)
            .map(|(entry, _)| (entry.node, entry.virtual_name)))
    }

    /// Folder induk yang masih ada, dan nama yang boleh dipakai di dalamnya.
    fn target<'n>(
        &self,
        db: &VaultDb,
        parent: INodeNo,
        name: &'n OsStr,
    ) -> DriveResult<(Option<String>, &'n str)> {
        let name = check_new_name(name)?;
        if is_os_junk(name) {
            return Err(DriveError::AccessDenied);
        }
        let parent = self.node_id(parent)?;
        if let Some(id) = &parent
            && db.get_node(id).map_err(io_error)?.is_none()
        {
            return Err(DriveError::PathNotFound);
        }
        Ok((parent, name))
    }

    /// Dipanggil tanpa memegang [`Drive::db`].
    fn attr(&self, handle: &Handle) -> FileAttr {
        let attrs = self.drive.attrs(handle);
        let written_at = match &handle.node_id {
            Some(id) if !attrs.is_dir => self
                .open_files(id)
                .iter()
                .map(|file| file.written_at.load(Ordering::Acquire))
                .max()
                .filter(|at| *at != 0),
            _ => None,
        };
        let (kind, perm) = match (attrs.is_dir, self.drive.read_only) {
            (true, false) => (FileType::Directory, 0o700),
            (true, true) => (FileType::Directory, 0o500),
            (false, false) => (FileType::RegularFile, 0o600),
            (false, true) => (FileType::RegularFile, 0o400),
        };
        let modified = time_of(written_at.unwrap_or(attrs.modified_at));
        FileAttr {
            ino: INodeNo(attrs.index_number),
            size: attrs.size,
            blocks: attrs.size.div_ceil(512),
            atime: modified,
            mtime: modified,
            ctime: modified,
            crtime: time_of(attrs.created_at),
            kind,
            perm,
            nlink: 1,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK,
            flags: 0,
        }
    }

    /// Atribut yang dikirim bersama nama item; mulai sini kernel mengenal inode-nya.
    fn entry(&self, handle: &Handle) -> FileAttr {
        let attr = self.attr(handle);
        if let Some(id) = &handle.node_id {
            lock(&self.nodes).insert(attr.ino.0, id.clone());
        }
        attr
    }

    fn lookup_entry(&self, parent: INodeNo, name: &OsStr) -> DriveResult<FileAttr> {
        self.ensure_mounted()?;
        let parent = self.node_id(parent)?;
        let db = self.drive.db()?;
        let node = self.find(&db, parent.as_deref(), name)?;
        let handle = self.drive.open(&db, Some(node), false)?;
        drop(db);
        Ok(self.entry(&handle))
    }

    fn attr_of(&self, ino: INodeNo, fh: Option<FileHandle>) -> DriveResult<FileAttr> {
        self.ensure_mounted()?;
        if let Some(file) = fh.and_then(|fh| self.file(fh).ok()) {
            return Ok(self.attr(&file.handle));
        }
        let id = self.node_id(ino)?;
        let db = self.drive.db()?;
        let node = match &id {
            Some(id) => db.get_node(id).map_err(io_error)?,
            None => None,
        };
        if let (Some(id), None) = (&id, &node) {
            drop(db);
            // Sudah dihapus, tetapi masih dibuka aplikasi.
            let open = self.open_files(id).pop().ok_or(DriveError::NotFound)?;
            return Ok(self.attr(&open.handle));
        }
        let handle = self.drive.open(&db, node, false)?;
        drop(db);
        Ok(self.attr(&handle))
    }

    fn open_file(&self, ino: INodeNo, writes: bool) -> DriveResult<FileHandle> {
        let _guard = if writes { self.change() } else { self.hold() }?;
        let id = self.node_id(ino)?.ok_or(DriveError::IsDirectory)?;
        let db = self.drive.db()?;
        let node = db.get_node(&id).map_err(io_error)?;
        let node = node.ok_or(DriveError::NotFound)?;
        let handle = self.drive.open(&db, Some(node), writes)?;
        // Selagi `db` dipegang, supaya penghapusan melihat file ini terbuka.
        Ok(self.add_file(handle))
    }

    fn open_emptied(&self, ino: INodeNo) -> DriveResult<FileHandle> {
        let fh = self.open_file(ino, true)?;
        let emptied = self
            .change()
            .and_then(|_guard| self.resize(ino, Some(fh), 0));
        if let Err(err) = emptied {
            self.close_file(fh)?;
            return Err(err);
        }
        Ok(fh)
    }

    /// Membaca sampai penuh: bacaan yang kurang dianggap kernel sebagai akhir file.
    fn read_file(&self, fh: FileHandle, offset: u64, size: u32) -> DriveResult<Vec<u8>> {
        self.ensure_mounted()?;
        let file = self.file(fh)?;
        let mut data = vec![0; size as usize];
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            match self.drive.read(&file.handle, &mut data[done..], at) {
                Ok(0) | Err(DriveError::EndOfFile) => break,
                Ok(count) => done += count,
                Err(err) => return Err(err),
            }
        }
        data.truncate(done);
        Ok(data)
    }

    fn write_file(&self, fh: FileHandle, offset: u64, data: &[u8]) -> DriveResult<()> {
        let _guard = self.change()?;
        let file = self.file(fh)?;
        let written = self.drive.write(&file.handle, data, offset);
        file.dirty.store(true, Ordering::Release);
        written?;
        file.written_at.store(unix_now(), Ordering::Release);
        Ok(())
    }

    fn flush_file(&self, fh: FileHandle) -> DriveResult<()> {
        let file = self.file(fh)?;
        if !file.dirty.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self.change()?;
        // Dihapus lebih dulu, supaya tulisan yang datang selagi menyimpan tetap
        // tercatat.
        file.dirty.store(false, Ordering::Release);
        if let Err(err) = self.drive.flush(&file.handle) {
            file.dirty.store(true, Ordering::Release);
            return Err(err);
        }
        file.save_written_at(&self.drive)
    }

    fn close_file(&self, fh: FileHandle) -> DriveResult<()> {
        let file = self.file(fh)?;
        // Tetap disimpan selagi drive dilepas: aplikasi sering baru menutup file
        // setelah tulisannya ditolak.
        let _guard = self.gate.read().map_err(io_error)?;
        if self.drive.is_finished()
            || (self.drive.is_stopping() && file.is_interrupted_copy(&self.drive))
        {
            // Isinya sudah atau akan dibereskan `Drive::finish`.
            lock(&self.files).remove(&fh.0);
            return Ok(());
        }
        let saved = file.save_written_at(&self.drive);
        self.drive.close(&file.handle);
        // Selagi `db` dipegang, supaya penghapusan tidak salah mengira file ini
        // masih terbuka.
        let db = self.drive.db();
        lock(&self.files).remove(&fh.0);
        let (mut db, id) = (db?, file.node_id());
        if self.open_files(id).is_empty()
            && lock(&self.discard_on_close).remove(id)
            // Bisa saja sudah dipulihkan dari Sampah selagi terbuka.
            && db.get_node(id).map_err(io_error)?.is_none()
        {
            self.drive.discard(&mut db, id)?;
        }
        saved
    }

    fn create_node(
        &self,
        parent: INodeNo,
        name: &OsStr,
        create: impl FnOnce(&mut VaultDb, Option<String>, &str) -> DriveResult<Handle>,
    ) -> DriveResult<Handle> {
        let _guard = self.change()?;
        let mut db = self.drive.db()?;
        let (parent, name) = self.target(&db, parent, name)?;
        if self.find_clash(&db, parent.as_deref(), name)?.is_some() {
            return Err(DriveError::Exists);
        }
        create(&mut db, parent, name)
    }

    fn change_attr(
        &self,
        ino: INodeNo,
        changes: &SetAttr,
        fh: Option<FileHandle>,
    ) -> DriveResult<FileAttr> {
        let guard = self.change()?;
        if let Some(size) = changes.size {
            self.resize(ino, fh, size)?;
        }
        // Izin dan pemilik tidak disimpan vault.
        if let (Some(time), Some(id)) = (changes.mtime, self.node_id(ino)?) {
            for file in self.open_files(&id) {
                file.written_at.store(0, Ordering::Release);
            }
            self.drive.set_times(&id, None, Some(secs_of(time)))?;
        }
        drop(guard);
        self.attr_of(ino, fh)
    }

    fn resize(&self, ino: INodeNo, fh: Option<FileHandle>, size: u64) -> DriveResult<()> {
        if let Some(fh) = fh {
            let file = self.file(fh)?;
            let resized = self.drive.resize(&file.handle, size);
            file.dirty.store(true, Ordering::Release);
            resized?;
            file.written_at.store(unix_now(), Ordering::Release);
            return Ok(());
        }
        let id = self.node_id(ino)?.ok_or(DriveError::IsDirectory)?;
        let db = self.drive.db()?;
        let node = db.get_node(&id).map_err(io_error)?;
        let node = node.ok_or(DriveError::NotFound)?;
        if node.kind == NodeKind::Folder {
            return Err(DriveError::IsDirectory);
        }
        let handle = self.drive.open(&db, Some(node), true)?;
        drop(db);
        let resized = self.drive.resize(&handle, size);
        self.drive.close(&handle);
        resized?;
        self.drive.set_times(&id, None, Some(unix_now()))
    }

    fn remove(&self, parent: INodeNo, name: &OsStr, folder: bool) -> DriveResult<()> {
        let _guard = self.change()?;
        let parent = self.node_id(parent)?;
        let mut db = self.drive.db()?;
        let node = self.find(&db, parent.as_deref(), name)?;
        match (folder, node.kind == NodeKind::Folder) {
            (true, false) => return Err(DriveError::NotADirectory),
            (false, true) => return Err(DriveError::IsDirectory),
            _ => {}
        }
        if !folder && self.drive.is_disposable(&db, &node)? {
            if self.open_files(&node.id).is_empty() {
                return self.drive.discard(&mut db, &node.id);
            }
            // Aplikasi masih memakai isinya.
            self.drive.trash(&mut db, false, &node.id)?;
            lock(&self.discard_on_close).insert(node.id);
            return Ok(());
        }
        let handle = self.drive.open(&db, Some(node), false)?;
        drop(db);
        self.drive.delete(&handle)
    }

    fn move_node(
        &self,
        (parent, name): (INodeNo, &OsStr),
        (new_parent, new_name): (INodeNo, &OsStr),
        flags: RenameFlags,
    ) -> DriveResult<()> {
        let _guard = self.change()?;
        let parent = self.node_id(parent)?;
        let mut db = self.drive.db()?;
        let node = self.find(&db, parent.as_deref(), name)?;
        let (new_parent, new_name) = self.target(&db, new_parent, new_name)?;
        let clash = self
            .find_clash(&db, new_parent.as_deref(), new_name)?
            .filter(|(other, _)| other.id != node.id);
        let is_folder = |node: &NodeRecord| node.kind == NodeKind::Folder;
        let replaced = match clash {
            None => None,
            // Aplikasi tidak tahu ada item lain yang namanya hanya beda huruf besar.
            Some((_, shown))
                if shown != new_name || flags.contains(RenameFlags::RENAME_NOREPLACE) =>
            {
                return Err(DriveError::Exists);
            }
            Some((other, _)) => match (is_folder(&node), is_folder(&other)) {
                (true, false) => return Err(DriveError::NotADirectory),
                (false, true) => return Err(DriveError::IsDirectory),
                _ => Some(other),
            },
        };
        let disposable = self
            .drive
            .rename(&mut db, &node.id, new_parent, new_name, replaced)?;
        match disposable {
            Some(id) if self.open_files(&id).is_empty() => self.drive.discard(&mut db, &id),
            Some(id) => {
                // Aplikasi masih memakai isinya.
                lock(&self.discard_on_close).insert(id);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn list_folder(&self, ino: INodeNo) -> DriveResult<FileHandle> {
        self.ensure_mounted()?;
        let id = self.node_id(ino)?;
        let children = self.drive.children(&*self.drive.db()?, id.as_deref())?;
        let mut listing: Listing = [".", ".."]
            .map(|name| (ino, FileType::Directory, name.to_owned()))
            .into();
        for (entry, _) in children {
            if entry.virtual_name.len() <= MAX_NAME_BYTES {
                let ino = INodeNo(node_index_number(Some(&entry.node.id)));
                listing.push((ino, kind_of(&entry.node), entry.virtual_name));
            }
        }
        let fh = self.next_handle();
        lock(&self.folders).insert(fh, Arc::new(listing));
        Ok(FileHandle(fh))
    }
}

/// `true` bila `command_line` (isi `/proc/<pid>/cmdline`) milik pembuat thumbnail
/// manajer file. Dilihat dari nama programnya, bukan dari nama file yang dibuka.
fn is_thumbnailer(command_line: &[u8]) -> bool {
    let mut args = command_line.split(|byte| *byte == 0).map(|arg| {
        let name = arg.rsplit(|byte| *byte == b'/').next();
        String::from_utf8_lossy(name.unwrap_or_default())
    });
    let program = args.next().unwrap_or_default();
    // KDE menjalankannya sebagai plugin: `kioslave5 …/kio/thumbnail.so`.
    program.contains("thumb")
        || program == "tumblerd"
        || args.next().is_some_and(|plugin| plugin == "thumbnail.so")
}

fn answer(result: DriveResult<()>, reply: ReplyEmpty) {
    match result {
        Ok(()) => reply.ok(),
        Err(err) => reply.error(err.into()),
    }
}

fn answer_entry(result: DriveResult<FileAttr>, reply: ReplyEntry) {
    match result {
        Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
        Err(err) => reply.error(err.into()),
    }
}

fn answer_attr(result: DriveResult<FileAttr>, reply: ReplyAttr) {
    match result {
        Ok(attr) => reply.attr(&TTL, &attr),
        Err(err) => reply.error(err.into()),
    }
}

fn answer_open(result: DriveResult<FileHandle>, reply: ReplyOpen) {
    match result {
        Ok(fh) => reply.opened(fh, FopenFlags::empty()),
        Err(err) => reply.error(err.into()),
    }
}

/// `symlink`, `link`, dan xattr dibiarkan memakai jawaban bawaan `fuser`, yaitu
/// ditolak dengan galat baku. `FUSE_WRITEBACK_CACHE` sengaja tidak dinyalakan,
/// supaya galat ruang penuh sampai ke aplikasi yang menulis.
impl Filesystem for FuseFs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        if let Err(nearest) = config.set_max_write(MAX_WRITE) {
            warn!(nearest, "the write size was not accepted");
        }
        // Pengosongan lewat `open` datang bersama handle-nya, jadi salinan yang
        // menimpa file lama bisa dibatalkan bila terputus.
        if let Err(missing) = config.add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC) {
            warn!(?missing, "opening and emptying a file are separate steps");
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        answer_entry(self.lookup_entry(parent, name), reply);
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        answer_attr(self.attr_of(ino, fh), reply);
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        changes: SetAttr,
        fh: Option<FileHandle>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        answer_attr(self.change_attr(ino, &changes, fh), reply);
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        answer_open(self.list_folder(ino), reply);
    }

    fn readdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let Some(listing) = lock(&self.folders).get(&fh.0).cloned() else {
            return reply.error(Errno::EBADF);
        };
        let rest = listing.iter().zip(1u64..).skip(offset as usize);
        for ((ino, kind, name), next) in rest {
            if reply.add(*ino, next, *kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        lock(&self.folders).remove(&fh.0);
        reply.ok();
    }

    fn open(
        &self,
        req: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        // Setiap thumbnail mengunduh seluruh filenya, dan salinannya disimpan manajer
        // file tanpa enkripsi.
        if std::fs::read(format!("/proc/{}/cmdline", req.pid()))
            .is_ok_and(|command_line| is_thumbnailer(&command_line))
        {
            return reply.error(Errno::EACCES);
        }
        let opened = if OFlags::from_bits_retain(flags.0 as u32).contains(OFlags::TRUNC) {
            self.open_emptied(ino)
        } else {
            self.open_file(ino, flags.acc_mode() != OpenAccMode::O_RDONLY)
        };
        answer_open(opened, reply);
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        match self.read_file(fh, offset, size) {
            Ok(data) => reply.data(&data),
            Err(err) => reply.error(err.into()),
        }
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        match self.write_file(fh, offset, data) {
            Ok(()) => reply.written(data.len() as u32),
            Err(err) => reply.error(err.into()),
        }
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        answer(self.flush_file(fh), reply);
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        answer(self.flush_file(fh), reply);
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        // Kernel mengabaikan galat dari sini.
        if let Err(err) = self.close_file(fh) {
            warn!(?err, "a file on the drive was not closed cleanly");
        }
        reply.ok();
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _flags: OpenFlags,
        _kill_suid_gid: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        let created = self.create_node(parent, name, |db, parent, name| {
            self.drive.create_file(db, parent, name)
        });
        match created {
            Ok(handle) => {
                let attr = self.entry(&handle);
                let fh = self.add_file(handle);
                reply.created(&TTL, &attr, Generation(0), fh, FopenFlags::empty());
            }
            Err(err) => reply.error(err.into()),
        }
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        let created = self.create_node(parent, name, |db, parent, name| {
            self.drive.create_folder(db, parent.as_deref(), name)
        });
        answer_entry(created.map(|handle| self.entry(&handle)), reply);
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        answer(self.remove(parent, name, false), reply);
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        answer(self.remove(parent, name, true), reply);
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        if flags.intersects(RenameFlags::RENAME_EXCHANGE | RenameFlags::RENAME_WHITEOUT) {
            return reply.error(Errno::EINVAL);
        }
        let moved = self.move_node((parent, name), (new_parent, new_name), flags);
        answer(moved, reply);
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let (total, used) = self.drive.capacity();
        let blocks = |bytes: u64| bytes / u64::from(BLOCK);
        let free = blocks(total.saturating_sub(used));
        // Jumlah berkas `0` berarti tidak ada batasnya.
        reply.statfs(blocks(total), free, free, 0, 0, BLOCK, 255, BLOCK);
    }
}

pub(crate) struct MountedHost {
    root: PathBuf,
    session: BackgroundSession,
    unmounter: SessionUnmounter,
    drive: Arc<Drive>,
    gate: Arc<RwLock<()>>,
    files: Arc<OpenFiles>,
}

impl MountedHost {
    pub(crate) fn mount(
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
        // Terkunci lagi begitu fungsi ini selesai, berhasil maupun gagal.
        let _folder = mount_point::prepare(config.root())?;
        let drive = Arc::new(Drive::new(
            read_handle,
            cache,
            config.is_readonly(),
            staging_limit,
        )?);
        let gate = Arc::default();
        let fs = FuseFs::new(Arc::clone(&drive), Arc::clone(&gate));
        let files = Arc::clone(&fs.files);

        let mut options = fuser::Config::default();
        options.mount_options = vec![
            MountOption::FSName("NusaDisk".to_owned()),
            // `mount_point::prepare` mengenali drive ini dari sini.
            MountOption::Subtype("nusadisk".to_owned()),
            MountOption::NoSuid,
            MountOption::NoDev,
            MountOption::NoAtime,
            if config.is_readonly() {
                MountOption::RO
            } else {
                MountOption::RW
            },
        ];
        options.acl = SessionACL::Owner;
        options.n_threads = Some(THREADS);
        let (unmounter, session) = Session::new(fs, config.root(), &options)
            .and_then(|mut session| Ok((session.unmount_callable(), session.spawn()?)))
            .map_err(|err| VfsError::MountFailed(err.to_string()))?;
        info!(
            root = %config.root().display(),
            read_only = config.is_readonly(),
            "NusaDisk FUSE drive mounted"
        );
        Ok(Self {
            root: config.root().to_owned(),
            session,
            unmounter,
            drive,
            gate,
            files,
        })
    }

    /// `false` setelah drive dilepas dari luar aplikasi, misalnya lewat tombol eject.
    pub(crate) fn is_attached(&self) -> bool {
        mount_point::is_attached(&self.root).unwrap_or(true)
    }

    pub(crate) fn unmount(mut self) {
        self.drive.stop();
        if let Err(err) = self.unmounter.unmount() {
            warn!(?err, "the drive could not be released");
        }
        // Drive sudah lepas, tetapi `FuseFs` baru hilang setelah aplikasi lain menutup
        // semua filenya. `fuser` menunggunya sampai 5 detik, dan pemanggil di sini
        // adalah thread UI.
        let session = self.session;
        std::thread::spawn(move || {
            if let Err(err) = session.umount_and_join() {
                warn!(?err, "the drive is still in use after it was released");
            }
        });
        // Menunggu tulisan yang masih berjalan; yang baru sudah ditolak.
        let _idle = self.gate.write();
        // Suntingan pada file lama disimpan, seolah-olah aplikasinya sudah menutup.
        for file in lock(&self.files).values() {
            if file.is_interrupted_copy(&self.drive) {
                continue;
            }
            if let Err(err) = file.save_written_at(&self.drive) {
                warn!(?err, "the time of an open file could not be saved");
            }
            self.drive.close(&file.handle);
        }
        self.drive.finish();
        info!("NusaDisk FUSE drive unmounted");
    }
}

#[cfg(test)]
#[path = "tests/fuse_fs.rs"]
mod tests;
