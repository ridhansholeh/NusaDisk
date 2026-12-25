use super::*;
use nusadisk_core::crypto::{PLAINTEXT_BLOCK_SIZE, encrypt_block};
use nusadisk_core::telegram::MockBlobTransport;
use uuid::Uuid;

fn temp_cache_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nusadisk-cache-{tag}-{}", Uuid::now_v7()))
}

#[test]
fn lru_eviction_order_and_max_bytes_enforcement() {
    let dir = temp_cache_dir("evict");
    let cache = EncryptedLruDiskCache::open(dir.clone(), 20);

    let k1 = BlockKey {
        blob_id: [1u8; 32],
        block_index: 0,
    };
    let k2 = BlockKey {
        blob_id: [1u8; 32],
        block_index: 1,
    };
    let k3 = BlockKey {
        blob_id: [1u8; 32],
        block_index: 2,
    };

    cache.put(k1, &[0xAA; 10]);
    cache.put(k2, &[0xBB; 10]);
    assert_eq!(cache.stats().used_bytes, 20);
    // Akses k1 agar k2 menjadi entri paling lama tidak dipakai.
    assert_eq!(cache.get(&k1).unwrap(), vec![0xAA; 10]);
    // Masukkan k3 -> k2 harus ter-evict, k1 & k3 tetap ada.
    cache.put(k3, &[0xCC; 10]);
    assert_eq!(cache.stats().used_bytes, 20);
    assert!(cache.contains(&k1));
    assert!(!cache.contains(&k2));
    assert!(cache.contains(&k3));

    // Perkecil batas -> evict k1.
    cache.set_max_bytes(10);
    assert_eq!(cache.stats().used_bytes, 10);
    assert!(!cache.contains(&k1));
    assert!(cache.contains(&k3));

    // Bersihkan seluruh cache.
    cache.clear();
    assert_eq!(cache.stats().used_bytes, 0);
    assert_eq!(cache.stats().entry_count, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_ahead_boundary_handles_last_block_and_clamps() {
    let plain_size = (PLAINTEXT_BLOCK_SIZE as u64) * 2 + 500;
    let cipher_size = (CIPHERTEXT_BLOCK_SIZE as u64) * 2 + 516;
    let blob = BlobRecord {
        id: [7u8; 32],
        channel_id: 1,
        message_id: 10,
        nonce_prefix: [9u8; 16],
        plain_size,
        cipher_size,
        is_packfile: false,
        created_at: 1,
    };

    let specs = plan_prefetch_blocks(&blob, 0, 3);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].key.block_index, 1);
    assert_eq!(specs[0].cipher_len, CIPHERTEXT_BLOCK_SIZE);
    assert_eq!(specs[1].key.block_index, 2);
    assert_eq!(specs[1].cipher_len, 516);

    assert!(plan_prefetch_blocks(&blob, 2, 3).is_empty());
}

#[test]
fn sequential_detector_vs_random_seek() {
    let mut det = SequentialDetector::default();
    let b = [3u8; 32];
    assert!(det.observe(b, 0));
    assert!(det.observe(b, 1));
    assert!(det.observe(b, 3));
    // Random seek jauh ke depan -> bukan sekuensial.
    assert!(!det.observe(b, 20));
    assert!(det.observe(b, 21));
}

#[tokio::test]
async fn cached_block_reader_hits_cache_and_triggers_prefetch() {
    let dir = temp_cache_dir("reader");
    let reader = Arc::new(CachedBlockReader::new(dir.clone(), 16 * 1024 * 1024));
    let root_key = RootKey::generate();
    let blob_id = [5u8; 32];
    let nonce_prefix = [6u8; 16];
    let dek = derive_blob_dek(&root_key, &blob_id);

    let total_plain = PLAINTEXT_BLOCK_SIZE * 2 + 1024;
    let payload: Vec<u8> = (0..total_plain).map(|i| ((i * 13) % 251) as u8).collect();
    let mut full_ct = Vec::new();
    for (idx, chunk) in payload.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
        let is_final = idx == 2;
        let block =
            encrypt_block(&dek, &blob_id, &nonce_prefix, idx as u64, is_final, chunk).unwrap();
        full_ct.extend_from_slice(&block);
    }

    let blob = BlobRecord {
        id: blob_id,
        channel_id: 42,
        message_id: 7,
        nonce_prefix,
        plain_size: payload.len() as u64,
        cipher_size: full_ct.len() as u64,
        is_packfile: false,
        created_at: 1,
    };
    let extents = vec![FileExtentRecord {
        node_id: "n1".to_owned(),
        extent_index: 0,
        blob_id,
        blob_offset: 0,
        length: payload.len() as u64,
    }];
    let channel = TelegramChannelInfo {
        channel_id: 42,
        access_hash: 1,
        title: "Vault".to_owned(),
    };
    let transport = Arc::new(MockBlobTransport::new());
    transport.seed_blob(42, 7, full_ct);

    let det = Mutex::new(SequentialDetector::default());
    let handle = tokio::runtime::Handle::current();

    // Baca 4 KB awal -> trigger download blok 0 + background prefetch blok 1 & 2.
    let slice1 = reader
        .read_range(
            &extents,
            |_| Ok(Some(blob.clone())),
            transport.clone(),
            &root_key,
            &channel,
            0,
            4096,
            Some(&det),
            Some(&handle),
        )
        .await
        .unwrap();
    assert_eq!(slice1.as_slice(), &payload[..4096]);

    // Tunggu sebentar agar background prefetch selesai.
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let calls_after_prefetch = transport.download_call_count();
    assert_eq!(calls_after_prefetch, 3);

    // Baca blok 1 -> harus dilayani dari disk cache tanpa download jaringan baru!
    let offset = PLAINTEXT_BLOCK_SIZE as u64 + 10;
    let slice2 = reader
        .read_range(
            &extents,
            |_| Ok(Some(blob.clone())),
            transport.clone(),
            &root_key,
            &channel,
            offset,
            512,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        slice2.as_slice(),
        &payload[offset as usize..offset as usize + 512]
    );
    assert_eq!(transport.download_call_count(), calls_after_prefetch);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn evict_blob_removes_only_target_blob_from_disk_and_hot_cache() {
    let dir = temp_cache_dir("evict-blob");
    let reader = CachedBlockReader::new(dir.clone(), 1024 * 1024);
    let target = [0xAAu8; 32];
    let keep = [0xBBu8; 32];
    let kt0 = BlockKey {
        blob_id: target,
        block_index: 0,
    };
    let kt1 = BlockKey {
        blob_id: target,
        block_index: 1,
    };
    let kk0 = BlockKey {
        blob_id: keep,
        block_index: 0,
    };

    reader.disk.put(kt0, b"aaaa");
    reader.disk.put(kt1, b"bbbb");
    reader.disk.put(kk0, b"cccc");
    reader.hot.put(kt0, b"plain-a".to_vec());
    reader.hot.put(kk0, b"plain-c".to_vec());

    reader.evict_blob(&target);

    assert!(!reader.disk.contains(&kt0));
    assert!(!reader.disk.contains(&kt1));
    assert!(reader.disk.contains(&kk0));
    assert!(reader.hot.get(&kt0).is_none());
    assert!(reader.hot.get(&kk0).is_some());
    assert_eq!(reader.stats().used_bytes, 4);

    let _ = fs::remove_dir_all(&dir);
}
