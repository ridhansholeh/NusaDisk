use super::*;
use nusadisk_core::crypto::{derive_blob_dek, encrypt_block};
use nusadisk_core::telegram::MockBlobTransport;
use uuid::Uuid;

#[tokio::test]
async fn reads_a_whole_file_into_memory_only_within_the_limit() {
    let dir = std::env::temp_dir().join(format!("nusadisk-read-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let reader = Arc::new(CachedBlockReader::new(dir.join("cache"), 16 * 1024 * 1024));
    let transport = Arc::new(MockBlobTransport::new());
    let root_key = RootKey::generate();
    let channel = TelegramChannelInfo {
        channel_id: 42,
        access_hash: 1,
        title: "Vault".to_owned(),
    };

    // File dua blok yang disimpan sebagai dua extent dari dua blob berbeda.
    let payload: Vec<u8> = (0..PLAINTEXT_BLOCK_SIZE + 700)
        .map(|i| ((i * 13) % 251) as u8)
        .collect();
    let mut db = VaultDb::open(&db_path).unwrap();
    let size = payload.len() as u64;
    let node = db
        .create_file_node(None, "foto.jpg", size, None, &[0; 32], 1)
        .unwrap();
    let empty = db
        .create_file_node(None, "kosong.txt", 0, None, &[0; 32], 1)
        .unwrap();
    let folder = db.create_folder(None, "folder", 1).unwrap();
    let mut extents = Vec::new();
    for (index, part) in payload.chunks(PLAINTEXT_BLOCK_SIZE).enumerate() {
        let blob_id = [index as u8 + 1; 32];
        let nonce_prefix = [6u8; 16];
        let dek = derive_blob_dek(&root_key, &blob_id);
        let ct = encrypt_block(&dek, &blob_id, &nonce_prefix, 0, true, part).unwrap();
        db.insert_blob(&BlobRecord {
            id: blob_id,
            channel_id: 42,
            message_id: index as i64 + 7,
            nonce_prefix,
            plain_size: part.len() as u64,
            cipher_size: ct.len() as u64,
            is_packfile: false,
            created_at: 1,
        })
        .unwrap();
        transport.seed_blob(42, index as i64 + 7, ct);
        extents.push(FileExtentRecord {
            node_id: node.id.clone(),
            extent_index: index as u32,
            blob_id,
            blob_offset: 0,
            length: part.len() as u64,
        });
    }
    db.insert_file_extents(&node.id, &extents).unwrap();
    drop(db);

    let read = async |id: &str, max_bytes| {
        let tp = transport.clone();
        read_node_bytes_limited(&reader, &db_path, &root_key, &channel, tp, id, max_bytes).await
    };

    // Di atas batas: ditolak sebelum satu blok pun diunduh.
    assert_eq!(
        read(&node.id, size - 1).await,
        Err(VfsError::FileTooLarge {
            size,
            limit: size - 1
        })
    );
    assert_eq!(transport.download_call_count(), 0);

    assert_eq!(*read(&node.id, size).await.unwrap(), payload);
    assert_eq!(transport.download_call_count(), 2);
    assert!(read(&empty.id, 10).await.unwrap().is_empty());
    assert!(read(&folder.id, 10).await.is_err());
    assert!(read("tidak-ada", 10).await.is_err());

    // Isi yang tidak lengkap di database tidak boleh tampil sebagai file utuh.
    let db = VaultDb::open(&db_path).unwrap();
    let broken = db
        .create_file_node(None, "rusak.txt", 5, None, &[0; 32], 1)
        .unwrap();
    drop(db);
    assert!(read(&broken.id, 10).await.is_err());

    // Tidak ada plaintext di folder mana pun, termasuk cache.
    let mut dirs = vec![dir.clone()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                assert!(!bytes.windows(64).any(|w| w == &payload[..64]), "{path:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Blok diunduh beberapa sekaligus, tetap berurutan, masing-masing sekali saja,
/// dan menunggu saat Telegram membatasi laju unduhan.
#[tokio::test(start_paused = true)]
async fn downloads_blocks_in_parallel_and_waits_out_flood_limits() {
    const BLOCKS: usize = 6;
    let dir = std::env::temp_dir().join(format!("nusadisk-read-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let transport = Arc::new(MockBlobTransport::new());
    let root_key = RootKey::generate();
    let channel = TelegramChannelInfo {
        channel_id: 42,
        access_hash: 1,
        title: "Vault".to_owned(),
    };

    // File berada di tengah packfile, jadi awalnya tidak sejajar dengan batas blok.
    let pack: Vec<u8> = (0..(BLOCKS - 1) * PLAINTEXT_BLOCK_SIZE + 5000)
        .map(|i| (i / 1000 % 251) as u8)
        .collect();
    let (start, end) = (700, pack.len() - 300);
    let (blob_id, nonce_prefix) = ([3u8; 32], [6u8; 16]);
    let dek = derive_blob_dek(&root_key, &blob_id);
    let ciphertext: Vec<u8> = pack
        .chunks(PLAINTEXT_BLOCK_SIZE)
        .enumerate()
        .flat_map(|(i, part)| {
            let last = i + 1 == BLOCKS;
            encrypt_block(&dek, &blob_id, &nonce_prefix, i as u64, last, part).unwrap()
        })
        .collect();
    let size = (end - start) as u64;
    let mut db = VaultDb::open(&db_path).unwrap();
    let node = db
        .create_file_node(None, "foto.jpg", size, None, &[0; 32], 1)
        .unwrap();
    db.insert_blob(&BlobRecord {
        id: blob_id,
        channel_id: 42,
        message_id: 7,
        nonce_prefix,
        plain_size: pack.len() as u64,
        cipher_size: ciphertext.len() as u64,
        is_packfile: true,
        created_at: 1,
    })
    .unwrap();
    db.insert_file_extents(
        &node.id,
        &[FileExtentRecord {
            node_id: node.id.clone(),
            extent_index: 0,
            blob_id,
            blob_offset: start as u64,
            length: size,
        }],
    )
    .unwrap();
    drop(db);
    transport.seed_blob(42, 7, ciphertext);

    let read = async |cache: &str| {
        let reader = Arc::new(CachedBlockReader::new(dir.join(cache), 16 * 1024 * 1024));
        let started = tokio::time::Instant::now();
        let (tp, id) = (transport.clone(), &node.id);
        let bytes =
            read_node_bytes_limited(&reader, &db_path, &root_key, &channel, tp, id, size).await;
        (bytes, started.elapsed().as_secs())
    };

    // Blok pertama paling lambat: empat blok berjalan bersama selama 3 detik,
    // dua sisanya menyusul 1 detik. Satu per satu butuh 8 detik.
    transport.delay_next_downloads([3, 1, 1, 1, 1, 1].map(Duration::from_secs));
    let (bytes, seconds) = read("a").await;
    assert!(*bytes.unwrap() == pack[start..end]);
    assert_eq!(seconds, 4);
    assert_eq!(transport.download_call_count(), BLOCKS);

    // Batas laju yang singkat ditunggu, hanya blok itu yang diulang.
    transport.reset_download_call_count();
    transport.fail_next_download_with_flood_wait(5);
    let (bytes, seconds) = read("b").await;
    assert!(*bytes.unwrap() == pack[start..end]);
    assert!((5..=7).contains(&seconds), "{seconds}");
    assert_eq!(transport.download_call_count(), BLOCKS + 1);

    // Batas laju yang panjang langsung dilaporkan.
    transport.fail_next_download_with_flood_wait(600);
    let (bytes, seconds) = read("c").await;
    assert!(bytes.unwrap_err().to_string().contains("600s"));
    assert_eq!(seconds, 0);

    let _ = std::fs::remove_dir_all(&dir);
}
