use super::*;
use crate::crypto::decrypt_block;
use crate::telegram::MockBlobTransport;
use uuid::Uuid;

fn test_channel() -> TelegramChannelInfo {
    TelegramChannelInfo {
        channel_id: 1_234_567_890,
        access_hash: 42,
        title: "Test Vault".to_owned(),
    }
}

#[tokio::test]
async fn upload_download_dedup_and_o1_range_read() {
    let dir = std::env::temp_dir().join(format!("nusadisk-storage-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("big-sample.bin");
    let dst_path = dir.join("restored.bin");

    // > 2.5 MiB sehingga mencakup multi-blok dan multi-extent.
    let total_len = PLAINTEXT_BLOCK_SIZE * 2 + 520 * 1024;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 31) % 256) as u8).collect();
    fs::write(&src_path, &payload).unwrap();

    let mut db = VaultDb::open_in_memory().unwrap();
    let transport = MockBlobTransport::new();
    let root_key = RootKey::generate();
    let channel = test_channel();

    // Paksa pecah per 2 blok plaintext -> 2 extent (2 blob terpisah).
    let max_blob = (PLAINTEXT_BLOCK_SIZE as u64) * 2;
    let outcome = upload_file_encrypted(
        &mut db,
        &transport,
        &root_key,
        &channel,
        &src_path,
        None,
        max_blob,
        1_700_000_000,
    )
    .await
    .expect("upload ok");
    assert!(!outcome.deduplicated);
    assert_eq!(outcome.blobs_uploaded, 2);

    // Unduh kembali (plus injeksi FILE_REFERENCE_EXPIRED sekali).
    transport.fail_next_download_with_expired_ref();
    let restored_hash = download_file_decrypted(
        &db,
        &transport,
        &root_key,
        &channel,
        &outcome.node.id,
        &dst_path,
    )
    .await
    .expect("download ok");
    assert_eq!(restored_hash, outcome.blake3_hash);
    assert_eq!(fs::read(&dst_path).unwrap(), payload);

    // Seek O(1) tepat di tengah blok ke-2 -> hanya 1 panggilan download.
    transport.reset_download_call_count();
    let seek_offset = PLAINTEXT_BLOCK_SIZE as u64 + 1234;
    let seek_len = 4096;
    let slice = read_file_range(
        &db,
        &transport,
        &root_key,
        &channel,
        &outcome.node.id,
        seek_offset,
        seek_len,
    )
    .await
    .expect("range read ok");
    assert_eq!(transport.download_call_count(), 1);
    assert_eq!(
        slice.as_slice(),
        &payload[seek_offset as usize..seek_offset as usize + seek_len]
    );

    // Upload kedua dengan isi identik -> terdeduplikasi tanpa upload blob baru.
    let outcome2 = upload_file_encrypted(
        &mut db,
        &transport,
        &root_key,
        &channel,
        &src_path,
        None,
        max_blob,
        1_700_000_010,
    )
    .await
    .expect("dedup upload ok");
    assert!(outcome2.deduplicated);
    assert_eq!(outcome2.blobs_uploaded, 0);
    let extents = db.get_file_extents(&outcome.node.id).unwrap();
    assert_eq!(db.blob_ref_count(&extents[0].blob_id).unwrap(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ndkb_encrypting_reader_matches_block_encryption() {
    let root_key = RootKey::generate();
    let blob_id = [0x42u8; BLOB_ID_LEN];
    let nonce_prefix = [0x17u8; NONCE_PREFIX_LEN];
    let dek = derive_blob_dek(&root_key, &blob_id);

    // Uji > 2 blok agar mencakup blok penuh & blok terakhir parsial.
    let total_len = PLAINTEXT_BLOCK_SIZE * 2 + 12345;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 37) % 251) as u8).collect();

    let mut expected = Vec::new();
    let total_blocks = block_count_for_plaintext(total_len as u64);
    for (idx, chunk) in payload.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
        let is_final = (idx as u64) + 1 == total_blocks;
        let ct = encrypt_block(&dek, &blob_id, &nonce_prefix, idx as u64, is_final, chunk).unwrap();
        expected.extend_from_slice(&ct);
    }

    let mut reader = NdkbEncryptingReader::new(
        std::io::Cursor::new(&payload),
        *dek,
        blob_id,
        nonce_prefix,
        total_len as u64,
    );
    let mut streamed = Vec::new();
    reader.read_to_end(&mut streamed).unwrap();
    assert_eq!(
        streamed.len() as u64,
        ciphertext_size_for_plaintext(total_len as u64)
    );
    assert_eq!(streamed, expected);

    // Uji file kosong.
    let mut empty_reader = NdkbEncryptingReader::new(
        std::io::Cursor::new(&[][..]),
        *dek,
        blob_id,
        nonce_prefix,
        0,
    );
    let mut empty_ct = Vec::new();
    empty_reader.read_to_end(&mut empty_ct).unwrap();
    assert_eq!(empty_ct.len() as u64, ciphertext_size_for_plaintext(0));
    let empty_pt = decrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, &empty_ct).unwrap();
    assert!(empty_pt.is_empty());
}

#[tokio::test]
async fn resumable_upload_skips_completed_parts_and_decrypts_identically() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = std::env::temp_dir().join(format!("nusadisk-resume-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let src_path = dir.join("large-video.bin");
    let dst_path = dir.join("restored-video.bin");

    // > 2 MiB sehingga terbagi menjadi beberapa part 512 KiB.
    let total_len = TELEGRAM_UPLOAD_PART_SIZE * 4 + 300 * 1024;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 53 + 7) % 256) as u8).collect();
    fs::write(&src_path, &payload).unwrap();

    let total_cipher_size = ciphertext_size_for_plaintext(total_len as u64);
    let expected_parts = total_cipher_size
        .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
        .max(1) as usize;
    assert!(expected_parts >= 5);

    let _ = VaultDb::open(&db_path).unwrap();
    let transport = MockBlobTransport::new();
    let root_key = RootKey::generate();
    let channel = test_channel();

    let saved_checkpoint: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let abort_flag = Arc::new(AtomicBool::new(false));
    let parts_seen = Arc::new(AtomicUsize::new(0));

    let cp_clone = Arc::clone(&saved_checkpoint);
    let abort_clone = Arc::clone(&abort_flag);
    let parts_clone = Arc::clone(&parts_seen);
    let on_checkpoint_1: Arc<dyn Fn(u64, Vec<u8>) + Send + Sync> = Arc::new(move |_done, bytes| {
        *cp_clone.lock().unwrap() = Some(bytes);
        let n = parts_clone.fetch_add(1, Ordering::AcqRel) + 1;
        // Trigger pause setelah checkpoint awal + 2 part terunggah.
        if n >= 3 {
            abort_clone.store(true, Ordering::Release);
        }
    });
    let abort_check_1: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || abort_flag.load(Ordering::Acquire));

    let run1 = upload_file_encrypted_with_progress(
        &db_path,
        &transport,
        &root_key,
        &channel,
        &src_path,
        None,
        None,
        DEFAULT_MAX_BLOB_PLAIN_SIZE,
        1_700_000_000,
        None,
        Arc::new(|_| {}),
        on_checkpoint_1,
        abort_check_1,
    )
    .await;
    assert!(matches!(
        run1,
        Err(StorageError::Telegram(TelegramError::Cancelled))
    ));
    let calls_run1 = transport.uploaded_part_call_count();
    assert_eq!(
        calls_run1, 2,
        "expected exactly 2 parts uploaded before pause"
    );
    let resume_bytes = saved_checkpoint
        .lock()
        .unwrap()
        .clone()
        .expect("checkpoint should be captured");

    let progress_events = Arc::new(Mutex::new(Vec::<u64>::new()));
    let pe_clone = Arc::clone(&progress_events);
    let on_progress_2: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |done| {
        pe_clone.lock().unwrap().push(done);
    });

    let outcome = upload_file_encrypted_with_progress(
        &db_path,
        &transport,
        &root_key,
        &channel,
        &src_path,
        None,
        None,
        DEFAULT_MAX_BLOB_PLAIN_SIZE,
        1_700_000_120,
        Some(resume_bytes),
        on_progress_2,
        Arc::new(|_, _| {}),
        Arc::new(|| false),
    )
    .await
    .expect("resumed upload should succeed");

    let calls_run2 = transport.uploaded_part_call_count() - calls_run1;
    assert_eq!(
        calls_run2,
        expected_parts - 2,
        "resumed upload must skip the 2 already-uploaded parts"
    );
    let first_progress = progress_events.lock().unwrap()[0];
    assert!(
        first_progress >= (TELEGRAM_UPLOAD_PART_SIZE as u64) * 2,
        "first progress on resume should start from uploaded bytes, got {first_progress}"
    );

    let db = VaultDb::open(&db_path).unwrap();
    let restored_hash = download_file_decrypted(
        &db,
        &transport,
        &root_key,
        &channel,
        &outcome.node.id,
        &dst_path,
    )
    .await
    .expect("download should decrypt identically");
    assert_eq!(restored_hash, outcome.blake3_hash);
    assert_eq!(fs::read(&dst_path).unwrap(), payload);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_original_date_survives_upload_and_download() {
    let dir = std::env::temp_dir().join(format!("nusadisk-date-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let (transport, root_key, channel) = (
        MockBlobTransport::new(),
        RootKey::generate(),
        test_channel(),
    );
    let db_path = dir.join("vault.db");
    let mut db = VaultDb::open(&db_path).unwrap();
    let taken = 1_100_000_000;
    let now = 1_700_000_000;
    let source = |name: &str, data: &[u8]| {
        let path = dir.join(name);
        fs::write(&path, data).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(taken))
            .unwrap();
        path
    };
    let no_abort = || Arc::new(|| false) as Arc<dyn Fn() -> bool + Send + Sync>;

    let mut nodes = Vec::new();
    // Isi "b" muncul dua kali, jadi salinannya lewat jalur deduplikasi.
    for (name, data) in [("a.jpg", b"a"), ("b.jpg", b"b"), ("b2.jpg", b"b")] {
        let path = source(name, data);
        let outcome = if name == "a.jpg" {
            upload_file_encrypted(
                &mut db,
                &transport,
                &root_key,
                &channel,
                &path,
                None,
                1 << 20,
                now,
            )
            .await
        } else {
            upload_file_encrypted_with_progress(
                &db_path,
                &transport,
                &root_key,
                &channel,
                &path,
                None,
                None,
                1 << 20,
                now,
                None,
                Arc::new(|_| {}),
                Arc::new(|_, _| {}),
                no_abort(),
            )
            .await
        };
        nodes.push(outcome.unwrap().node);
    }
    for node in &nodes {
        assert_eq!(
            (node.created_at, node.modified_at),
            (now, taken as i64),
            "{}",
            node.name
        );
        assert_eq!(db.get_node(&node.id).unwrap().as_ref(), Some(node));
    }

    let modified = |path: &Path| {
        let time = fs::metadata(path).unwrap().modified().unwrap();
        time.duration_since(UNIX_EPOCH).unwrap().as_secs()
    };
    let id = &nodes[0].id;
    let (one, two) = (dir.join("satu.jpg"), dir.join("dua.jpg"));
    download_file_decrypted(&db, &transport, &root_key, &channel, id, &one)
        .await
        .unwrap();
    download_file_decrypted_with_progress(
        &db_path,
        &transport,
        &root_key,
        &channel,
        id,
        &two,
        Arc::new(|_| {}),
        no_abort(),
    )
    .await
    .unwrap();
    assert_eq!([modified(&one), modified(&two)], [taken; 2]);

    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn files_that_differ_only_in_extension_have_their_own_part_file() {
    let part = |name| download::part_path(Path::new(name));
    assert_ne!(part("foto.jpg"), part("foto.png"));
    assert_eq!(
        part("dir/foto.jpg"),
        Path::new("dir/foto.jpg.nusadisk.part")
    );
}
