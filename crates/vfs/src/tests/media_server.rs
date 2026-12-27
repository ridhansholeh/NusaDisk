use super::*;
use nusadisk_core::crypto::{PLAINTEXT_BLOCK_SIZE, derive_blob_dek, encrypt_block};
use nusadisk_core::db::{BlobRecord, FileExtentRecord, VaultDb};
use nusadisk_core::telegram::MockBlobTransport;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

/// `(baris status dan header, isi)` untuk satu permintaan.
async fn request(addr: &str, line: &str, range: Option<&str>) -> (String, Vec<u8>) {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    let range = range.map_or(String::new(), |r| format!("Range: bytes={r}\r\n"));
    let head = format!("{line} HTTP/1.1\r\nHost: {addr}\r\n{range}Connection: close\r\n\r\n");
    tcp.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = tcp.read_to_end(&mut answer).await;
    let split = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let body = answer.split_off(split + 4);
    (String::from_utf8(answer).unwrap().to_lowercase(), body)
}

#[tokio::test]
async fn serves_ranges_of_one_file_until_dropped_or_locked() {
    const BLOCK: usize = PLAINTEXT_BLOCK_SIZE;
    let dir = std::env::temp_dir().join(format!("nusadisk-media-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let transport = Arc::new(MockBlobTransport::new());
    let root_key = Arc::new(RootKey::generate());
    let channel = TelegramChannelInfo {
        channel_id: 42,
        access_hash: 1,
        title: "Vault".to_owned(),
    };

    // Dua extent dari dua blob: 1 blok + 700 byte, lalu 5000 byte.
    let payload: Vec<u8> = (0..BLOCK + 5700).map(|i| (i * 13 % 251) as u8).collect();
    let size = payload.len();
    let mut db = VaultDb::open(&db_path).unwrap();
    let node = db
        .create_file_node(None, "film.mp4", size as u64, None, &[0; 32], 1)
        .unwrap();
    let mut extents = Vec::new();
    for (index, part) in [&payload[..BLOCK + 700], &payload[BLOCK + 700..]]
        .into_iter()
        .enumerate()
    {
        let (blob_id, nonce_prefix) = ([index as u8 + 1; 32], [6u8; 16]);
        let dek = derive_blob_dek(&root_key, &blob_id);
        let blocks = part.len().div_ceil(BLOCK);
        let ct: Vec<u8> = (part.chunks(BLOCK).enumerate())
            .flat_map(|(i, p)| {
                encrypt_block(&dek, &blob_id, &nonce_prefix, i as u64, i + 1 == blocks, p).unwrap()
            })
            .collect();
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

    let locked = Arc::new(AtomicBool::new(false));
    let start = async |cache: &str| {
        let reader = Arc::new(CachedBlockReader::new(dir.join(cache), 16 << 20));
        let (key, ch, tp, locked) = (
            root_key.clone(),
            channel.clone(),
            transport.clone(),
            locked.clone(),
        );
        let session = move || {
            let tp: Arc<dyn BlobTransport> = tp.clone();
            (!locked.load(Ordering::Relaxed)).then(|| (key.clone(), ch.clone(), tp))
        };
        serve(session, reader, &db_path, &node.id).await.unwrap()
    };
    let media = start("a").await;
    let (addr, token) = media.url()["http://".len()..].split_once('/').unwrap();
    assert!(addr.starts_with("127.0.0.1:"));
    assert_eq!(token.len(), 64);
    let get = format!("GET /{token}");

    // Dua pembaca bersamaan (gambar dan suara) tidak mengunduh blok dua kali.
    let (a, b) = tokio::join!(request(addr, &get, None), request(addr, &get, None));
    for (head, body) in [a, b] {
        assert!(head.starts_with("http/1.1 200"), "{head}");
        assert!(head.contains("accept-ranges: bytes"), "{head}");
        assert!(head.contains(&format!("content-length: {size}")), "{head}");
        assert!(body == payload);
    }
    assert_eq!(transport.download_call_count(), 3);

    for (range, expected) in [
        ("0-0".to_owned(), 0..1),
        (
            format!("{}-{}", BLOCK - 5, BLOCK + 704),
            BLOCK - 5..BLOCK + 705,
        ),
        (format!("{}-", size - 9), size - 9..size),
        (format!("5-{}", size * 9), 5..size),
    ] {
        let (head, body) = request(addr, &get, Some(&range)).await;
        assert!(head.starts_with("http/1.1 206"), "{range}: {head}");
        let (start, end) = (expected.start, expected.end - 1);
        let sent = format!("content-range: bytes {start}-{end}/{size}");
        assert!(head.contains(&sent), "{range}: {head}");
        assert!(body == payload[expected], "{range}");
    }
    let (head, body) = request(addr, &get, Some(&format!("{size}-"))).await;
    assert!(head.starts_with("http/1.1 416"), "{head}");
    assert!(body.is_empty());

    for line in [
        "GET /",
        "GET /0000",
        &format!("{get}0"),
        &format!("POST /{token}"),
    ] {
        let (head, body) = request(addr, line, None).await;
        assert!(head.starts_with("http/1.1 404"), "{line}: {head}");
        assert!(body.is_empty());
    }
    assert_eq!(media.take_error(), None);

    // Kegagalan unduh memutus koneksi, tidak berpura-pura selesai.
    let failing = start("b").await;
    let (addr_b, token_b) = failing.url()["http://".len()..].split_once('/').unwrap();
    transport.fail_next_download_with_flood_wait(600);
    let (_, body) = request(addr_b, &format!("GET /{token_b}"), None).await;
    assert!(body.len() < size);
    assert!(failing.take_error().unwrap().contains("600s"));
    assert_eq!(failing.take_error(), None);

    // Vault terkunci: isi yang sudah di-cache pun tidak keluar lagi.
    locked.store(true, Ordering::Relaxed);
    let (_, body) = request(addr, &get, None).await;
    assert!(body.is_empty());
    locked.store(false, Ordering::Relaxed);

    // Ditutup: port tidak menjawab lagi.
    let addr = addr.to_owned();
    drop(media);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(TcpStream::connect(&addr).await.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Contoh isi `/proc/net/tcp`: baris server (akun 1000) dan dua klien.
#[cfg(target_os = "linux")]
#[test]
fn connections_are_traced_to_the_account_that_opened_them() {
    let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11 1 0 100 0 0 10 0
   1: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 12 1 0 20 4 30 10 -1
   2: 0100007F:C350 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1001        0 13 1 0 20 4 30 10 -1
   3: 0100007F:C351 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 14 1 0 20 4 30 10 -1
";
    let addr = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    assert_eq!(socket_owner(table, addr(50000), addr(8080)), Some(1001));
    assert_eq!(socket_owner(table, addr(50001), addr(8080)), Some(1000));
    assert_eq!(socket_owner(table, addr(50002), addr(8080)), None);
}
