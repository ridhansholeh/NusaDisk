use super::*;
use crate::storage::{download_file_decrypted, read_file_range};
use crate::telegram::MockBlobTransport;
use uuid::Uuid;

#[tokio::test]
async fn packs_many_small_files_into_one_blob_and_reads_cross_block_file() {
    let dir = std::env::temp_dir().join(format!("nusadisk-packfile-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut inputs = Vec::new();
    let mut expected_payloads = Vec::new();
    // 12 file x 140 KiB = ~1.64 MiB -> melewati batas blok 1 MiB.
    for i in 0..12u8 {
        let path = dir.join(format!("foto-{i:02}.bin"));
        let data: Vec<u8> = (0..(140 * 1024))
            .map(|j| ((j as u8).wrapping_mul(i.wrapping_add(3))) ^ i)
            .collect();
        std::fs::write(&path, &data).unwrap();
        expected_payloads.push(data);
        inputs.push(PackfileInput {
            local_path: path,
            staged: None,
            parent_id: None,
            file_name: format!("foto-{i:02}.bin"),
            mime_type: Some("application/octet-stream".to_owned()),
            job_id: None,
        });
    }

    let mut db = VaultDb::open_in_memory().unwrap();
    let transport = MockBlobTransport::new();
    let root_key = RootKey::generate();
    let channel = TelegramChannelInfo {
        channel_id: 99,
        access_hash: 1,
        title: "Pack Vault".to_owned(),
    };

    let mut progress_seen = 0u64;
    let outcome = upload_packfile_batch(
        &mut db,
        &transport,
        &root_key,
        &channel,
        &inputs,
        DEFAULT_PACKFILE_TARGET_BYTES,
        1_700_000_000,
        |done| progress_seen = done,
    )
    .await
    .expect("packfile upload ok");

    assert_eq!(outcome.blobs_uploaded, 1);
    assert_eq!(outcome.packed_file_count, 12);
    assert_eq!(outcome.deduplicated_count, 0);
    assert_eq!(progress_seen, 12 * 140 * 1024);

    // File index 7 melintasi batas blok 1 MiB (7 * 140 KiB = 980 KiB .. 1120 KiB).
    let mid_node = &outcome.nodes[7];
    let ext = &db.get_file_extents(&mid_node.id).unwrap()[0];
    let blob = db.get_blob(&ext.blob_id).unwrap().unwrap();
    assert!(blob.is_packfile);

    let restored = dir.join("restored-07.bin");
    download_file_decrypted(
        &db,
        &transport,
        &root_key,
        &channel,
        &mid_node.id,
        &restored,
    )
    .await
    .expect("download mid file ok");
    assert_eq!(std::fs::read(&restored).unwrap(), expected_payloads[7]);

    let slice = read_file_range(
        &db,
        &transport,
        &root_key,
        &channel,
        &mid_node.id,
        40_000,
        32_000,
    )
    .await
    .expect("range read cross-block ok");
    assert_eq!(slice.as_slice(), &expected_payloads[7][40_000..72_000]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn packfile_part_source_matches_manual_encryption_and_streams() {
    use crate::telegram::TELEGRAM_UPLOAD_PART_SIZE;

    let dir = std::env::temp_dir().join(format!("nusadisk-packfile-stream-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let _ = VaultDb::open(&db_path).unwrap();

    let sizes = [300 * 1024usize, 900 * 1024, 500 * 1024];
    let mut combined = Vec::new();
    let mut entries = Vec::new();
    let mut inputs = Vec::new();
    let mut cursor = 0u64;
    for (i, &sz) in sizes.iter().enumerate() {
        let path = dir.join(format!("part-{i}.bin"));
        let data: Vec<u8> = (0..sz).map(|j| ((j * 17 + i * 13) % 256) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        combined.extend_from_slice(&data);
        inputs.push(PackfileInput {
            local_path: path,
            staged: None,
            parent_id: None,
            file_name: format!("part-{i}.bin"),
            mime_type: Some("application/octet-stream".to_owned()),
            job_id: None,
        });
        entries.push((inputs[i].clone(), cursor, sz as u64));
        cursor += sz as u64;
    }

    let root_key = RootKey::generate();
    let blob_id = [0x5Au8; BLOB_ID_LEN];
    let nonce_prefix = [0xA5u8; NONCE_PREFIX_LEN];
    let dek = derive_blob_dek(&root_key, &blob_id);

    let total_blocks = block_count_for_plaintext(cursor);
    let mut expected_ct = Vec::new();
    for (b_idx, chunk) in combined.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
        let is_final = b_idx as u64 + 1 == total_blocks;
        let ct =
            encrypt_block(&dek, &blob_id, &nonce_prefix, b_idx as u64, is_final, chunk).unwrap();
        expected_ct.extend_from_slice(&ct);
    }

    let mut source = PackfilePartSource::new(entries, cursor, *dek, blob_id, nonce_prefix);
    let total_parts = expected_ct.len().div_ceil(TELEGRAM_UPLOAD_PART_SIZE) as i32;
    let mut streamed_ct = Vec::new();
    for p in 0..total_parts {
        streamed_ct.extend_from_slice(&source.read_part(p, TELEGRAM_UPLOAD_PART_SIZE).unwrap());
    }
    assert_eq!(streamed_ct, expected_ct);

    let transport = MockBlobTransport::new();
    let channel = TelegramChannelInfo {
        channel_id: 77,
        access_hash: 2,
        title: "Stream Pack".to_owned(),
    };
    let progress_calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let prog_cb = Arc::clone(&progress_calls);
    let outcome = upload_packfile_batch_streaming(
        &db_path,
        &Staging::new(dir.join("staging")),
        &transport,
        &root_key,
        &channel,
        &inputs,
        DEFAULT_PACKFILE_TARGET_BYTES,
        1_700_000_000,
        Arc::new(move |done| {
            prog_cb.fetch_max(done, std::sync::atomic::Ordering::AcqRel);
        }),
        Arc::new(|| false),
    )
    .await
    .expect("streaming packfile ok");

    assert_eq!(outcome.blobs_uploaded, 1);
    assert_eq!(outcome.packed_file_count, 3);
    assert_eq!(
        progress_calls.load(std::sync::atomic::Ordering::Acquire),
        cursor
    );

    let db = VaultDb::open_existing(&db_path).unwrap();
    let restored = dir.join("restored-1.bin");
    download_file_decrypted(
        &db,
        &transport,
        &root_key,
        &channel,
        &outcome.nodes[1].id,
        &restored,
    )
    .await
    .expect("download middle file ok");
    assert_eq!(
        std::fs::read(&restored).unwrap(),
        &combined[sizes[0]..sizes[0] + sizes[1]]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn small_files_keep_their_original_date() {
    let dir = std::env::temp_dir().join(format!("nusadisk-packdate-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let taken = 1_100_000_000;

    let input = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, name).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(taken))
            .unwrap();
        PackfileInput {
            local_path: path,
            staged: None,
            parent_id: None,
            file_name: name.to_owned(),
            mime_type: None,
            job_id: None,
        }
    };
    let inputs = [input("a.txt"), input("b.txt")];
    let db_path = dir.join("vault.db");
    let mut db = VaultDb::open(&db_path).unwrap();
    let (transport, root_key) = (MockBlobTransport::new(), RootKey::generate());
    let channel = TelegramChannelInfo {
        channel_id: 99,
        access_hash: 1,
        title: "Pack Vault".to_owned(),
    };
    let staging = Staging::new(dir.join("staging"));

    // Tiap jalur dijalankan dua kali: diunggah, lalu dideduplikasi.
    let mut nodes = Vec::new();
    for round in 0..2 {
        let done = upload_packfile_batch(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &inputs[..1],
            DEFAULT_PACKFILE_TARGET_BYTES,
            1_700_000_000,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(done.deduplicated_count, round);
        nodes.extend(done.nodes);
        let done = upload_packfile_batch_streaming(
            &db_path,
            &staging,
            &transport,
            &root_key,
            &channel,
            &inputs[1..],
            DEFAULT_PACKFILE_TARGET_BYTES,
            1_700_000_000,
            Arc::new(|_| {}),
            Arc::new(|| false),
        )
        .await
        .unwrap();
        assert_eq!(done.deduplicated_count, round);
        nodes.extend(done.nodes);
    }
    let names: Vec<_> = nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["a.txt", "b.txt", "a (2).txt", "b (2).txt"]);
    for node in &nodes {
        assert_eq!(node.modified_at, taken as i64, "{}", node.name);
        assert_eq!(db.get_node(&node.id).unwrap().as_ref(), Some(node));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
