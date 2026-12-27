use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{
    DirEntryExt as _, FileExt as _, MetadataExt as _, PermissionsExt as _, symlink,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use nusadisk_core::EngineHandle;
use nusadisk_core::db::TransferStatus;
use nusadisk_core::telegram::MockBlobTransport;
use rustix::fs::{CWD, RenameFlags as Flags, XattrFlags as Xattr, renameat_with, setxattr};

use super::*;
use crate::drive::PIB;
use crate::path::{ResolvedNode, resolve_virtual_path};
use crate::test_support::{db_jobs, open_vault, pause, upload_queue, wait_until};
use crate::{MountState, VfsController};

const MIB: u64 = 1 << 20;

#[test]
fn drive_errors_become_linux_errors() {
    for (err, errno) in [
        (DriveError::NotFound, Errno::ENOENT),
        (DriveError::PathNotFound, Errno::ENOENT),
        (DriveError::Exists, Errno::EEXIST),
        (DriveError::NotEmpty, Errno::ENOTEMPTY),
        (DriveError::IsDirectory, Errno::EISDIR),
        (DriveError::NotADirectory, Errno::ENOTDIR),
        (DriveError::InvalidName, Errno::EINVAL),
        (DriveError::AccessDenied, Errno::EACCES),
        (DriveError::IntoItself, Errno::EINVAL),
        (DriveError::ReadOnly, Errno::EROFS),
        (DriveError::NoSpace, Errno::ENOSPC),
        (DriveError::Busy, Errno::EBUSY),
        (DriveError::NotReady, Errno::EROFS),
        (DriveError::EndOfFile, Errno::EIO),
        (DriveError::Io, Errno::EIO),
    ] {
        assert_eq!(Errno::from(err).code(), errno.code(), "{err:?}");
    }
}

#[test]
fn recognizes_thumbnailers_by_their_program() {
    let is = |args: &[&str]| is_thumbnailer((args.join("\0") + "\0").as_bytes());
    let plugin = "/usr/lib/x86_64-linux-gnu/qt5/plugins/kf5/kio/thumbnail.so";
    for args in [
        &["/usr/bin/gdk-pixbuf-thumbnailer", "-s", "256"][..],
        &["/usr/libexec/kf5/kioslave5", plugin, "thumbnail"],
        &["/usr/lib/tumbler-1/tumblerd"],
    ] {
        assert!(is(args), "{args:?}");
    }
    for args in [
        &["/usr/bin/eog", "/home/u/NusaDisk/thumb.jpg"][..],
        &["cat", "/home/u/NusaDisk/thumbnail.so.txt"],
        &[
            "/usr/libexec/kf5/kioslave5",
            "/usr/plugins/kio/file.so",
            "file",
        ],
        &[],
    ] {
        assert!(!is(args), "{args:?}");
    }
}

/// Vault sementara beserta drive-nya, dipakai lewat API file Linux biasa.
struct Rig {
    dir: PathBuf,
    root: PathBuf,
    engine: EngineHandle,
    db: VaultDb,
}

impl Rig {
    /// Vault yang masih terkunci.
    fn locked(name: &str) -> Self {
        let dir = temp_dir(name);
        let engine = EngineHandle::start_with_data_dir(dir.join("data")).unwrap();
        Self::with(dir, engine)
    }

    /// Vault terbuka dengan Telegram tiruan.
    fn unlocked(name: &str) -> (Self, Arc<MockBlobTransport>) {
        let dir = temp_dir(name);
        let (engine, telegram) = open_vault(&dir.join("data"));
        (Self::with(dir, engine), telegram)
    }

    fn with(dir: PathBuf, engine: EngineHandle) -> Self {
        let path = engine.read_handle().db_path().to_owned();
        // Mesinnya mungkin masih membuat vault ini.
        wait_until("vault siap", || VaultDb::open(&path).is_ok());
        Self {
            root: dir.join("NusaDisk"),
            db: VaultDb::open(&path).unwrap(),
            engine,
            dir,
        }
    }

    fn mount(&self, readonly: bool, limit: u64) -> MountedHost {
        let config = MountConfig::new('Z', "Uji")
            .unwrap()
            .with_readonly(readonly)
            .at(self.root.clone());
        let cache = Arc::new(CachedBlockReader::new(self.dir.join("cache"), 64 * MIB));
        MountedHost::mount_limited(&config, self.engine.read_handle(), cache, limit).unwrap()
    }

    fn find(&self, path: &str) -> Option<NodeRecord> {
        match resolve_virtual_path(&self.db, path).unwrap() {
            Some(ResolvedNode::Entry(entry)) => Some(entry.node),
            _ => None,
        }
    }

    fn queued(&self, name: &str) -> bool {
        is_queued(&self.engine.read_handle(), name)
    }

    fn settle_only(&self, telegram: &MockBlobTransport, name: &str) {
        wait_until("satu file terunggah", || {
            upload(&self.engine.read_handle(), telegram);
            let node = self.find(name).unwrap();
            !self.db.is_staged(&node.id).unwrap()
        });
    }

    /// Menunggu semua tulisan terunggah.
    fn settle(&self, telegram: &MockBlobTransport) {
        let handle = self.engine.read_handle();
        wait_until("semua terunggah", || {
            upload(&handle, telegram);
            handle.staging().used_bytes() == 0
                && fs::read_dir(&self.root).unwrap().flatten().all(|entry| {
                    let name = entry.file_name().into_string().unwrap();
                    self.find(&name)
                        .is_some_and(|node| !self.db.is_staged(&node.id).unwrap())
                })
        });
    }

    fn trash(&self) -> Vec<(String, u64)> {
        let mut names: Vec<_> = self
            .db
            .list_trashed_nodes(None)
            .unwrap()
            .into_iter()
            .map(|item| (item.node.name, item.node.size_bytes))
            .collect();
        names.sort();
        names
    }

    /// Koneksi kedua, untuk perubahan yang butuh `&mut`.
    fn vault(&self) -> VaultDb {
        VaultDb::open(self.engine.read_handle().db_path()).unwrap()
    }

    fn clear_trash(&self) {
        self.vault().empty_trash(1).unwrap();
    }

    fn finish(self) {
        drop((self.db, self.engine));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn temp_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nusadisk-{name}-{}", std::process::id()))
}

fn is_queued(handle: &VaultReadHandle, name: &str) -> bool {
    db_jobs(handle)
        .iter()
        .any(|job| job.local_path == name && job.status == TransferStatus::Queued)
}

fn upload(handle: &VaultReadHandle, telegram: &MockBlobTransport) {
    handle.rt_handle().block_on(upload_queue(handle, telegram));
}

fn version(name: &str, size: u64) -> (String, u64) {
    (name.to_owned(), size)
}

/// Kapasitas total dan ruang kosong seperti yang dilihat Linux.
fn capacity(root: &Path) -> (u64, u64) {
    let stat = rustix::fs::statvfs(root).unwrap();
    (stat.f_blocks * stat.f_frsize, stat.f_bavail * stat.f_frsize)
}

fn noise(len: u64) -> Vec<u8> {
    (0..len / 8 + 1)
        .flat_map(|n: u64| n.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes())
        .collect()
}

#[track_caller]
fn assert_errno<T>(result: std::io::Result<T>, expected: Errno) {
    let found = result.err().and_then(|err| err.raw_os_error());
    assert_eq!(found, Some(expected.code()));
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_lists_and_reads() {
    let (rig, telegram) = Rig::unlocked("baca");
    let host = rig.mount(false, u64::MAX);
    let bytes = noise(9 * MIB);
    fs::write(rig.root.join("foto:2026.jpg"), &bytes).unwrap();
    rig.settle(&telegram);
    host.unmount();

    let host = rig.mount(true, u64::MAX);
    assert_eq!(capacity(&rig.root).0, PIB);
    rig.db.create_folder(None, "foto", 1_600_000_000).unwrap();
    // Terlalu panjang untuk Windows, tetapi masih muat di kernel.
    let long = "\u{3042}".repeat(300);
    rig.db.create_folder(None, &long, 1).unwrap();
    // Tidak muat di kernel: dilewati, dan folder tetap bisa dibuka.
    let too_long = "\u{3042}".repeat(400);
    rig.db.create_folder(None, &too_long, 1).unwrap();

    let mut names: Vec<_> = fs::read_dir(&rig.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["foto", "foto:2026.jpg", long.as_str()]);
    // Pencarian nama harus persis.
    assert_errno(fs::metadata(rig.root.join("FOTO")), Errno::ENOENT);
    let folder = fs::metadata(rig.root.join("foto")).unwrap();
    assert!(folder.is_dir());
    assert_eq!(folder.mode() & 0o777, 0o500);
    assert_eq!(folder.mtime(), 1_600_000_000);

    let path = rig.root.join("foto:2026.jpg");
    let file = File::open(&path).unwrap();
    let meta = file.metadata().unwrap();
    assert_eq!(meta.len(), bytes.len() as u64);
    assert_eq!(meta.mode() & 0o777, 0o400);
    assert_eq!(meta.uid(), rustix::process::getuid().as_raw());
    for (at, len) in [(0, 10), (4 * MIB - 3, 7), (3 * MIB + 1, 3 << 20), (8, 1)] {
        let mut part = vec![0; len];
        file.read_exact_at(&mut part, at).unwrap();
        assert!(part == bytes[at as usize..at as usize + len], "{at}+{len}");
    }
    let mut end = [0; 8];
    assert_eq!(file.read_at(&mut end, bytes.len() as u64 - 3).unwrap(), 3);
    assert_eq!(file.read_at(&mut end, bytes.len() as u64).unwrap(), 0);
    drop(file);
    assert!(fs::read(&path).unwrap() == bytes);

    let write = OpenOptions::new().write(true).open(&path);
    assert_errno(write, Errno::EROFS);
    assert_errno(fs::create_dir(rig.root.join("B")), Errno::EROFS);
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_manages_folders_and_names() {
    let rig = Rig::locked("drive");
    // Vault kosong pun tetap terbaca sebagai drive yang sah.
    let host = rig.mount(true, u64::MAX);
    assert_eq!(capacity(&rig.root), (PIB, PIB));
    assert_eq!(fs::read_dir(&rig.root).unwrap().count(), 0);
    host.unmount();

    let host = rig.mount(false, u64::MAX);
    let (root, db) = (&rig.root, &rig.db);
    let add_file = |folder: &str, name: &str, hash: u8| {
        let parent = rig.find(folder).unwrap().id;
        db.create_file_node(Some(&parent), name, 0, None, &[hash; 32], 1)
            .unwrap()
            .id
    };

    let (a, sub) = (root.join("A"), root.join("A/Sub"));
    fs::create_dir_all(&sub).unwrap();
    assert_errno(fs::create_dir(root.join("a")), Errno::EEXIST);
    assert_errno(fs::create_dir(root.join("$RECYCLE.BIN")), Errno::EACCES);
    assert_errno(fs::create_dir(root.join("Tidak Ada/X")), Errno::ENOENT);

    // Vault terkunci tidak menerima file baru, dan file lama tidak tersentuh.
    let one = add_file("A", "satu.txt", 1);
    assert_errno(fs::write(root.join("baru.txt"), b"x"), Errno::EROFS);
    assert!(!root.join("baru.txt").exists());
    assert_errno(fs::write(a.join("satu.txt"), b"x"), Errno::EROFS);
    assert!(db.get_node(&one).unwrap().is_some());

    // Pindah + ganti nama, ganti huruf besar/kecil, dan menimpa.
    fs::rename(a.join("satu.txt"), sub.join("dua.txt")).unwrap();
    fs::rename(sub.join("dua.txt"), sub.join("DUA.txt")).unwrap();
    assert_eq!(db.get_node(&one).unwrap().unwrap().name, "DUA.txt");
    let two = add_file("A", "pengganti.txt", 2);
    fs::rename(a.join("pengganti.txt"), sub.join("DUA.txt")).unwrap();
    assert!(db.get_node(&one).unwrap().is_none(), "yang lama di Sampah");
    assert_errno(fs::rename(&a, sub.join("A")), Errno::EINVAL);

    // Waktu ubah.
    let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    File::open(sub.join("DUA.txt"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(time))
        .unwrap();
    let modified = fs::metadata(sub.join("DUA.txt")).unwrap().modified();
    assert_eq!(modified.unwrap(), time);

    // Folder berisi ditolak; hapus rekursif menjadi satu entri Sampah yang utuh.
    let not_empty = fs::remove_dir(&a).unwrap_err();
    assert_eq!(not_empty.kind(), ErrorKind::DirectoryNotEmpty);
    let folder = rig.find("A").unwrap();
    // Lewati pergantian detik, supaya pengelompokan benar-benar diuji.
    fs::remove_file(sub.join("DUA.txt")).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_dir_all(&a).unwrap();
    assert!(!a.exists());
    let trash = db.list_trashed_nodes(None).unwrap();
    let whole = trash.iter().find(|t| t.node.id == folder.id).unwrap();
    // Entri kedua adalah file yang tadi ditimpa.
    assert_eq!((trash.len(), whole.descendant_count), (2, 2));
    rig.vault().restore_node(&folder.id, 1).unwrap();
    assert!(db.get_node(&two).unwrap().is_some());
    let used = 5 * 1024 * MIB;
    db.create_file_node(Some(&folder.id), "besar.bin", used, None, &[9; 32], 1)
        .unwrap();
    assert!(sub.join("DUA.txt").exists());
    // Bagian terpakai yang tampil di manajer file sama dengan isi vault.
    assert_eq!(capacity(root), (PIB, PIB - used));
    host.unmount();

    // Mode hanya baca.
    let host = rig.mount(true, u64::MAX);
    assert_eq!(capacity(root), (PIB, PIB - used));
    assert_errno(fs::create_dir(root.join("B")), Errno::EROFS);
    assert_errno(fs::rename(&a, root.join("B")), Errno::EROFS);
    assert!(fs::remove_dir_all(&a).is_err());
    assert!(sub.join("DUA.txt").exists());
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_edits_uploaded_files() {
    let (rig, telegram) = Rig::unlocked("edit");
    let handle = rig.engine.read_handle();
    // Lebih kecil dari file yang diedit.
    let host = rig.mount(false, 140 * MIB);
    let (root, db) = (&rig.root, &rig.db);
    let settle = || rig.settle(&telegram);

    let note = root.join("catatan.txt");
    fs::write(&note, b"baris satu\n").unwrap();
    settle();
    let id = rig.find("catatan.txt").unwrap().id;

    // Dibuka baca-tulis tanpa mengubah apa pun: tidak ada versi baru.
    let both = OpenOptions::new().read(true).write(true).open(&note);
    drop(both.unwrap());
    assert!(!db.is_staged(&id).unwrap());

    // Menambah di akhir; handle lain dan daftar folder langsung ikut berubah.
    let mut reader = File::open(&note).unwrap();
    let mut append = OpenOptions::new().append(true).open(&note).unwrap();
    append.write_all(b"baris dua\n").unwrap();
    drop(append);
    assert_eq!(fs::read(&note).unwrap(), b"baris satu\nbaris dua\n");
    let mut seen = String::new();
    reader.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, "baris satu\nbaris dua\n");
    drop(reader);
    let listed = fs::read_dir(root).unwrap().next().unwrap().unwrap();
    assert_eq!(listed.metadata().unwrap().len(), 21);
    // Aplikasi NusaDisk masih memakai isi lama sampai selesai diunggah.
    assert_eq!(rig.find("catatan.txt").unwrap().size_bytes, 11);
    settle();
    let node = rig.find("catatan.txt").unwrap();
    assert_eq!((&node.id, node.size_bytes), (&id, 21));
    assert_eq!(fs::read(&note).unwrap(), b"baris satu\nbaris dua\n");
    assert_eq!(rig.trash(), [version("catatan.txt", 11)]);

    // Menimpa seluruh isi, dua kali sebelum sempat diunggah.
    fs::write(&note, b"satu").unwrap();
    fs::write(&note, b"isi baru").unwrap();
    settle();
    assert_eq!(fs::read(&note).unwrap(), b"isi baru");
    assert_eq!(rig.trash().len(), 2);
    rig.clear_trash();

    // GNOME: tulis file sementara, lalu ganti nama menimpa yang lama.
    let temp = root.join(".goutputstream-A1B2C3");
    fs::write(&temp, b"isi dari GNOME").unwrap();
    fs::rename(&temp, &note).unwrap();
    assert_eq!(fs::read(&note).unwrap(), b"isi dari GNOME");
    settle();
    assert_eq!(fs::read(&note).unwrap(), b"isi dari GNOME");
    assert_eq!(rig.trash(), [version("catatan.txt", 8)]);
    rig.clear_trash();

    // vim: singkirkan yang lama, tulis yang baru, hapus yang lama.
    let backup = root.join("catatan.txt~");
    fs::rename(&note, &backup).unwrap();
    fs::write(&note, b"isi dari vim").unwrap();
    fs::remove_file(&backup).unwrap();
    settle();
    assert_eq!(fs::read(&note).unwrap(), b"isi dari vim");
    assert_eq!(rig.trash(), [version("catatan.txt", 14)]);
    rig.clear_trash();

    // Hapus dulu, lalu buat lagi dengan nama yang sama; paling banyak 5 versi.
    for number in 0..6 {
        fs::remove_file(&note).unwrap();
        fs::write(&note, format!("ulang {number}")).unwrap();
        settle();
    }
    assert_eq!(rig.trash().len(), 5);
    rig.clear_trash();

    // Ganti nama biasa oleh pengguna bukan simpanan aplikasi.
    fs::rename(&note, root.join("arsip.txt")).unwrap();
    fs::remove_file(root.join("arsip.txt")).unwrap();
    assert_eq!(rig.trash(), [version("arsip.txt", 7)]);
    rig.clear_trash();

    // File yang lebih besar dari penampungan: edit kecil, lalu ditimpa.
    let big = root.join("besar.bin");
    let mut bytes = noise(200 * MIB);
    let while_uploading = |work: &mut dyn FnMut()| {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let started = Instant::now();
                while !stop.load(Ordering::Acquire) && started.elapsed().as_secs() < 30 {
                    upload(&handle, &telegram);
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
        rig.find("besar.bin").unwrap().blake3_hash,
        Some(*blake3::hash(&bytes).as_bytes())
    );
    assert_eq!(db.vault_stats().unwrap().telegram_blob_count, blobs + 3);
    bytes.reverse();
    while_uploading(&mut || fs::write(&big, &bytes).unwrap());
    settle();
    assert!(fs::read(&big).unwrap() == bytes);
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_stores_new_files() {
    let (rig, telegram) = Rig::unlocked("tulis");
    let handle = rig.engine.read_handle();
    let host = rig.mount(false, u64::MAX);
    let (root, db) = (&rig.root, &rig.db);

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
    wait_until("catatan masuk antrean", || rig.queued("catatan.txt"));
    assert!(!rig.queued("surat.tmp"));
    fs::rename(root.join("surat.tmp"), root.join("surat.txt")).unwrap();
    wait_until("surat masuk antrean", || rig.queued("surat.txt"));
    assert!(rig.trash().is_empty());

    upload(&handle, &telegram);
    for (name, text) in [
        ("catatan.txt", "baris satu\nbaris dua\n"),
        ("surat.txt", "isi surat"),
    ] {
        assert!(rig.find(name).unwrap().blake3_hash.is_some(), "{name}");
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), text);
    }
    assert_eq!(handle.staging().used_bytes(), 0);

    // File kosong yang sudah selesai (menu New) masih bisa diisi.
    wait_until("file kosong selesai", || {
        !db.is_staged(&rig.find("kosong.txt").unwrap().id).unwrap()
    });
    fs::write(root.join("kosong.txt"), b"diisi").unwrap();
    wait_until("isian masuk antrean", || rig.queued("kosong.txt"));
    upload(&handle, &telegram);
    assert_eq!(fs::read(root.join("kosong.txt")).unwrap(), b"diisi");

    // Dihapus sebelum sempat diunggah: ke Sampah, dan tetap diunggah.
    fs::write(root.join("sayang.txt"), b"jangan hilang").unwrap();
    let kept = rig.find("sayang.txt").unwrap().id;
    fs::remove_file(root.join("sayang.txt")).unwrap();
    wait_until("sayang masuk antrean", || rig.queued("sayang.txt"));
    upload(&handle, &telegram);
    assert_eq!(db.list_trashed_nodes(None).unwrap()[0].node.id, kept);
    assert_eq!(handle.staging().used_bytes(), 0);
    host.unmount();

    // Penampungan hanya 140 MiB, file-nya 200 MiB.
    let host = rig.mount(false, 140 * MIB);
    let source = rig.dir.join("besar.bin");
    let bytes = noise(200 * MIB);
    fs::write(&source, &bytes).unwrap();
    // Tidak ada yang mengunggah: penulisnya mendapat galat disk penuh.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            wait_until("penuh mulai berangkat", || is_queued(&handle, "penuh.bin"));
            for job in db_jobs(&handle) {
                if job.local_path == "penuh.bin" {
                    pause(&handle, &job.id);
                }
            }
        });
        let full = fs::copy(&source, root.join("penuh.bin"));
        assert_errno(full, Errno::ENOSPC);
    });
    fs::remove_file(root.join("penuh.bin")).unwrap();
    rig.clear_trash();
    wait_until("sisa salinan dibuang", || {
        let staging = handle.staging();
        staging.queue_uploads(&mut rig.vault(), 0, 1).unwrap();
        handle.staging().used_bytes() == 0
    });

    let stop = AtomicBool::new(false);
    let most = std::thread::scope(|scope| {
        let uploader = scope.spawn(|| {
            let mut most = 0;
            while !stop.load(Ordering::Acquire) {
                most = most.max(handle.staging().used_bytes());
                upload(&handle, &telegram);
                std::thread::sleep(Duration::from_millis(50));
            }
            most
        });
        fs::copy(&source, root.join("besar.bin")).unwrap();
        // Sebagian sudah di Telegram, sebagian masih di penampungan.
        assert!(fs::read(root.join("besar.bin")).unwrap() == bytes);
        wait_until("besar selesai", || {
            rig.find("besar.bin").unwrap().blake3_hash.is_some()
        });
        stop.store(true, Ordering::Release);
        uploader.join().unwrap()
    });
    // Tulisan kecil dikumpulkan dulu di RAM sampai 1 MiB, jadi bisa lewat sedikit.
    assert!(most <= 142 * MIB, "{most}");
    let hash = rig.find("besar.bin").unwrap().blake3_hash;
    assert_eq!(hash, Some(*blake3::hash(&bytes).as_bytes()));
    assert!(fs::read(root.join("besar.bin")).unwrap() == bytes);
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_follows_linux_rules() {
    let (rig, telegram) = Rig::unlocked("linux");
    let host = rig.mount(false, u64::MAX);
    let (root, db) = (&rig.root, &rig.db);
    let at = |name: &str| root.join(name);

    // Huruf besar-kecil: vault tidak membedakannya, jadi nama kembar ditolak.
    fs::create_dir(at("foto")).unwrap();
    assert_errno(fs::create_dir(at("FOTO")), Errno::EEXIST);
    assert_errno(fs::write(at("Foto"), b"x"), Errno::EEXIST);
    fs::rename(at("foto"), at("FOTO")).unwrap();
    assert!(at("FOTO").is_dir() && !at("foto").exists());
    fs::write(at("a.txt"), b"a").unwrap();
    fs::write(at("b.txt"), b"b").unwrap();
    assert_errno(fs::rename(at("a.txt"), at("B.TXT")), Errno::EEXIST);

    // Yang tidak didukung ditolak dengan galat baku.
    assert_errno(fs::create_dir(at(".Trash-1000")), Errno::EACCES);
    assert_errno(symlink("a.txt", at("tautan")), Errno::EPERM);
    assert_errno(fs::hard_link(at("a.txt"), at("keras")), Errno::EPERM);
    let xattr = setxattr(at("a.txt"), "user.uji", b"x", Xattr::empty());
    assert_errno(xattr.map_err(Into::into), Errno::EOPNOTSUPP);
    for raw in [&b"rusak\xff.txt"[..], "\u{3042}".repeat(256).as_bytes()] {
        let name = root.join(OsStr::from_bytes(raw));
        assert_errno(fs::write(&name, b"x"), Errno::EINVAL);
        assert_errno(fs::create_dir(&name), Errno::EINVAL);
        assert_errno(fs::rename(at("a.txt"), &name), Errno::EINVAL);
    }
    assert_eq!(db.list_children(None).unwrap().len(), 3);

    // Izin dan pemilik diterima tetapi tidak disimpan.
    let before = fs::metadata(at("a.txt")).unwrap();
    fs::set_permissions(at("a.txt"), fs::Permissions::from_mode(0o777)).unwrap();
    let (uid, gid) = (before.uid(), before.gid());
    std::os::unix::fs::chown(at("a.txt"), Some(uid), Some(gid)).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let after = fs::metadata(at("a.txt")).unwrap();
    assert_eq!(after.mode() & 0o777, 0o600);
    assert_eq!(after.mtime(), before.mtime());

    // Mengganti nama.
    let rename_with = |from: &str, to: &str, flags| {
        renameat_with(CWD, at(from), CWD, at(to), flags).map_err(std::io::Error::from)
    };
    let taken = rename_with("a.txt", "b.txt", Flags::NOREPLACE);
    assert_errno(taken, Errno::EEXIST);
    let swapped = rename_with("a.txt", "b.txt", Flags::EXCHANGE);
    assert_errno(swapped, Errno::EINVAL);
    rename_with("a.txt", "c.txt", Flags::NOREPLACE).unwrap();
    fs::create_dir(at("kosong")).unwrap();
    fs::create_dir(at("isi")).unwrap();
    fs::write(at("isi/x.txt"), b"x").unwrap();
    assert_errno(fs::rename(at("kosong"), at("isi")), Errno::ENOTEMPTY);
    assert_errno(fs::rename(at("c.txt"), at("isi")), Errno::EISDIR);
    assert_errno(fs::rename(at("isi"), at("c.txt")), Errno::ENOTDIR);
    fs::rename(at("isi"), at("kosong")).unwrap();
    assert_eq!(fs::read(at("kosong/x.txt")).unwrap(), b"x");
    assert!(!at("isi").exists());
    assert_errno(fs::remove_file(at("kosong")), Errno::EISDIR);
    assert_errno(fs::remove_dir(at("c.txt")), Errno::ENOTDIR);
    rig.settle(&telegram);
    rig.clear_trash();

    // Dihapus selagi terbuka: namanya hilang, isinya tetap terbaca.
    let open = File::open(at("b.txt")).unwrap();
    fs::remove_file(at("b.txt")).unwrap();
    assert!(!at("b.txt").exists());
    assert_eq!(open.metadata().unwrap().len(), 1);
    let mut text = [0; 1];
    open.read_exact_at(&mut text, 0).unwrap();
    assert_eq!(&text, b"b");
    drop(open);
    assert_eq!(rig.trash(), [version("b.txt", 1)]);
    rig.clear_trash();

    // File uji yang kosong dan file sementara tidak memenuhi Sampah.
    fs::write(at("4913"), b"").unwrap();
    fs::remove_file(at("4913")).unwrap();
    wait_until("file uji dibuang", || rig.trash().is_empty());
    let temp = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(at("anonim"))
        .unwrap();
    fs::remove_file(at("anonim")).unwrap();
    temp.write_all_at(b"rahasia", 0).unwrap();
    let mut text = [0; 7];
    temp.read_exact_at(&mut text, 0).unwrap();
    assert_eq!(&text, b"rahasia");
    drop(temp);
    wait_until("file anonim dibuang", || rig.trash().is_empty());
    // Salinan separuh jadi yang dihapus bisa diselamatkan dari Sampah.
    fs::write(at("separuh.bin"), b"setengah").unwrap();
    fs::remove_file(at("separuh.bin")).unwrap();
    // Ukurannya tercatat saat `release`, yang bisa datang setelah penghapusan.
    wait_until("salinan separuh utuh di Sampah", || {
        rig.trash() == [version("separuh.bin", 8)]
    });

    // `truncate` lewat path, memperbesar maupun mengecilkan.
    let sized = |size: &str| {
        let status = Command::new("truncate")
            .args(["-s", size])
            .arg(at("c.txt"))
            .status();
        assert!(status.unwrap().success());
        fs::read(at("c.txt")).unwrap()
    };
    assert_eq!(sized("3"), b"a\0\0");
    assert_eq!(sized("1"), b"a");

    // Waktu tulis tidak berubah lagi setelah file ditutup, supaya editor tidak
    // mengira file diubah program lain.
    let mut clock = File::create(at("jam.txt")).unwrap();
    clock.write_all(b"tik").unwrap();
    let written = clock.metadata().unwrap().mtime();
    std::thread::sleep(Duration::from_millis(1500));
    drop(clock);
    assert_eq!(fs::metadata(at("jam.txt")).unwrap().mtime(), written);

    // Waktu dari `cp -p` dan rsync bertahan walau `release` datang belakangan.
    let old = 1_500_000_000;
    fs::write(at("jam.txt"), b"tak").unwrap();
    let status = Command::new("touch")
        .args(["-d", "@1500000000"])
        .arg(at("jam.txt"))
        .status();
    assert!(status.unwrap().success());
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(fs::metadata(at("jam.txt")).unwrap().mtime(), old);
    let copy = Command::new("cp")
        .arg("-p")
        .args([at("jam.txt"), at("salinan.txt")])
        .status();
    assert!(copy.unwrap().success());
    std::thread::sleep(Duration::from_millis(1500));
    let copied = fs::metadata(at("salinan.txt")).unwrap();
    assert_eq!((copied.mtime(), copied.len()), (old, 3));
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn unmounting_keeps_open_files() {
    let (rig, telegram) = Rig::unlocked("lepas");
    let host = rig.mount(false, u64::MAX);
    let path = rig.root.join("lama.bin");
    fs::write(&path, b"isi lama").unwrap();
    rig.settle(&telegram);
    let id = rig.find("lama.bin").unwrap().id;

    let bytes = noise(3 * MIB);
    let mut open = OpenOptions::new().write(true).open(&path).unwrap();
    open.write_all(&bytes).unwrap();
    // Salinan yang terputus tidak boleh menggantikan isi lama atau tampil utuh.
    let kept = rig.root.join("tetap.bin");
    fs::write(&kept, b"tetap").unwrap();
    rig.settle_only(&telegram, "tetap.bin");
    let mut copies =
        [File::create(&kept), File::create(rig.root.join("baru.bin"))].map(|file| file.unwrap());
    for copy in &mut copies {
        copy.write_all(b"separuh").unwrap();
    }
    // Jendela aplikasi ikut menunggu, jadi file yang masih terbuka tidak ditunggu.
    let started = Instant::now();
    host.unmount();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!rig.db.is_being_written(&id).unwrap());
    assert!(open.write_all(b"terlambat").is_err());

    // Handle lama ditutup selagi drive yang baru menulis file yang sama.
    let host = rig.mount(false, u64::MAX);
    assert!(fs::read(&path).unwrap() == bytes);
    assert_eq!(fs::read(&kept).unwrap(), b"tetap");
    assert!(!rig.root.join("baru.bin").exists());
    drop(copies);
    let mut again = OpenOptions::new().append(true).open(&path).unwrap();
    again.write_all(b" lagi").unwrap();
    drop(open);
    std::thread::sleep(Duration::from_millis(500));
    again.write_all(b" dan lagi").unwrap();
    drop(again);
    rig.settle(&telegram);
    let expected = [&bytes[..], b" lagi dan lagi"].concat();
    assert!(fs::read(&path).unwrap() == expected);
    assert_eq!(rig.trash(), [version("lama.bin", 8)]);
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn a_file_replaced_while_being_written_is_kept() {
    let (rig, _telegram) = Rig::unlocked("timpa");
    let host = rig.mount(false, u64::MAX);
    let at = |name: &str| rig.root.join(name);
    let replace = |name: &str| {
        fs::write(at("pengganti"), b"pengganti").unwrap();
        fs::rename(at("pengganti"), at(name)).unwrap();
    };

    let mut writer = File::create(at("hasil.txt")).unwrap();
    writer.write_all(b"setengah").unwrap();
    replace("hasil.txt");
    writer.write_all(b" lagi").unwrap();
    drop(writer);
    assert_eq!(fs::read(at("hasil.txt")).unwrap(), b"pengganti");
    wait_until("yang ditimpa utuh di Sampah", || {
        rig.trash() == [version("hasil.txt", 13)]
    });
    rig.clear_trash();

    // File yang masih kosong saat ditimpa dibuang begitu ditutup.
    let mut writer = File::create(at("kosong.txt")).unwrap();
    replace("kosong.txt");
    writer.write_all(b"terlambat").unwrap();
    drop(writer);
    wait_until("file kosong dibuang", || rig.trash().is_empty());
    assert_eq!(fs::read(at("kosong.txt")).unwrap(), b"pengganti");
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn files_closed_during_unmount_are_kept() {
    let (rig, telegram) = Rig::unlocked("tutup");
    let host = rig.mount(false, u64::MAX);
    let at = |name: &str| rig.root.join(name);
    for name in ["lama.txt", "tertimpa.txt"] {
        fs::write(at(name), b"isi lama").unwrap();
    }
    rig.settle(&telegram);

    // `fsync` tetap menyimpan sisa tulisan setelah waktunya diatur aplikasi.
    let mut synced = File::create(at("tersimpan.txt")).unwrap();
    synced.write_all(b"tersimpan").unwrap();
    synced.set_modified(UNIX_EPOCH).unwrap();
    synced.sync_all().unwrap();
    assert!(rig.engine.read_handle().staging().used_bytes() > 0);

    let mut edited = OpenOptions::new().write(true).open(at("lama.txt")).unwrap();
    edited.write_all(b"ISI").unwrap();
    let mut copies = [at("tertimpa.txt"), at("baru.txt")].map(|path| File::create(path).unwrap());
    copies[0].write_all(b"separuh").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            for copy in &mut copies {
                assert!(copy.write_all(b"ditolak").is_err());
            }
            drop((edited, copies));
        });
        host.unmount();
    });

    let host = rig.mount(false, u64::MAX);
    assert_eq!(fs::read(at("lama.txt")).unwrap(), b"ISI lama");
    assert_eq!(fs::read(at("tersimpan.txt")).unwrap(), b"tersimpan");
    assert_eq!(fs::read(at("tertimpa.txt")).unwrap(), b"isi lama");
    assert!(!at("baru.txt").exists());
    host.unmount();
    drop(synced);
    rig.finish();
}

const CHILD_DIR: &str = "NUSADISK_TEST_CHILD_DIR";

/// Bukan tes: proses yang memasang drive lalu menunggu dimatikan.
#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn similar_names_open_their_own_item() {
    let rig = Rig::locked("nama-mirip");
    let host = rig.mount(false, u64::MAX);
    let add = |name: &str, size: u64| {
        rig.db
            .create_file_node(None, name, size, None, &[size as u8; 32], 1)
            .unwrap()
            .id
    };
    let (slash, underscore) = (add("a/b", 1), add("a_b", 2));

    // Daftar folder dan pencarian nama harus menunjuk item yang sama.
    let mut sizes = Vec::new();
    for entry in fs::read_dir(&rig.root).unwrap().flatten() {
        let found = fs::metadata(entry.path()).unwrap();
        assert_eq!(found.ino(), entry.ino(), "{:?}", entry.file_name());
        sizes.push((entry.file_name().into_string().unwrap(), found.len()));
    }
    sizes.sort();
    assert_eq!(sizes, [("a_b".to_owned(), 2), ("a_b (2)".to_owned(), 1)]);

    fs::remove_file(rig.root.join("a_b (2)")).unwrap();
    assert!(rig.db.get_node(&slash).unwrap().is_none());
    assert!(rig.db.get_node(&underscore).unwrap().is_some());
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn a_drive_released_by_another_program_refuses_files() {
    let rig = Rig::locked("dilepas");
    let release = |option: &str| {
        let status = Command::new("fusermount3")
            .args([option, "--"])
            .arg(&rig.root)
            .status();
        assert!(status.unwrap().success());
    };
    let assert_closed = || {
        // Root tidak dibatasi izin folder.
        if !rustix::process::getuid().is_root() {
            let saved = fs::write(rig.root.join("rahasia.txt"), b"x");
            assert_errno(saved, Errno::EACCES);
        }
        let folder = fs::metadata(&rig.root).unwrap();
        assert_eq!(folder.mode() & 0o777, 0o500);
    };

    let host = rig.mount(false, u64::MAX);
    assert!(host.is_attached());
    release("-u");
    assert_closed();
    assert!(!host.is_attached());
    host.unmount();
    assert_closed();

    // Dilepas selagi foldernya masih dipakai, lalu dipasang lagi.
    let host = rig.mount(false, u64::MAX);
    let in_use = File::open(&rig.root).unwrap();
    release("-uz");
    assert_closed();
    assert!(!host.is_attached());
    drop(in_use);
    host.unmount();

    let host = rig.mount(false, u64::MAX);
    assert!(host.is_attached());
    host.unmount();
    assert_closed();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn the_app_notices_a_drive_released_by_another_program() {
    let (rig, _telegram) = Rig::unlocked("disadari");
    let config = MountConfig::new('Z', "Uji").unwrap().at(rig.root.clone());
    let mut vfs = VfsController::new(rig.dir.join("cache"), 64 * MIB);
    assert!(!vfs.release_if_detached());
    vfs.mount(&config, rig.engine.read_handle()).unwrap();
    assert!(!vfs.release_if_detached());
    assert!(vfs.mounted_root().is_some());

    let release = Command::new("fusermount3")
        .args(["-u", "--"])
        .arg(&rig.root)
        .status();
    assert!(release.unwrap().success());
    assert!(vfs.release_if_detached());
    assert_eq!(vfs.state(), &MountState::Unmounted);
    assert!(!vfs.release_if_detached());

    vfs.mount(&config, rig.engine.read_handle()).unwrap();
    vfs.unmount();
    rig.finish();
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn thumbnailers_cannot_read_files() {
    let (rig, telegram) = Rig::unlocked("thumbnail");
    let host = rig.mount(false, u64::MAX);
    let photo = rig.root.join("thumb.jpg");
    fs::write(&photo, b"isi foto").unwrap();
    rig.settle(&telegram);

    let thumbnailer = rig.dir.join("uji-thumbnailer");
    fs::copy("/bin/cat", &thumbnailer).unwrap();
    let read_with = |program: &Path| Command::new(program).arg(&photo).output().unwrap();
    assert_eq!(read_with(Path::new("/bin/cat")).stdout, b"isi foto");
    let refused = read_with(&thumbnailer);
    assert!(!refused.status.success() && refused.stdout.is_empty());
    host.unmount();
    rig.finish();
}

#[test]
#[ignore = "dijalankan oleh a_dead_mount_is_replaced"]
fn child_that_holds_a_mount() {
    let Some(dir) = std::env::var_os(CHILD_DIR).map(PathBuf::from) else {
        return;
    };
    let engine = EngineHandle::start_with_data_dir(dir.join("anak")).unwrap();
    let rig = Rig::with(dir, engine);
    let _host = rig.mount(false, u64::MAX);
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
#[ignore = "butuh /dev/fuse: cargo test -p nusadisk-vfs -- --ignored"]
fn a_dead_mount_is_replaced() {
    let rig = Rig::locked("mati");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact"])
        .arg("fuse_fs::tests::child_that_holds_a_mount")
        .env(CHILD_DIR, &rig.dir)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("anak memasang drive", || {
        let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
        mounts.contains(rig.root.to_str().unwrap())
    });
    assert!(matches!(
        crate::mount_point::prepare(&rig.root),
        Err(VfsError::MountPointBusy(_))
    ));

    child.kill().unwrap();
    child.wait().unwrap();
    assert_errno(fs::read_dir(&rig.root), Errno::ENOTCONN);
    let host = rig.mount(false, u64::MAX);
    fs::create_dir(rig.root.join("hidup")).unwrap();
    host.unmount();
    assert_eq!(fs::read_dir(&rig.root).unwrap().count(), 0);
    rig.finish();
}
