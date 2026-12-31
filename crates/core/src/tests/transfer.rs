use super::*;
use crate::crypto::RootKey;
use crate::storage::{DEFAULT_MAX_BLOB_PLAIN_SIZE, upload_file_encrypted};
use crate::telegram::{MockBlobTransport, TelegramChannelInfo, TelegramError};

#[test]
fn transfer_control_and_recursive_folder_expansion() {
    let ctrl = TransferControl::new();
    ctrl.pause("j1");
    assert!(ctrl.is_paused("j1"));
    ctrl.resume("j1");
    assert!(!ctrl.is_paused("j1"));
    ctrl.cancel("j1");
    assert!(ctrl.is_cancelled("j1"));
    ctrl.clear("j1");
    assert!(!ctrl.is_cancelled("j1"));

    let dir = std::env::temp_dir().join(format!("nusadisk-expand-test-{}", Uuid::now_v7()));
    let sub = dir.join("liburan");
    std::fs::create_dir_all(&sub).unwrap();
    let f1 = dir.join("cover.jpg");
    let f2 = sub.join("beach.png");
    std::fs::write(&f1, b"abc").unwrap();
    std::fs::write(&f2, b"defgh").unwrap();

    let db = VaultDb::open_in_memory().unwrap();
    let expanded = expand_upload_paths(&db, std::slice::from_ref(&dir), None, 100).unwrap();
    assert_eq!(expanded.len(), 2);
    let folders = db.list_all_folders().unwrap();
    assert_eq!(folders.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_is_not_uploaded_into_a_file_with_its_name() {
    let dir = std::env::temp_dir().join(format!("nusadisk-expand-test-{}", Uuid::now_v7()));
    let album = dir.join("album");
    std::fs::create_dir_all(&album).unwrap();
    std::fs::write(album.join("a.jpg"), b"a").unwrap();
    let db = VaultDb::open_in_memory().unwrap();
    db.create_file_node(None, "album", 1, None, &[1; 32], 1)
        .unwrap();

    let items = expand_upload_paths(&db, &[album], None, 100).unwrap();
    let parent = items[0].parent_id.as_deref().unwrap();
    assert_eq!(db.get_node(parent).unwrap().unwrap().name, "album (2)");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn folders_download_with_their_contents_and_never_overwrite() {
    let dest = std::env::temp_dir().join(format!("nusadisk-download-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(dest.join("Album")).unwrap();
    std::fs::write(dest.join("Foto.jpg"), b"milik pengguna").unwrap();

    let db = VaultDb::open_in_memory().unwrap();
    let file = |parent: Option<&str>, name: &str| {
        db.create_file_node(parent, name, 1, None, &[1; 32], 1)
            .unwrap()
            .id
    };
    let album = db.create_folder(None, "Album", 1).unwrap().id;
    let empty = db.create_folder(Some(&album), "kosong", 1).unwrap().id;
    let inner = file(Some(&album), "a.jpg");
    let escaping = file(Some(&album), "../../jahat.txt");
    let photo = file(None, "foto.jpg");
    let deleted = file(None, "terhapus.jpg");
    db.soft_delete_node(&deleted, 2).unwrap();

    // `inner` dan `empty` sudah ikut di dalam `album`.
    let picked = [inner.clone(), empty, album, photo.clone(), deleted];
    let download = || {
        let jobs = prepare_downloads(&db, &picked, &dest, 3).unwrap();
        let mut found: Vec<(String, String)> = jobs
            .iter()
            .map(|job| {
                db.insert_transfer_job(job).unwrap();
                let path = Path::new(&job.local_path).strip_prefix(&dest).unwrap();
                let parts: Vec<_> = path.iter().map(|part| part.to_str().unwrap()).collect();
                (parts.join("/"), job.node_id.clone().unwrap())
            })
            .collect();
        found.sort();
        found
    };
    let expected = |n: u32| {
        [
            (format!("Album ({n})/.._.._jahat.txt"), escaping.clone()),
            (format!("Album ({n})/a.jpg"), inner.clone()),
            (format!("foto ({n}).jpg"), photo.clone()),
        ]
    };
    if cfg!(windows) {
        assert_eq!(download(), expected(2));
        assert!(dest.join("Album (2)").join("kosong").is_dir());
        // `foto (2).jpg` belum ada di disk, tetapi sudah ditunggu unduhan pertama.
        assert_eq!(download(), expected(3));
    } else {
        // Linux membedakan huruf besar dan kecil, jadi `foto.jpg` belum terpakai.
        assert_eq!(download()[2].0, "foto.jpg");
        assert!(dest.join("Album (2)").join("kosong").is_dir());
        assert_eq!(download()[2].0, "foto (2).jpg");
    }
    assert_eq!(
        std::fs::read(dest.join("Foto.jpg")).unwrap(),
        b"milik pengguna"
    );

    let _ = std::fs::remove_dir_all(&dest);
}

#[tokio::test]
async fn mock_flood_wait_retry_succeeds() {
    let dir = std::env::temp_dir().join(format!("nusadisk-flood-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hello.txt");
    std::fs::write(&file, b"hello flood wait").unwrap();

    let mut db = VaultDb::open_in_memory().unwrap();
    let transport = MockBlobTransport::new();
    transport.fail_next_upload_with_flood_wait(1);
    let root_key = RootKey::generate();
    let channel = TelegramChannelInfo {
        channel_id: 1,
        access_hash: 2,
        title: "Flood Test".to_owned(),
    };

    let first = upload_file_encrypted(
        &mut db,
        &transport,
        &root_key,
        &channel,
        &file,
        None,
        DEFAULT_MAX_BLOB_PLAIN_SIZE,
        100,
    )
    .await;
    assert!(matches!(
        first,
        Err(crate::storage::StorageError::Telegram(
            TelegramError::FloodWait { seconds: 1 }
        ))
    ));

    let second = upload_file_encrypted(
        &mut db,
        &transport,
        &root_key,
        &channel,
        &file,
        None,
        DEFAULT_MAX_BLOB_PLAIN_SIZE,
        101,
    )
    .await
    .expect("retry after flood wait ok");
    assert_eq!(second.blobs_uploaded, 1);

    let _ = std::fs::remove_dir_all(&dir);
}
