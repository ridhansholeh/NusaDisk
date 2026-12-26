use super::*;
use crate::test_support::{open_vault, upload_queue, wait_until};

#[test]
fn capacity_shows_the_contents_but_never_fills_up() {
    assert_eq!(display_capacity(0), PIB);
    assert_eq!(display_capacity(40 << 30), PIB);
    assert_eq!(display_capacity(PIB), 2 * PIB);
    assert!(display_capacity(i64::MAX as u64) > i64::MAX as u64);
}

#[cfg(target_os = "linux")]
#[test]
fn new_names_must_fit_the_vault() {
    use std::os::unix::ffi::OsStrExt as _;

    let name = |raw: &[u8]| check_new_name(OsStr::from_bytes(raw)).map(str::to_owned);
    assert_eq!(name(b"foto:1?.jpg").as_deref(), Ok("foto:1?.jpg"));
    assert_eq!(name(b"foto\xff.jpg"), Err(DriveError::InvalidName));
    let kana = "\u{3042}";
    assert_eq!(name(kana.repeat(255).as_bytes()), Ok(kana.repeat(255)));
    assert_eq!(
        name(kana.repeat(256).as_bytes()),
        Err(DriveError::InvalidName)
    );
}

/// Handle baca yang dibuka selagi file masih disalin tetap melihat isi utuhnya,
/// walaupun file itu kemudian dihapus.
#[test]
fn a_deleted_file_reads_in_full_through_an_old_handle() {
    let dir = std::env::temp_dir().join(format!("nusadisk-hapus-{}", uuid::Uuid::now_v7()));
    let (engine, telegram) = open_vault(&dir);
    let vault = engine.read_handle();
    let cache = Arc::new(CachedBlockReader::new(dir.join("cache"), 1 << 20));
    let drive = Drive::new(vault.clone(), cache, false, u64::MAX).unwrap();

    let writer = drive
        .create_file(&mut drive.db().unwrap(), None, "foto.jpg")
        .unwrap();
    let id = writer.node_id.clone().unwrap();
    let reader = {
        let db = drive.db().unwrap();
        let node = db.get_node(&id).unwrap();
        drive.open(&db, node, false).unwrap()
    };
    drive.write(&writer, b"isi foto", 0).unwrap();
    drive.close(&writer);
    wait_until("foto terunggah", || {
        vault.rt_handle().block_on(upload_queue(&vault, &telegram));
        !drive.db().unwrap().is_staged(&id).unwrap()
    });
    drive.delete(&reader).unwrap();

    assert_eq!(drive.attrs(&reader).size, 8);
    let mut text = [0; 16];
    assert_eq!(drive.read(&reader, &mut text, 0), Ok(8));
    assert_eq!(&text[..8], b"isi foto");

    // Data yang kurang dari ukurannya: galat, bukan sukses tanpa isi yang membuat
    // Windows mengulang selamanya, atau file terpotong di Linux.
    let extents = drive.db().unwrap().get_file_extents(&id).unwrap();
    for stored in [Vec::new(), extents] {
        let broken = {
            let mut db = drive.db().unwrap();
            let node = db
                .create_file_node(None, "rusak.bin", 12, None, &[1; 32], 1)
                .unwrap();
            db.insert_file_extents(&node.id, &stored).unwrap();
            drive.open(&db, Some(node), false).unwrap()
        };
        assert_eq!(drive.read(&broken, &mut text, 0), Err(DriveError::Io));
        assert_eq!(drive.read(&broken, &mut text, 8), Err(DriveError::Io));
        assert_eq!(
            drive.read(&broken, &mut text, 12),
            Err(DriveError::EndOfFile)
        );
    }
    drop((drive, engine));
    let _ = std::fs::remove_dir_all(dir);
}
