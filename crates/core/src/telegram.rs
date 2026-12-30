//! Integrasi Telegram MTProto (`grammers` 0.12) dan abstraksi
//! [`BlobTransport`] (beserta [`MockBlobTransport`] untuk pengujian offline).
//!
//! Seluruh sesi MTProto disimpan dalam bentuk JSON terenkripsi **Windows DPAPI**
//! (`telegram.session.dpapi`) — tidak pernah plaintext di disk. Log `tracing`
//! tidak pernah mencetak `api_hash`, kode OTP, password 2FA, atau auth key.

mod client;
mod mock;
mod session;
mod upload_pool;

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grammers_mtsender::ConnectionParams;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::security::SecurityError;

pub use client::GrammersTransport;
use client::map_invocation_error;
pub use mock::MockBlobTransport;
use session::DpapiSession;
pub(crate) use upload_pool::extract_flood_wait_secs;
use upload_pool::{
    RawUploadPool, invoke_upload_part_with_retry, is_transient_upload_error, sleep_interruptible,
};
/// Ukuran setiap part upload MTProto (`SaveBigFilePart`, 512 KiB).
pub const TELEGRAM_UPLOAD_PART_SIZE: usize = 512 * 1024;
/// Ambang ukuran ciphertext untuk beralih ke `SaveBigFilePart` (10 MiB).
pub const TELEGRAM_BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
const MTPROTO_MAX_DOWNLOAD_CHUNK: usize = 512 * 1024;
const MTPROTO_BLOCK_BOUNDARY: u64 = 1_048_576;
const MTPROTO_VALID_LIMITS: &[usize] = &[
    4 * 1024,
    8 * 1024,
    16 * 1024,
    32 * 1024,
    64 * 1024,
    128 * 1024,
    256 * 1024,
    512 * 1024,
];
const FILE_MIGRATE_CODE: i32 = 303;

/// Memilih nilai `limit` yang valid untuk `upload.getFile` (`precise: false`):
/// kelipatan 4 KiB yang membagi habis 1 MiB dan tidak melewati batas 1 MiB
/// terhitung dari `offset`.
pub(crate) fn mtproto_download_chunk_limit(offset: u64, remaining: usize) -> usize {
    let max_in_mb = (MTPROTO_BLOCK_BOUNDARY - (offset % MTPROTO_BLOCK_BOUNDARY)) as usize;
    let cap = max_in_mb.min(MTPROTO_MAX_DOWNLOAD_CHUNK);
    if cap < MTPROTO_VALID_LIMITS[0] {
        return MTPROTO_VALID_LIMITS[0];
    }
    let desired = remaining.min(cap);
    if let Some(&chosen) = MTPROTO_VALID_LIMITS
        .iter()
        .find(|&&lim| lim >= desired && lim <= cap)
    {
        return chosen;
    }
    MTPROTO_VALID_LIMITS
        .iter()
        .copied()
        .rev()
        .find(|&lim| lim <= cap)
        .unwrap_or(MTPROTO_VALID_LIMITS[0])
}
const CHANNEL_AVATAR_JPG: &[u8] =
    include_bytes!("../../../assets/brand/nusadisk-channel-avatar.jpg");

/// Membangun parameter koneksi MTProto agar Telegram Active Sessions
/// menampilkan identitas aplikasi **NusaDisk Desktop** (bukan default OS).
pub(crate) fn nusadisk_connection_params() -> ConnectionParams {
    ConnectionParams {
        device_model: "NusaDisk Desktop".to_owned(),
        app_version: format!("NusaDisk {}", env!("CARGO_PKG_VERSION")),
        ..ConnectionParams::default()
    }
}

/// Status koneksi & validitas sesi Telegram MTProto saat ini.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TelegramSessionState {
    #[default]
    Disconnected,
    Connecting,
    Connected {
        user_display: Option<String>,
    },
    SessionRevoked,
}

/// Menghapus file sesi MTProto lokal secara aman (mengabaikan bila sudah tidak ada).
pub fn clear_session_file(session_path: &Path) {
    if let Err(err) = std::fs::remove_file(session_path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        warn!(?err, "failed to remove revoked Telegram session file");
    }
}

/// Mengodekan token biner `auth.loginToken` menjadi URL `tg://login?token=...`
/// berbasis Base64url tanpa padding.
pub fn encode_qr_login_url(token: &[u8]) -> String {
    format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token))
}

/// Informasi ringkas Private Channel Telegram yang dijadikan vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramChannelInfo {
    pub channel_id: i64,
    pub access_hash: i64,
    pub title: String,
}

impl TelegramChannelInfo {
    fn to_peer_ref(&self) -> PeerRef {
        PeerRef {
            id: PeerId::channel_unchecked(self.channel_id),
            auth: PeerAuth::from_hash(self.access_hash),
        }
    }
}

/// Hasil langkah autentikasi Telegram yang dikirim ke UI.
///
/// Implementasi `Debug` meredaksi `login_url` pada varian `QrCodeReady` agar
/// bearer login token tidak pernah muncul di log.
#[derive(Clone, PartialEq, Eq)]
pub enum AuthChallenge {
    QrCodeReady { login_url: String, expires_at: i64 },
    CodeSent { phone: String },
    PasswordRequired { hint: Option<String> },
    Authorized { user_display: String },
}

impl fmt::Debug for AuthChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QrCodeReady { expires_at, .. } => f
                .debug_struct("QrCodeReady")
                .field("login_url", &"[REDACTED]")
                .field("expires_at", expires_at)
                .finish(),
            Self::CodeSent { phone } => f.debug_struct("CodeSent").field("phone", phone).finish(),
            Self::PasswordRequired { hint } => f
                .debug_struct("PasswordRequired")
                .field("hint", hint)
                .finish(),
            Self::Authorized { user_display } => f
                .debug_struct("Authorized")
                .field("user_display", user_display)
                .finish(),
        }
    }
}

/// Hasil satu iterasi polling autentikasi QR code Telegram.
#[derive(Clone, PartialEq, Eq)]
pub enum QrPollOutcome {
    Pending { login_url: String, expires_at: i64 },
    PasswordRequired { hint: Option<String> },
    Authorized { user_display: String },
}

impl fmt::Debug for QrPollOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending { expires_at, .. } => f
                .debug_struct("Pending")
                .field("login_url", &"[REDACTED]")
                .field("expires_at", expires_at)
                .finish(),
            Self::PasswordRequired { hint } => f
                .debug_struct("PasswordRequired")
                .field("hint", hint)
                .finish(),
            Self::Authorized { user_display } => f
                .debug_struct("Authorized")
                .field("user_display", user_display)
                .finish(),
        }
    }
}

/// Referensi pesan dokumen terenkripsi hasil upload ke Private Channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedBlobRef {
    pub channel_id: i64,
    pub message_id: i64,
    pub cipher_size: u64,
}

/// Jumlah maksimum `message_id` per panggilan `channels.deleteMessages` Telegram.
pub const TELEGRAM_DELETE_BATCH_SIZE: usize = 100;

/// Referensi pesan snapshot indeks (`NUSADISK_INDEX_v1`) yang ditemukan di channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMessageRef {
    pub channel_id: i64,
    pub message_id: i64,
    pub caption: String,
    pub size_bytes: u64,
    pub is_pinned: bool,
}

/// Pesan di channel beserta waktu kirimnya menurut server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelMessage {
    pub id: i64,
    pub date: i64,
    pub caption: String,
}

/// Error pada lapisan transport Telegram MTProto.
#[derive(Debug, Error)]
pub enum TelegramError {
    #[error("Telegram client is not connected")]
    NotConnected,
    #[error("invalid Telegram API credentials")]
    InvalidCredentials,
    #[error("Telegram authorization is required")]
    AuthRequired,
    #[error("Telegram 2FA password required")]
    PasswordRequired { hint: Option<String> },
    #[error("invalid Telegram login code")]
    InvalidCode,
    #[error("invalid Telegram 2FA password")]
    InvalidPassword,
    #[error("Telegram channel or message not found")]
    ChannelNotFound,
    #[error("Telegram file reference expired")]
    FileReferenceExpired,
    #[error("Telegram uploaded file parts expired")]
    UploadPartsExpired,
    #[error("Telegram FLOOD_WAIT: wait {seconds}s")]
    FloodWait { seconds: u64 },
    #[error("transfer cancelled or paused")]
    Cancelled,
    #[error("Telegram transport error: {0}")]
    Transport(String),
    #[error("security error: {0}")]
    Security(#[from] SecurityError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Sumber ciphertext acak-akses (seekable O(1)) per part `512 KiB` agar
/// upload besar dapat melewati part yang sudah terunggah tanpa membaca disk
/// atau mengenkripsi ulang blok sebelumnya.
pub trait CiphertextPartSource: Send {
    fn read_part(&mut self, part_index: i32, part_size: usize) -> std::io::Result<Vec<u8>>;
}

/// Konteks resume part-level untuk `upload_encrypted_stream`.
pub struct StreamUploadResume {
    pub file_id: i64,
    pub completed_parts: HashSet<i32>,
    pub on_part_uploaded: Arc<dyn Fn(i32, u64) + Send + Sync>,
}

/// Menghitung panjang byte eksak dari satu part upload `part_idx` untuk blob
/// berukuran `total_cipher_size`.
pub(crate) fn upload_part_byte_len(part_idx: i32, total_cipher_size: u64) -> u64 {
    if part_idx < 0 {
        return 0;
    }
    let part_size = TELEGRAM_UPLOAD_PART_SIZE as u64;
    let start = (part_idx as u64).saturating_mul(part_size);
    if start >= total_cipher_size {
        return 0;
    }
    (total_cipher_size - start).min(part_size)
}

/// Abstraksi transport blob terenkripsi agar pipeline `storage` dapat diuji
/// secara deterministik dengan [`MockBlobTransport`] maupun berjalan langsung
/// di atas MTProto ([`GrammersTransport`]).
pub trait BlobTransport: Send + Sync {
    fn upload_encrypted_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>>;

    /// Mengunggah blob terenkripsi secara streaming (hemat RAM), mendukung
    /// resume part-level O(1), progress callback live, pembatalan/jeda, dan
    /// retry per part pada file besar.
    #[allow(clippy::too_many_arguments)]
    fn upload_encrypted_stream<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        total_cipher_size: u64,
        mut part_source: Box<dyn CiphertextPartSource>,
        _resume: Option<StreamUploadResume>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }
            let total_parts = i32::try_from(
                total_cipher_size
                    .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
                    .max(1),
            )
            .map_err(|_| TelegramError::Transport("too many upload parts".to_owned()))?;
            let mut buf = Vec::with_capacity(usize::try_from(total_cipher_size).unwrap_or(0));
            for part_idx in 0..total_parts {
                if should_abort() {
                    return Err(TelegramError::Cancelled);
                }
                let chunk = part_source.read_part(part_idx, TELEGRAM_UPLOAD_PART_SIZE)?;
                buf.extend_from_slice(&chunk);
            }
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }
            let res = self.upload_encrypted_blob(channel, filename, &buf).await?;
            on_progress(res.cipher_size);
            Ok(res)
        })
    }

    fn download_ciphertext_block<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>>;

    fn upload_and_pin_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>>;

    /// Mengunggah dokumen snapshot indeks ke Private Channel tanpa langsung mem-pin.
    fn upload_snapshot_document<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>>;

    /// Mem-pin satu pesan di Private Channel dan mengembalikan error (termasuk `FloodWait`)
    /// agar caller dapat menjadwalkan retry otomatis.
    fn pin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>>;

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>;

    fn download_full_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>>;

    /// Menghapus sekumpulan pesan di Private Channel per batch (`TELEGRAM_DELETE_BATCH_SIZE`).
    fn delete_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<usize, TelegramError>> + Send + 'a>>;

    /// Melepas pin satu pesan di Private Channel (idempotent bila sudah tidak di-pin).
    fn unpin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>>;

    /// Mengembalikan seluruh pesan snapshot indeks (`caption_prefix`) baik yang
    /// sedang di-pin maupun dari riwayat channel, diurutkan terbaru ke terlama.
    fn list_snapshot_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SnapshotMessageRef>, TelegramError>> + Send + 'a>>;

    /// Semua pesan bernomor lebih besar dari `after`, dari yang terlama.
    fn list_messages_after<'a>(
        &'a self,
        _channel: &'a TelegramChannelInfo,
        _after: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelMessage>, TelegramError>> + Send + 'a>> {
        Box::pin(async { Err(TelegramError::NotConnected) })
    }

    /// Nomor pesan di `message_ids` yang masih ada di channel.
    fn existing_messages<'a>(
        &'a self,
        _channel: &'a TelegramChannelInfo,
        _message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<HashSet<i64>, TelegramError>> + Send + 'a>> {
        Box::pin(async { Err(TelegramError::NotConnected) })
    }

    /// Waktu Unix menurut server Telegram.
    fn server_time<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<i64, TelegramError>> + Send + 'a>> {
        Box::pin(async { Err(TelegramError::NotConnected) })
    }
}

#[cfg(test)]
#[path = "tests/telegram.rs"]
mod tests;
