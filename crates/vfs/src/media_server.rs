//! Server HTTP lokal yang menyajikan satu file vault ke proses `ffmpeg` milik
//! aplikasi, lengkap dengan `Range` agar bisa melompat. Hanya mendengarkan di
//! `127.0.0.1`, hanya menjawab alamat rahasia, dan berhenti bersama [`MediaStream`].

use std::convert::Infallible;
use std::future::Future;
use std::net::Ipv4Addr;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, StreamBody};
use hyper::body::Frame;
use hyper::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, HeaderValue, RANGE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use nusadisk_core::VaultReadHandle;
use nusadisk_core::crypto::RootKey;
use nusadisk_core::telegram::{BlobTransport, TelegramChannelInfo};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use zeroize::Zeroizing;

use crate::read_file::{PARALLEL_BLOCKS, Piece, StoredFile, io_error};
use crate::{CachedBlockReader, VfsError};

/// Kunci, channel, dan transport vault saat ini; `None` saat vault terkunci.
type Session = Option<(Arc<RootKey>, TelegramChannelInfo, Arc<dyn BlobTransport>)>;
type Body = UnsyncBoxBody<Bytes, VfsError>;

/// Satu file yang sedang disajikan. Membuangnya menghentikan server beserta
/// seluruh koneksi dan unduhannya.
pub struct MediaStream {
    url: String,
    error: Arc<Mutex<Option<String>>>,
    _alive: watch::Sender<()>,
}

impl MediaStream {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Kegagalan membaca terakhir; `ffmpeg` hanya melihatnya sebagai koneksi putus.
    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok()?.take()
    }
}

/// Menyajikan file `node_id` di runtime engine dengan sesi vault yang aktif.
pub fn open_media_stream(
    handle: &VaultReadHandle,
    reader: Arc<CachedBlockReader>,
    node_id: String,
) -> impl Future<Output = Result<MediaStream, VfsError>> + use<> {
    let vault = handle.clone();
    let started = handle.rt_handle().spawn(async move {
        let db_path = vault.db_path().to_owned();
        let session = move || {
            let session = vault.session()?;
            let transport: Arc<dyn BlobTransport> = session.transport;
            Some((session.root_key, session.channel?, transport))
        };
        serve(session, reader, &db_path, &node_id).await
    });
    async move { started.await.unwrap_or(Err(VfsError::VaultNotReady)) }
}

async fn serve(
    session: impl Fn() -> Session + Send + Sync + 'static,
    reader: Arc<CachedBlockReader>,
    db_path: &Path,
    node_id: &str,
) -> Result<MediaStream, VfsError> {
    let file = StoredFile::load(db_path, node_id)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(io_error)?;
    let mut token = [0u8; 32];
    rand::fill(&mut token);
    // ponytail: alamat ini terlihat di baris perintah ffmpeg, yang di Linux bisa dibaca
    // pengguna lain di mesin yang sama; pakai Unix socket bila itu jadi masalah.
    let path = format!("/{}", blake3::Hash::from_bytes(token).to_hex());
    let addr = listener.local_addr().map_err(io_error)?;
    let error = Arc::new(Mutex::new(None));
    let (alive, mut stopped) = watch::channel(());
    let stream = MediaStream {
        url: format!("http://{addr}{path}"),
        error: error.clone(),
        _alive: alive,
    };
    let media = Arc::new(Media {
        file,
        reader,
        session: Box::new(session),
        path: blake3::hash(path.as_bytes()),
        error,
        stopped: stopped.clone(),
        turns: Default::default(),
    });
    tokio::spawn(async move {
        // Ikut terbuang saat berhenti, sehingga semua koneksi terputus.
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                _ = stopped.changed() => break,
                Ok((tcp, _)) = listener.accept() => {
                    let media = media.clone();
                    let service = service_fn(move |request| {
                        let response = media.clone().respond(&request);
                        async move { Ok::<_, Infallible>(response) }
                    });
                    let http = http1::Builder::new();
                    connections.spawn(http.serve_connection(TokioIo::new(tcp), service));
                }
                Some(_) = connections.join_next() => {}
            }
        }
    });
    Ok(stream)
}

struct Media {
    file: StoredFile,
    reader: Arc<CachedBlockReader>,
    session: Box<dyn Fn() -> Session + Send + Sync>,
    /// Hash alamat rahasia, agar perbandingannya berwaktu tetap.
    path: blake3::Hash,
    error: Arc<Mutex<Option<String>>>,
    stopped: watch::Receiver<()>,
    /// Pembaca kedua untuk blok yang sama menunggu, lalu mengambilnya dari cache.
    turns: [tokio::sync::Mutex<()>; 16],
}

impl Media {
    fn respond<T>(self: Arc<Self>, request: &Request<T>) -> Response<Body> {
        let empty = |status| {
            let mut response = Response::new(Empty::new().map_err(|e| match e {}).boxed_unsync());
            *response.status_mut() = status;
            response
        };
        if request.method() != Method::GET
            || blake3::hash(request.uri().path().as_bytes()) != self.path
        {
            return empty(StatusCode::NOT_FOUND);
        }
        let size = self.file.size;
        let asked = requested_range(request.headers(), size);
        let range = asked.clone().unwrap_or(0..size);
        if range.is_empty() && asked.is_some() {
            return empty(StatusCode::RANGE_NOT_SATISFIABLE);
        }

        // Pembaca sering menutup koneksi setelah potongan pertama, jadi potongan
        // berikutnya baru diunduh bersamaan setelah yang pertama terkirim.
        let mut first = self.file.pieces(range.clone());
        let rest = first.split_off(first.len().min(1));
        let read = move |piece| self.clone().read(piece);
        let body = stream::iter(first)
            .then(read.clone())
            .chain(stream::iter(rest).map(read).buffered(PARALLEL_BLOCKS))
            .map_ok(|bytes| Frame::data(Bytes::copy_from_slice(&bytes)));
        let mut response = Response::new(StreamBody::new(body).boxed_unsync());
        let headers = response.headers_mut();
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(CONTENT_LENGTH, (range.end - range.start).into());
        if asked.is_some() {
            let sent = format!("bytes {}-{}/{size}", range.start, range.end - 1);
            if let Ok(sent) = HeaderValue::from_str(&sent) {
                headers.insert(CONTENT_RANGE, sent);
            }
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        }
        response
    }

    /// Berjalan sebagai task sendiri: koneksi yang tersendat karena pemutarnya dijeda
    /// tidak boleh menahan giliran blok yang ditunggu koneksi lain.
    async fn read(self: Arc<Self>, piece: Piece) -> Result<Zeroizing<Vec<u8>>, VfsError> {
        let media = self.clone();
        let mut stopped = self.stopped.clone();
        let read = tokio::spawn(async move {
            tokio::select! {
                _ = stopped.changed() => Err(VfsError::VaultNotReady),
                read = media.read_block(piece) => read,
            }
        });
        let result = read.await.unwrap_or(Err(VfsError::VaultNotReady));
        if let (Err(err), Ok(mut error)) = (&result, self.error.lock()) {
            *error = Some(err.to_string());
        }
        result
    }

    async fn read_block(&self, piece: Piece) -> Result<Zeroizing<Vec<u8>>, VfsError> {
        let turn = self.file.block_index(piece) as usize % self.turns.len();
        let _turn = self.turns[turn].lock().await;
        let (key, channel, transport) = (self.session)().ok_or(VfsError::VaultNotReady)?;
        self.file
            .read_piece(&self.reader, &transport, &key, &channel, piece)
            .await
    }
}

/// `None` bila tidak ada `Range` yang dikenali; kosong bila di luar isi file.
fn requested_range(headers: &HeaderMap, size: u64) -> Option<Range<u64>> {
    let (start, end) = headers
        .get(RANGE)?
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end = match end {
        "" => size,
        end => end.parse::<u64>().ok()?.saturating_add(1).min(size),
    };
    Some(start..end)
}

#[cfg(test)]
mod tests {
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
                    encrypt_block(&dek, &blob_id, &nonce_prefix, i as u64, i + 1 == blocks, p)
                        .unwrap()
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
}
