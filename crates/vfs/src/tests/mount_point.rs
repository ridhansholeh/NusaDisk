use std::os::unix::fs::symlink;

use super::*;

#[test]
fn only_an_empty_folder_becomes_the_drive() {
    let dir = std::env::temp_dir().join(format!("nusadisk-mount-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let point = dir.join("NusaDisk");

    prepare(&point).unwrap();
    assert!(point.is_dir());
    prepare(&point).unwrap();

    let photo = point.join("foto.jpg");
    fs::write(&photo, b"isi").unwrap();
    let refused = VfsError::MountPointNotEmpty(point.canonicalize().unwrap());
    assert_eq!(prepare(&point), Err(refused));
    assert_eq!(fs::read(&photo).unwrap(), b"isi");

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
