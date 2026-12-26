use std::fs::{self, FileTimes, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use nusadisk_core::EngineHandle;
use nusadisk_core::db::TransferStatus;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, ImpersonateLoggedOnUser, RevertToSelf, SID_AND_ATTRIBUTES,
    TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_DELETE_ON_CLOSE, GetDiskFreeSpaceExW, QueryDosDeviceW, ReplaceFileW,
};

use super::*;
use crate::available_drive_letters;
use crate::drive::PIB;
use crate::test_support::{db_jobs, open_vault, pause, upload_queue, wait_until};

const ERROR_WRITE_PROTECT: i32 = 19;
const ERROR_DISK_FULL: i32 = 112;
const MIB: u64 = 1 << 20;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;

#[test]
fn drive_errors_keep_their_windows_status() {
    for (err, status) in [
        (DriveError::NotFound, STATUS_OBJECT_NAME_NOT_FOUND),
        (DriveError::PathNotFound, STATUS_OBJECT_PATH_NOT_FOUND),
        (DriveError::Exists, STATUS_OBJECT_NAME_COLLISION),
        (DriveError::NotEmpty, STATUS_DIRECTORY_NOT_EMPTY),
        (DriveError::IsDirectory, STATUS_FILE_IS_A_DIRECTORY),
        (DriveError::NotADirectory, STATUS_NOT_A_DIRECTORY),
        (DriveError::InvalidName, STATUS_OBJECT_NAME_INVALID),
        (DriveError::AccessDenied, STATUS_ACCESS_DENIED),
        (DriveError::IntoItself, STATUS_ACCESS_DENIED),
        (DriveError::ReadOnly, STATUS_MEDIA_WRITE_PROTECTED),
        (DriveError::NoSpace, STATUS_DISK_FULL),
        (DriveError::Busy, STATUS_SHARING_VIOLATION),
        (DriveError::NotReady, STATUS_DEVICE_NOT_READY),
        (DriveError::EndOfFile, STATUS_END_OF_FILE),
        (DriveError::Io, STATUS_UNEXPECTED_IO_ERROR),
    ] {
        let sent = FspError::from(err);
        assert!(
            matches!(sent, FspError::NTSTATUS(code) if code == status),
            "{err:?} menjadi {sent:?}"
        );
    }
}

/// Kapasitas total dan ruang kosong seperti yang dilihat Windows.
fn capacity(root: &Path) -> (u64, u64) {
    let wide = to_wide_null(&root.to_string_lossy());
    let (mut total, mut free) = (0u64, 0u64);
    let ok =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) };
    assert_ne!(ok, 0);
    (total, free)
}

/// Menjalankan `work` tanpa hak milik pengguna ini, seperti akun lain di PC yang sama.
fn as_another_user<T>(work: impl FnOnce() -> T) -> T {
    let access = TOKEN_DUPLICATE | TOKEN_IMPERSONATE | TOKEN_QUERY;
    let token = process_token(access).unwrap();
    let user = token_user(&token).unwrap();
    let owner = SID_AND_ATTRIBUTES {
        Sid: unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid },
        Attributes: 0,
    };
    let mut other = std::ptr::null_mut();
    let none = std::ptr::null();
    let other = unsafe {
        let token = token.as_raw_handle();
        check(CreateRestrictedToken(
            token,
            0,
            1,
            &owner,
            0,
            none,
            0,
            none.cast(),
            &mut other,
        ))
        .unwrap();
        OwnedHandle::from_raw_handle(other)
    };
    check(unsafe { ImpersonateLoggedOnUser(other.as_raw_handle()) }).unwrap();
    let result = work();
    // Thread yang gagal kembali tidak boleh dipakai lagi.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}

#[test]
#[ignore = "butuh driver WinFsp: cargo test -p nusadisk-vfs -- --ignored"]
fn mounted_drive_refuses_other_accounts() {
    let dir = std::env::temp_dir().join(format!("nusadisk-owner-{}", std::process::id()));
    let engine = EngineHandle::start_with_data_dir(dir.clone()).unwrap();
    // Huruf lain dari tes yang berjalan bersamaan.
    let letters = available_drive_letters();
    let letter = letters[letters.len() / 4];
    let config = MountConfig::new(letter, "Uji").unwrap();
    let cache = Arc::new(CachedBlockReader::new(dir.join("cache"), 1024 * 1024));
    let host = MountedHost::mount(&config, engine.read_handle(), cache).unwrap();
    let db = VaultDb::open(engine.read_handle().db_path()).unwrap();
    db.create_file_node(None, "rahasia.txt", 0, None, &[1; 32], 1)
        .unwrap();

    // Akun lain tidak melihat huruf drive ini, tetapi bisa membuka perangkatnya.
    let mut device = [0u16; 260];
    let drive = to_wide_null(&format!("{letter}:"));
    let len = unsafe { QueryDosDeviceW(drive.as_ptr(), device.as_mut_ptr(), 260) };
    assert_ne!(len, 0);
    let device = String::from_utf16_lossy(&device);
    let device = device.split('\0').next().unwrap();
    let mut opened = Vec::new();
    for root in [format!("{letter}:\\"), format!(r"\\?\GLOBALROOT{device}\")] {
        let secret = format!("{root}rahasia.txt");
        let new = format!("{root}Titipan");
        assert!(fs::File::open(&secret).is_ok(), "pemilik: {secret}");
        assert!(fs::read_dir(&root).is_ok(), "pemilik: {root}");
        let results = as_another_user(|| {
            [
                fs::File::open(&secret).err(),
                fs::read_dir(&root).err(),
                fs::create_dir(&new).err(),
            ]
        });
        opened.push(results.map(|err| err.map(|err| err.kind())));
    }
    host.unmount();
    drop((db, engine));
    let _ = fs::remove_dir_all(&dir);
    let refused = [Some(ErrorKind::PermissionDenied); 3];
    assert_eq!(opened, [refused; 2]);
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
    // Juga menjadi huruf besar semua, dan lewat nama yang diketik berbeda.
    for name in ["DUA.TXT", "DUA.txt"] {
        fs::rename(sub.join("dua.txt"), sub.join(name)).unwrap();
        assert_eq!(db.get_node(&one).unwrap().unwrap().name, name);
    }
    for name in ["SUB", "Sub"] {
        fs::rename(a.join("sub"), a.join(name)).unwrap();
        let mut folders = fs::read_dir(&a).unwrap().map(|e| e.unwrap().file_name());
        assert!(folders.any(|folder| folder == name), "{name}");
    }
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
        let host =
            MountedHost::mount_limited(&config, engine.read_handle(), cache, 140 * MIB).unwrap();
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
        let host = MountedHost::mount_limited(&config, engine.read_handle(), cache, limit).unwrap();
        (host, PathBuf::from(format!("{letter}:\\")))
    };
    let (host, root) = mount(u64::MAX);
    let db = VaultDb::open(handle.db_path()).unwrap();
    let find = |name: &str| match resolve_virtual_path(&db, name).unwrap() {
        Some(ResolvedNode::Entry(entry)) => Some(entry.node),
        _ => None,
    };

    // File yang isinya tidak tercatat: galat, bukan pembacaan yang tidak pernah selesai.
    db.create_file_node(None, "rusak.bin", 8, None, &[1; 32], 1)
        .unwrap();
    fs::read(root.join("rusak.bin")).unwrap_err();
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
