use std::os::unix::fs::symlink;

use super::*;

#[test]
fn only_an_empty_folder_becomes_the_drive() {
    let dir = std::env::temp_dir().join(format!("nusadisk-mount-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let point = dir.join("NusaDisk");

    let mode = || fs::metadata(&point).unwrap().permissions().mode() & 0o777;

    // Bisa ditulis hanya selama drive sedang dipasang.
    let folder = prepare(&point).unwrap();
    assert_eq!(mode(), 0o700);
    drop(folder);
    assert_eq!(mode(), 0o500);

    let photo = point.join("foto.jpg");
    let folder = prepare(&point).unwrap();
    fs::write(&photo, b"isi").unwrap();
    drop(folder);
    let refused = VfsError::MountPointNotEmpty(point.canonicalize().unwrap());
    assert_eq!(prepare(&point).err(), Some(refused));
    assert_eq!(fs::read(&photo).unwrap(), b"isi");
    fs::set_permissions(&point, Permissions::from_mode(0o700)).unwrap();

    let (link, empty) = (dir.join("tautan"), dir.join("kosong"));
    fs::create_dir(&empty).unwrap();
    symlink(&empty, &link).unwrap();
    for other in [&link, &photo] {
        assert!(matches!(
            prepare(other),
            Err(VfsError::MountPointNotEmpty(_))
        ));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn another_mount_is_never_covered() {
    // `/proc` selalu berupa pemasangan milik sistem.
    let refused = VfsError::MountPointBusy(PathBuf::from("/proc"));
    assert_eq!(prepare(Path::new("/proc")).err(), Some(refused));
}

#[test]
fn a_covered_drive_is_still_attached() {
    let mounts = concat!(
        "43 22 0:53 / /mnt/dua rw - fuse.nusadisk NusaDisk rw\n",
        "44 43 0:54 / /mnt/dua rw - fuse.lain host:/ rw\n",
    );
    let attached = |path: &str| mounts_at(mounts, Path::new(path)).any(|kind| kind == FS_TYPE);
    assert!(attached("/mnt/dua") && !attached("/mnt"));
}

#[test]
fn recognizes_only_its_own_mount() {
    let mounts = concat!(
        "22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n",
        "40 22 0:50 / /home/u/NusaDisk rw,nosuid shared:9 - fuse.nusadisk NusaDisk rw\n",
        "41 22 0:51 / /home/u/foto rw - fuse.sshfs host:/ rw\n",
        "42 22 0:52 / /home/a\\040b\\134/NusaDisk rw - fuse.nusadisk NusaDisk rw\n",
        "43 22 0:53 / /mnt/dua rw - fuse.nusadisk NusaDisk rw\n",
        "44 43 0:54 / /mnt/dua rw - fuse.sshfs host:/ rw\n",
    );
    let ours = |path: &str| is_ours(mounts, Path::new(path));
    assert!(ours("/home/u/NusaDisk") && ours(r"/home/a b\/NusaDisk"));
    for other in ["/home/u/foto", "/home/u", "/home/u/NusaDisk2", "/mnt/dua"] {
        assert!(!ours(other), "{other}");
    }
}
