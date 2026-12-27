//! Server HTTP lokal yang menyajikan satu file vault ke proses `ffmpeg` milik
//! aplikasi, lengkap dengan `Range` agar bisa melompat. Hanya mendengarkan di
//! `127.0.0.1`, hanya menjawab alamat rahasia, dan berhenti bersama [`MediaStream`].
//! Di Linux hanya melayani proses milik akun yang sama.

use std::convert::Infallible;
use std::future::Future;
use std::net::Ipv4Addr;
#[cfg(target_os = "linux")]
use std::net::SocketAddr;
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
                Ok((tcp, _peer)) = listener.accept() => {
                    #[cfg(target_os = "linux")]
                    if !is_same_user(_peer, addr) {
                        tracing::warn!("refused a media connection from another account");
                        continue;
                    }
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

/// Alamat rahasianya terlihat di baris perintah `ffmpeg`, yang di Linux bisa dibaca
/// akun lain di mesin yang sama, jadi pemilik koneksinya ikut diperiksa.
#[cfg(target_os = "linux")]
fn is_same_user(peer: SocketAddr, server: SocketAddr) -> bool {
    std::fs::read_to_string("/proc/net/tcp").is_ok_and(|table| {
        socket_owner(&table, peer, server) == Some(rustix::process::getuid().as_raw())
    })
}

/// UID pemilik socket `local` yang tersambung ke `remote`, dari isi `/proc/net/tcp`.
#[cfg(target_os = "linux")]
fn socket_owner(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u32> {
    // Kernel mencetak alamatnya sebagai angka menurut urutan byte mesin.
    let hex = |addr: SocketAddr| match addr {
        SocketAddr::V4(v4) => Some(format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(v4.ip().octets()),
            v4.port()
        )),
        SocketAddr::V6(_) => None,
    };
    let (local, remote) = (hex(local)?, hex(remote)?);
    table.lines().find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        (fields.next()? == local && fields.next()? == remote)
            .then(|| fields.nth(4)?.parse().ok())
            .flatten()
    })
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
#[path = "tests/media_server.rs"]
mod tests;
