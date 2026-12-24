//! Integrasi Telegram MTProto (`grammers` 0.12) dan abstraksi
//! [`BlobTransport`] (beserta [`MockBlobTransport`] untuk pengujian offline).
//!
//! Seluruh sesi MTProto disimpan dalam bentuk JSON terenkripsi **Windows DPAPI**
//! (`telegram.session.dpapi`) — tidak pernah plaintext di disk. Log `tracing`
//! tidak pernah mencetak `api_hash`, kode OTP, password 2FA, atau auth key.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grammers_client::Client;
use grammers_client::client::{LoginToken, PasswordToken, SignInError};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_mtproto::{mtp, transport as mtp_transport};
use grammers_mtsender::{ConnectionParams, InvocationError, Sender, SenderPool, ServerAddr};
use grammers_session::types::{
    DcOption, PeerAuth, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture as SessionBoxFuture, Session, SessionData};
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::security::{SecurityError, protect_secret, unprotect_secret};
use crate::vault::{DEFAULT_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS, MIN_UPLOAD_CONNECTIONS};

const SESSION_DPAPI_ENTROPY: &[u8] = b"nusadisk-telegram-session-v1";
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
}

#[derive(Serialize, Deserialize)]
struct SerializableSession {
    home_dc: i32,
    dc_options: HashMap<i32, DcOption>,
    peer_infos: HashMap<PeerId, PeerInfo>,
    updates_state: UpdatesState,
}

impl Default for SerializableSession {
    fn default() -> Self {
        let data = SessionData::default();
        Self {
            home_dc: data.home_dc,
            dc_options: data.dc_options,
            peer_infos: data.peer_infos,
            updates_state: data.updates_state,
        }
    }
}

#[derive(Debug)]
struct DpapiSessionError(String);

impl fmt::Display for DpapiSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DpapiSessionError {}

/// Implementasi `grammers_session::Session` in-memory yang dapat diekspor &
/// dipulihkan dalam bentuk terenkripsi Windows DPAPI.
struct DpapiSession(Mutex<SerializableSession>);

impl DpapiSession {
    fn new_empty() -> Self {
        Self(Mutex::new(SerializableSession::default()))
    }

    fn load_or_default(path: &Path) -> Result<Self, TelegramError> {
        if !path.exists() {
            return Ok(Self(Mutex::new(SerializableSession::default())));
        }
        let encrypted = std::fs::read(path)?;
        let plaintext = unprotect_secret(&encrypted, Some(SESSION_DPAPI_ENTROPY))?;
        let parsed: SerializableSession = serde_json::from_slice(plaintext.as_slice())
            .map_err(|err| TelegramError::Transport(format!("corrupt session data: {err}")))?;
        Ok(Self(Mutex::new(parsed)))
    }

    fn save_dpapi(&self, path: &Path) -> Result<(), TelegramError> {
        let json = {
            let guard = self
                .0
                .lock()
                .map_err(|_| TelegramError::Transport("session mutex poisoned".to_owned()))?;
            Zeroizing::new(
                serde_json::to_vec(&*guard)
                    .map_err(|err| TelegramError::Transport(err.to_string()))?,
            )
        };
        let encrypted = protect_secret(json.as_slice(), Some(SESSION_DPAPI_ENTROPY))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = path.with_extension("dpapi.tmp");
        std::fs::write(&tmp_path, encrypted)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    fn lock_state(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, SerializableSession>, DpapiSessionError> {
        self.0
            .lock()
            .map_err(|_| DpapiSessionError("session lock poisoned".to_owned()))
    }
}

impl Session for DpapiSession {
    type Error = DpapiSessionError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        Ok(self.lock_state()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.lock_state()?.home_dc = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        Ok(self.lock_state()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.lock_state()?
                .dc_options
                .insert(dc_option.id, dc_option);
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> SessionBoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move { Ok(self.lock_state()?.peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut state = self.lock_state()?;
            state
                .peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            Ok(())
        })
    }

    fn updates_state(&self) -> SessionBoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move { Ok(self.lock_state()?.updates_state.clone()) })
    }

    fn set_update_state(
        &self,
        update: UpdateState,
    ) -> SessionBoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut state = self.lock_state()?;
            match update {
                UpdateState::All(all) => state.updates_state = all,
                UpdateState::Primary { pts, date, seq } => {
                    state.updates_state.pts = pts;
                    state.updates_state.date = date;
                    state.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => {
                    state.updates_state.qts = qts;
                }
                UpdateState::Channel { id, pts } => {
                    if let Some(ch) = state.updates_state.channels.iter_mut().find(|c| c.id == id) {
                        ch.pts = pts;
                    } else {
                        state
                            .updates_state
                            .channels
                            .push(grammers_session::types::ChannelState { id, pts });
                    }
                }
            }
            Ok(())
        })
    }
}

struct SlicePartSource {
    data: Vec<u8>,
}

impl CiphertextPartSource for SlicePartSource {
    fn read_part(&mut self, part_index: i32, part_size: usize) -> std::io::Result<Vec<u8>> {
        if part_index < 0 || part_size == 0 {
            return Ok(Vec::new());
        }
        let start = (part_index as usize).saturating_mul(part_size);
        if start >= self.data.len() {
            return Ok(Vec::new());
        }
        let end = start.saturating_add(part_size).min(self.data.len());
        Ok(self.data[start..end].to_vec())
    }
}

type RawUploadSender = Sender<mtp_transport::Abridged, mtp::Encrypted>;
const RAW_UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

struct UploadSlot {
    sender: Option<RawUploadSender>,
    last_used: Instant,
}

/// Pool koneksi TCP MTProto khusus upload (`SaveBigFilePart` / `SaveFilePart`)
/// dengan `compression_threshold(None)` agar ciphertext entropi penuh tidak
/// dibebani kompresi Gzip level 9 yang sia-sia.
struct RawUploadPool {
    api_id: i32,
    session: Arc<DpapiSession>,
    desired_connections: AtomicUsize,
    slots: Vec<Arc<AsyncMutex<UploadSlot>>>,
    next_slot: AtomicUsize,
}

impl RawUploadPool {
    fn new(api_id: i32, session: Arc<DpapiSession>, initial_connections: usize) -> Self {
        let clamped = initial_connections.clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS);
        let slots = (0..MAX_UPLOAD_CONNECTIONS)
            .map(|_| {
                Arc::new(AsyncMutex::new(UploadSlot {
                    sender: None,
                    last_used: Instant::now(),
                }))
            })
            .collect();
        Self {
            api_id,
            session,
            desired_connections: AtomicUsize::new(clamped),
            slots,
            next_slot: AtomicUsize::new(0),
        }
    }

    fn set_connections(&self, count: usize) {
        let clamped = count.clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS);
        self.desired_connections.store(clamped, Ordering::Release);
    }

    fn connection_count(&self) -> usize {
        self.desired_connections
            .load(Ordering::Acquire)
            .clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS)
    }

    fn home_dc_endpoint(&self) -> Option<(SocketAddr, [u8; 256])> {
        let state = self.session.lock_state().ok()?;
        let dc = state.dc_options.get(&state.home_dc)?;
        if dc.ipv4.port() == 0 {
            return None;
        }
        let auth_key = dc.auth_key?;
        Some((SocketAddr::V4(dc.ipv4), auth_key))
    }

    async fn connect_sender(&self) -> Result<RawUploadSender, InvocationError> {
        let (address, auth_key) = self.home_dc_endpoint().ok_or(InvocationError::Dropped(
            "missing home DC auth key for raw upload",
        ))?;
        let mtp = mtp::Encrypted::build()
            .compression_threshold(None)
            .finish(auth_key);
        let mut sender = Sender::connect(
            mtp_transport::Abridged::new(),
            mtp,
            ServerAddr::Tcp { address },
        )
        .await
        .map_err(InvocationError::Io)?;
        let params = nusadisk_connection_params();
        let init = tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id: self.api_id,
                device_model: params.device_model,
                system_version: params.system_version,
                app_version: params.app_version,
                system_lang_code: params.system_lang_code,
                lang_pack: String::new(),
                lang_code: params.lang_code,
                proxy: None,
                params: None,
                query: tl::functions::help::GetConfig {},
            },
        };
        let _ = sender.invoke(&init).await?;
        Ok(sender)
    }

    async fn acquire_slot(&self) -> tokio::sync::OwnedMutexGuard<UploadSlot> {
        let active = self.connection_count();
        let start = self.next_slot.fetch_add(1, Ordering::Relaxed) % active;
        for offset in 0..active {
            let idx = (start + offset) % active;
            if let Ok(guard) = Arc::clone(&self.slots[idx]).try_lock_owned() {
                return guard;
            }
        }
        Arc::clone(&self.slots[start]).lock_owned().await
    }

    async fn invoke_part<R: tl::RemoteCall>(&self, req: &R) -> Result<R::Return, InvocationError> {
        let mut slot = self.acquire_slot().await;
        if slot.sender.is_some()
            && slot.last_used.elapsed() >= RAW_UPLOAD_IDLE_TIMEOUT
            && let Some(mut old) = slot.sender.take()
        {
            let _ = old.disconnect().await;
        }
        if slot.sender.is_none() {
            let fresh = self.connect_sender().await?;
            slot.sender = Some(fresh);
        }
        let res = slot
            .sender
            .as_mut()
            .expect("upload sender initialized")
            .invoke(req)
            .await;
        match res {
            Ok(val) => {
                slot.last_used = Instant::now();
                Ok(val)
            }
            Err(err) => {
                if !matches!(err, InvocationError::Rpc(_))
                    && let Some(mut dead) = slot.sender.take()
                {
                    let _ = dead.disconnect().await;
                }
                Err(err)
            }
        }
    }

    async fn shutdown(&self) {
        for slot in &self.slots {
            let mut guard = slot.lock().await;
            if let Some(mut sender) = guard.sender.take() {
                let _ = sender.disconnect().await;
            }
        }
    }
}

async fn sleep_interruptible(seconds: u64, abort_cb: &Arc<dyn Fn() -> bool + Send + Sync>) -> bool {
    let total_ms = seconds.saturating_mul(1000);
    let mut waited_ms = 0u64;
    while waited_ms < total_ms {
        if abort_cb() {
            return false;
        }
        let step = (total_ms - waited_ms).min(250);
        tokio::time::sleep(Duration::from_millis(step)).await;
        waited_ms = waited_ms.saturating_add(step);
    }
    !abort_cb()
}

/// Mengenali seluruh varian RPC error flood/slowmode Telegram (termasuk
/// `FLOOD_PREMIUM_WAIT` kode 420 yang sering muncul pada upload paralel).
pub(crate) fn extract_flood_wait_secs(rpc: &grammers_mtsender::RpcError) -> Option<u64> {
    if rpc.name == "FLOOD_WAIT"
        || rpc.name == "FLOOD_PREMIUM_WAIT"
        || rpc.name == "SLOWMODE_WAIT"
        || rpc.name.starts_with("FLOOD_WAIT")
        || (rpc.code == 420 && rpc.name.contains("FLOOD"))
    {
        Some(u64::from(rpc.value.unwrap_or(1)).max(1))
    } else {
        None
    }
}

async fn invoke_upload_part_with_retry<R, F>(
    upload_pool: &RawUploadPool,
    client: &Client,
    make_req: F,
    part_idx: i32,
    abort_cb: &Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<(), TelegramError>
where
    R: tl::RemoteCall<Return = bool>,
    F: Fn() -> R,
{
    const PART_RETRY_BACKOFF_MS: [u64; 3] = [500, 1500, 3000];
    const MAX_FLOOD_RETRIES: usize = 12;
    let mut attempt = 0usize;
    let mut flood_retries = 0usize;
    let mut last_err;

    loop {
        if abort_cb() {
            return Err(TelegramError::Cancelled);
        }
        let req = make_req();
        let use_raw_pool =
            upload_pool.home_dc_endpoint().is_some() && attempt < PART_RETRY_BACKOFF_MS.len();
        let outcome = if use_raw_pool {
            upload_pool.invoke_part(&req).await
        } else {
            client.invoke(&req).await
        };
        match outcome {
            Ok(true) => return Ok(()),
            Ok(false) => {
                last_err = Some(TelegramError::Transport(
                    "server rejected uploaded file part".to_owned(),
                ));
            }
            Err(InvocationError::Rpc(ref rpc)) => {
                if let Some(wait) = extract_flood_wait_secs(rpc) {
                    if wait > 30 || flood_retries >= MAX_FLOOD_RETRIES {
                        return Err(TelegramError::FloodWait { seconds: wait });
                    }
                    flood_retries += 1;
                    warn!(
                        part = part_idx,
                        rpc = %rpc.name,
                        wait,
                        flood_retries,
                        "upload part hit flood wait; sleeping"
                    );
                    if !sleep_interruptible(wait.saturating_add(1), abort_cb).await {
                        return Err(TelegramError::Cancelled);
                    }
                    continue;
                }
                let mapped = map_invocation_error(InvocationError::Rpc(rpc.clone()));
                let retryable = is_transient_upload_error(&mapped.to_string());
                last_err = Some(mapped);
                if !retryable {
                    break;
                }
            }
            Err(err) => {
                let mapped = map_invocation_error(err);
                let retryable = is_transient_upload_error(&mapped.to_string());
                last_err = Some(mapped);
                if !retryable {
                    break;
                }
            }
        }
        if let Some(&backoff_ms) = PART_RETRY_BACKOFF_MS.get(attempt) {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        } else {
            break;
        }
    }

    Err(last_err
        .unwrap_or_else(|| TelegramError::Transport(format!("upload part {part_idx} failed"))))
}

#[derive(Clone)]
struct CachedDocumentLocation {
    dc_id: i32,
    location: tl::types::InputDocumentFileLocation,
}

/// Transport MTProto produksi berbasis `grammers` 0.12.
pub struct GrammersTransport {
    client: Client,
    session: Arc<DpapiSession>,
    session_path: PathBuf,
    upload_pool: Arc<RawUploadPool>,
    runner_task: AsyncMutex<Option<JoinHandle<()>>>,
    login_token: AsyncMutex<Option<LoginToken>>,
    password_token: AsyncMutex<Option<PasswordToken>>,
    location_cache: AsyncMutex<HashMap<(i64, i64), CachedDocumentLocation>>,
}

impl GrammersTransport {
    /// Menghubungkan client MTProto dan memuat sesi DPAPI bila sudah ada.
    pub fn connect(api_id: i32, session_path: PathBuf) -> Result<Self, TelegramError> {
        let session = DpapiSession::load_or_default(&session_path)?;
        Self::connect_with_session(api_id, session_path, session)
    }

    /// Menghubungkan client MTProto dengan sesi kosong baru (tanpa memakai ulang
    /// auth key lama) untuk alur login QR / Nomor HP baru.
    pub fn connect_fresh(api_id: i32, session_path: PathBuf) -> Result<Self, TelegramError> {
        Self::connect_with_session(api_id, session_path, DpapiSession::new_empty())
    }

    fn connect_with_session(
        api_id: i32,
        session_path: PathBuf,
        session: DpapiSession,
    ) -> Result<Self, TelegramError> {
        if api_id <= 0 {
            return Err(TelegramError::InvalidCredentials);
        }
        let session = Arc::new(session);
        let pool = SenderPool::with_configuration(
            Arc::clone(&session),
            api_id,
            nusadisk_connection_params(),
        );
        let client = Client::new(pool.handle);
        let upload_pool = Arc::new(RawUploadPool::new(
            api_id,
            Arc::clone(&session),
            DEFAULT_UPLOAD_CONNECTIONS,
        ));
        let runner = pool.runner;
        let runner_task = tokio::spawn(async move {
            runner.run().await;
        });

        Ok(Self {
            client,
            session,
            session_path,
            upload_pool,
            runner_task: AsyncMutex::new(Some(runner_task)),
            login_token: AsyncMutex::new(None),
            password_token: AsyncMutex::new(None),
            location_cache: AsyncMutex::new(HashMap::new()),
        })
    }

    /// Mengatur jumlah koneksi TCP paralel pada pool upload zero-Gzip.
    pub fn set_upload_connections(&self, count: usize) {
        self.upload_pool.set_connections(count);
    }

    /// Menyimpan state sesi terbaru terenkripsi DPAPI ke disk.
    pub fn persist_session(&self) -> Result<(), TelegramError> {
        self.session.save_dpapi(&self.session_path)
    }

    /// Memeriksa apakah sesi saat ini sudah terautentikasi.
    pub async fn is_authorized(&self) -> Result<bool, TelegramError> {
        self.client
            .is_authorized()
            .await
            .map_err(map_invocation_error)
    }

    /// Memverifikasi keaktifan sesi terhadap server Telegram dengan timeout.
    /// Mengembalikan [`TelegramSessionState::SessionRevoked`] bila server
    /// membalas `401` (misal sesi di-terminate dari perangkat lain).
    pub async fn verify_session(&self) -> Result<TelegramSessionState, TelegramError> {
        let authorized = tokio::time::timeout(Duration::from_secs(12), self.client.is_authorized())
            .await
            .map_err(|_| TelegramError::Transport("Telegram connection timed out".to_owned()))?
            .map_err(map_invocation_error)?;

        if !authorized {
            return Ok(TelegramSessionState::SessionRevoked);
        }

        let user_display = tokio::time::timeout(Duration::from_secs(8), self.client.get_me())
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|u| {
                u.first_name()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| u.username().filter(|s| !s.trim().is_empty()))
                    .map(str::to_owned)
            });

        Ok(TelegramSessionState::Connected { user_display })
    }

    /// Login MTProto untuk akun Bot Worker (token & `api_hash` tidak pernah dicatat di log).
    pub async fn bot_sign_in(
        &self,
        bot_token: &str,
        api_hash: &str,
    ) -> Result<(Option<i64>, String), TelegramError> {
        let token = bot_token.trim();
        let hash = api_hash.trim();
        if token.is_empty() || hash.is_empty() {
            return Err(TelegramError::InvalidCredentials);
        }
        let user = self
            .client
            .bot_sign_in(token, hash)
            .await
            .map_err(map_invocation_error)?;
        self.persist_session()?;
        let display = user
            .username()
            .map(|u| format!("@{u}"))
            .or_else(|| user.first_name().map(str::to_owned))
            .unwrap_or_else(|| "Bot Worker".to_owned());
        let bot_id = user.id().bare_id();
        info!(bot_id = ?bot_id, "Telegram bot worker authorized");
        Ok((bot_id, display))
    }

    /// Meminta kode login OTP ke nomor HP Telegram.
    pub async fn request_login_code(
        &self,
        phone: &str,
        api_hash: &str,
    ) -> Result<AuthChallenge, TelegramError> {
        if phone.trim().is_empty() || api_hash.trim().is_empty() {
            return Err(TelegramError::InvalidCredentials);
        }
        let token = self
            .client
            .request_login_code(phone.trim(), api_hash.trim())
            .await
            .map_err(map_invocation_error)?;
        *self.login_token.lock().await = Some(token);
        info!("Telegram login code requested");
        Ok(AuthChallenge::CodeSent {
            phone: phone.trim().to_owned(),
        })
    }

    /// Menyelesaikan login menggunakan kode OTP (tidak pernah dicatat di log).
    pub async fn sign_in_with_code(&self, code: &str) -> Result<AuthChallenge, TelegramError> {
        let token = self
            .login_token
            .lock()
            .await
            .take()
            .ok_or(TelegramError::AuthRequired)?;
        match self.client.sign_in(&token, code.trim()).await {
            Ok(user) => {
                self.persist_session()?;
                let user_display = user.first_name().unwrap_or("Telegram User").to_owned();
                info!("Telegram user authorized");
                Ok(AuthChallenge::Authorized { user_display })
            }
            Err(SignInError::PasswordRequired(pw_token)) => {
                let hint = pw_token.hint().map(str::to_owned);
                *self.password_token.lock().await = Some(pw_token);
                Ok(AuthChallenge::PasswordRequired { hint })
            }
            Err(SignInError::InvalidCode) => {
                *self.login_token.lock().await = Some(token);
                Err(TelegramError::InvalidCode)
            }
            Err(SignInError::SignUpRequired) => Err(TelegramError::Transport(
                "account sign-up must be completed in official Telegram app".to_owned(),
            )),
            Err(SignInError::InvalidPassword(_)) => Err(TelegramError::InvalidPassword),
            Err(SignInError::Other(err)) => {
                *self.login_token.lock().await = Some(token);
                Err(map_invocation_error(err))
            }
        }
    }

    /// Menyelesaikan login 2FA password (tidak pernah dicatat di log).
    pub async fn check_password(&self, password: &str) -> Result<AuthChallenge, TelegramError> {
        let pw_token = self
            .password_token
            .lock()
            .await
            .take()
            .ok_or(TelegramError::AuthRequired)?;
        match self
            .client
            .check_password(pw_token, password.as_bytes())
            .await
        {
            Ok(user) => {
                self.persist_session()?;
                let user_display = user.first_name().unwrap_or("Telegram User").to_owned();
                info!("Telegram 2FA user authorized");
                Ok(AuthChallenge::Authorized { user_display })
            }
            Err(SignInError::InvalidPassword(next_token)) => {
                *self.password_token.lock().await = Some(next_token);
                Err(TelegramError::InvalidPassword)
            }
            Err(SignInError::Other(err)) => Err(map_invocation_error(err)),
            Err(other) => Err(TelegramError::Transport(other.to_string())),
        }
    }

    /// Mengambil daftar Private Broadcast Channel milik akun saat ini.
    pub async fn list_private_channels(&self) -> Result<Vec<TelegramChannelInfo>, TelegramError> {
        let mut dialogs = self.client.iter_dialogs();
        let mut channels = Vec::new();
        while let Some(dialog) = dialogs.next().await.map_err(map_invocation_error)? {
            if let Peer::Channel(ch) = dialog.peer()
                && ch.raw.broadcast
                && ch.raw.username.is_none()
                && let Some(access_hash) = ch.raw.access_hash
            {
                channels.push(TelegramChannelInfo {
                    channel_id: ch.raw.id,
                    access_hash,
                    title: ch.raw.title.clone(),
                });
            }
        }
        Ok(channels)
    }

    /// Melakukan satu langkah ekspor/polling token login QR code Telegram.
    ///
    /// Mendukung migrasi DC otomatis (`LoginTokenMigrateTo`) serta transisi ke
    /// verifikasi 2FA bila akun mengaktifkan `SESSION_PASSWORD_NEEDED`.
    pub async fn poll_qr_login(
        &self,
        api_id: i32,
        api_hash: &str,
    ) -> Result<QrPollOutcome, TelegramError> {
        let trimmed_hash = api_hash.trim();
        if api_id <= 0 || trimmed_hash.is_empty() {
            return Err(TelegramError::InvalidCredentials);
        }

        let response = self
            .client
            .invoke(&tl::functions::auth::ExportLoginToken {
                api_id,
                api_hash: trimmed_hash.to_owned(),
                except_ids: Vec::new(),
            })
            .await;

        let login_token = match response {
            Ok(token) => token,
            Err(err) if err.is("SESSION_PASSWORD_NEEDED") => {
                return self.fetch_2fa_challenge().await;
            }
            Err(err) => return Err(map_invocation_error(err)),
        };

        match login_token {
            tl::enums::auth::LoginToken::Token(tok) => Ok(QrPollOutcome::Pending {
                login_url: encode_qr_login_url(&tok.token),
                expires_at: i64::from(tok.expires),
            }),
            tl::enums::auth::LoginToken::MigrateTo(mig) => {
                self.session
                    .set_home_dc_id(mig.dc_id)
                    .await
                    .map_err(|err| TelegramError::Transport(err.to_string()))?;
                let imported = self
                    .client
                    .invoke(&tl::functions::auth::ImportLoginToken { token: mig.token })
                    .await;
                match imported {
                    Ok(tl::enums::auth::LoginToken::Success(succ)) => {
                        self.complete_qr_authorization(succ.authorization).await
                    }
                    Ok(tl::enums::auth::LoginToken::Token(tok)) => Ok(QrPollOutcome::Pending {
                        login_url: encode_qr_login_url(&tok.token),
                        expires_at: i64::from(tok.expires),
                    }),
                    Ok(tl::enums::auth::LoginToken::MigrateTo(_)) => Err(TelegramError::Transport(
                        "unexpected nested DC migration during QR login".to_owned(),
                    )),
                    Err(err) if err.is("SESSION_PASSWORD_NEEDED") => {
                        self.fetch_2fa_challenge().await
                    }
                    Err(err) => Err(map_invocation_error(err)),
                }
            }
            tl::enums::auth::LoginToken::Success(succ) => {
                self.complete_qr_authorization(succ.authorization).await
            }
        }
    }

    async fn fetch_2fa_challenge(&self) -> Result<QrPollOutcome, TelegramError> {
        let raw_pw = self
            .client
            .invoke(&tl::functions::account::GetPassword {})
            .await
            .map_err(map_invocation_error)?;
        let password: tl::types::account::Password = raw_pw.into();
        let hint = password.hint.clone();
        *self.password_token.lock().await = Some(PasswordToken::new(password));
        info!("Telegram QR login requires 2FA password");
        Ok(QrPollOutcome::PasswordRequired { hint })
    }

    async fn complete_qr_authorization(
        &self,
        auth: tl::enums::auth::Authorization,
    ) -> Result<QrPollOutcome, TelegramError> {
        let raw_auth = match auth {
            tl::enums::auth::Authorization::Authorization(inner) => inner,
            tl::enums::auth::Authorization::SignUpRequired(_) => {
                return Err(TelegramError::Transport(
                    "account sign-up must be completed in official Telegram app".to_owned(),
                ));
            }
        };

        let user_display = match raw_auth.user {
            tl::enums::User::User(u) => {
                self.session
                    .cache_peer(PeerInfo::User {
                        id: u.id,
                        auth: u.access_hash.map(PeerAuth::from_hash),
                        bot: Some(u.bot),
                        is_self: Some(true),
                    })
                    .await
                    .map_err(|err| TelegramError::Transport(err.to_string()))?;
                u.first_name
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| u.username.filter(|s| !s.trim().is_empty()))
                    .unwrap_or_else(|| "Telegram User".to_owned())
            }
            tl::enums::User::Empty(_) => "Telegram User".to_owned(),
        };

        if let Ok(tl::enums::updates::State::State(state)) = self
            .client
            .invoke(&tl::functions::updates::GetState {})
            .await
        {
            let _ = self
                .session
                .set_update_state(UpdateState::All(UpdatesState {
                    pts: state.pts,
                    qts: state.qts,
                    date: state.date,
                    seq: state.seq,
                    channels: Vec::new(),
                }))
                .await;
        }

        self.persist_session()?;
        info!("Telegram QR user authorized");
        Ok(QrPollOutcome::Authorized { user_display })
    }

    async fn set_channel_photo(
        &self,
        info: &TelegramChannelInfo,
        photo_bytes: &[u8],
    ) -> Result<(), TelegramError> {
        let mut cursor = Cursor::new(photo_bytes);
        let uploaded = self
            .client
            .upload_stream(
                &mut cursor,
                photo_bytes.len(),
                "nusadisk-avatar.jpg".to_owned(),
            )
            .await?;
        let channel = tl::types::InputChannel {
            channel_id: info.channel_id,
            access_hash: info.access_hash,
        }
        .into();
        let photo = tl::types::InputChatUploadedPhoto {
            file: Some(uploaded.raw),
            video: None,
            video_start_ts: None,
            video_emoji_markup: None,
        }
        .into();
        self.client
            .invoke(&tl::functions::channels::EditPhoto { channel, photo })
            .await
            .map_err(map_invocation_error)?;
        Ok(())
    }

    /// Membuat 1 Private Broadcast Channel baru sebagai vault arsip NusaDisk
    /// dan otomatis memasang foto profil ikon Origami Vault.
    pub async fn create_private_channel(
        &self,
        title: &str,
    ) -> Result<TelegramChannelInfo, TelegramError> {
        let trimmed = title.trim();
        let channel_title = if trimmed.is_empty() {
            "NusaDisk Vault"
        } else {
            trimmed
        };
        let updates = self
            .client
            .invoke(&tl::functions::channels::CreateChannel {
                broadcast: true,
                megagroup: false,
                for_import: false,
                forum: false,
                title: channel_title.to_owned(),
                about: "Encrypted cold archive managed by NusaDisk.".to_owned(),
                geo_point: None,
                address: None,
                ttl_period: None,
            })
            .await
            .map_err(map_invocation_error)?;

        let chats = match updates {
            tl::enums::Updates::Updates(u) => u.chats,
            tl::enums::Updates::Combined(u) => u.chats,
            _ => Vec::new(),
        };

        for chat in chats {
            if let tl::enums::Chat::Channel(ch) = chat
                && let Some(access_hash) = ch.access_hash
            {
                let info = TelegramChannelInfo {
                    channel_id: ch.id,
                    access_hash,
                    title: ch.title,
                };
                self.session
                    .cache_peer(PeerInfo::Channel {
                        id: info.channel_id,
                        auth: Some(PeerAuth::from_hash(info.access_hash)),
                        kind: Some(grammers_session::types::ChannelKind::Broadcast),
                    })
                    .await
                    .map_err(|err| TelegramError::Transport(err.to_string()))?;
                let _ = self.persist_session();
                match self.set_channel_photo(&info, CHANNEL_AVATAR_JPG).await {
                    Ok(()) => {
                        info!(
                            channel_id = info.channel_id,
                            "set default NusaDisk avatar on new channel"
                        );
                    }
                    Err(err) => {
                        warn!(
                            ?err,
                            channel_id = info.channel_id,
                            "failed to set default channel avatar; continuing"
                        );
                    }
                }
                return Ok(info);
            }
        }

        Err(TelegramError::ChannelNotFound)
    }

    /// Memverifikasi bahwa sesi ini (terutama Bot Worker) memiliki akses ke
    /// `channel` sekaligus men-cache `access_hash` milik sesi ini sendiri.
    pub async fn verify_channel_access(
        &self,
        channel: &TelegramChannelInfo,
    ) -> Result<(), TelegramError> {
        let _ = self.resolve_channel_peer(channel, true).await?;
        Ok(())
    }

    async fn resolve_channel_peer(
        &self,
        channel: &TelegramChannelInfo,
        force_zero_hash_lookup: bool,
    ) -> Result<PeerRef, TelegramError> {
        let peer_id = PeerId::channel_unchecked(channel.channel_id);
        if !force_zero_hash_lookup
            && let Ok(Some(PeerInfo::Channel {
                auth: Some(auth), ..
            })) = self.session.peer(peer_id).await
        {
            return Ok(PeerRef { id: peer_id, auth });
        }

        let input = tl::types::InputChannel {
            channel_id: channel.channel_id,
            access_hash: 0,
        }
        .into();
        let lookup = self
            .client
            .invoke(&tl::functions::channels::GetChannels { id: vec![input] })
            .await;

        match lookup {
            Ok(resp) => {
                let chats = match resp {
                    tl::enums::messages::Chats::Chats(c) => c.chats,
                    tl::enums::messages::Chats::Slice(c) => c.chats,
                };
                for chat in chats {
                    if let tl::enums::Chat::Channel(ch) = chat
                        && ch.id == channel.channel_id
                        && let Some(access_hash) = ch.access_hash
                    {
                        let auth = PeerAuth::from_hash(access_hash);
                        let _ = self
                            .session
                            .cache_peer(PeerInfo::Channel {
                                id: ch.id,
                                auth: Some(auth),
                                kind: Some(grammers_session::types::ChannelKind::Broadcast),
                            })
                            .await;
                        let _ = self.persist_session();
                        return Ok(PeerRef {
                            id: PeerId::channel_unchecked(ch.id),
                            auth,
                        });
                    }
                }
                if force_zero_hash_lookup {
                    Err(TelegramError::ChannelNotFound)
                } else {
                    Ok(channel.to_peer_ref())
                }
            }
            Err(err) => {
                if force_zero_hash_lookup {
                    Err(map_invocation_error(err))
                } else {
                    Ok(channel.to_peer_ref())
                }
            }
        }
    }

    async fn resolve_document_location(
        &self,
        channel: &TelegramChannelInfo,
        message_id: i64,
        force_refresh: bool,
    ) -> Result<CachedDocumentLocation, TelegramError> {
        let key = (channel.channel_id, message_id);
        if !force_refresh && let Some(cached) = self.location_cache.lock().await.get(&key).cloned()
        {
            return Ok(cached);
        }

        let msg_id_i32 = i32::try_from(message_id)
            .map_err(|_| TelegramError::Transport("message_id out of i32 range".to_owned()))?;
        let peer_ref = self.resolve_channel_peer(channel, false).await?;
        let messages = match self
            .client
            .get_messages_by_id(peer_ref, &[msg_id_i32])
            .await
        {
            Ok(msgs) => msgs,
            Err(InvocationError::Rpc(ref rpc)) if rpc.name == "CHANNEL_INVALID" => {
                let refreshed_peer = self.resolve_channel_peer(channel, true).await?;
                self.client
                    .get_messages_by_id(refreshed_peer, &[msg_id_i32])
                    .await
                    .map_err(map_invocation_error)?
            }
            Err(err) => return Err(map_invocation_error(err)),
        };
        let message = messages
            .into_iter()
            .flatten()
            .next()
            .ok_or(TelegramError::ChannelNotFound)?;

        let Some(Media::Document(doc)) = message.media() else {
            return Err(TelegramError::ChannelNotFound);
        };
        let Some(tl::enums::Document::Document(raw_doc)) = doc.raw.document else {
            return Err(TelegramError::ChannelNotFound);
        };

        let cached = CachedDocumentLocation {
            dc_id: raw_doc.dc_id,
            location: tl::types::InputDocumentFileLocation {
                id: raw_doc.id,
                access_hash: raw_doc.access_hash,
                file_reference: raw_doc.file_reference,
                thumb_size: String::new(),
            },
        };
        self.location_cache.lock().await.insert(key, cached.clone());
        Ok(cached)
    }

    /// Menutup task background `SenderPoolRunner` dan seluruh koneksi upload secara rapi.
    pub async fn shutdown(&self) {
        self.upload_pool.shutdown().await;
        if let Some(handle) = self.runner_task.lock().await.take() {
            handle.abort();
        }
    }
}

impl BlobTransport for GrammersTransport {
    fn upload_encrypted_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        let total_cipher_size = ciphertext.len() as u64;
        let source = SlicePartSource {
            data: ciphertext.to_vec(),
        };
        self.upload_encrypted_stream(
            channel,
            filename,
            total_cipher_size,
            Box::new(source),
            None,
            Arc::new(|_| {}),
            Arc::new(|| false),
        )
    }

    fn upload_encrypted_stream<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        total_cipher_size: u64,
        mut part_source: Box<dyn CiphertextPartSource>,
        resume: Option<StreamUploadResume>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        const PART_RETRY_BACKOFF_MS: [u64; 3] = [500, 1500, 3000];

        let filename = filename.to_owned();
        Box::pin(async move {
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }
            let peer = self.resolve_channel_peer(channel, false).await?;
            let total_parts = i32::try_from(
                total_cipher_size
                    .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
                    .max(1),
            )
            .map_err(|_| TelegramError::Transport("too many upload parts".to_owned()))?;

            if total_cipher_size <= TELEGRAM_BIG_FILE_THRESHOLD {
                let abort_read = Arc::clone(&should_abort);
                let (parts, md5_hex) = tokio::task::spawn_blocking(move || {
                    let mut collected = Vec::with_capacity(total_parts as usize);
                    let mut md5 = md5::Context::new();
                    for part_idx in 0..total_parts {
                        if abort_read() {
                            return Err(TelegramError::Cancelled);
                        }
                        let chunk = part_source.read_part(part_idx, TELEGRAM_UPLOAD_PART_SIZE)?;
                        md5.consume(&chunk);
                        collected.push((part_idx, chunk));
                    }
                    Ok::<_, TelegramError>((collected, format!("{:x}", md5.finalize())))
                })
                .await
                .map_err(|err| TelegramError::Transport(err.to_string()))??;

                let file_id = rand::random::<i64>();
                let worker_count = self
                    .upload_pool
                    .connection_count()
                    .min(total_parts as usize)
                    .max(1);
                let (part_tx, part_rx) =
                    async_channel::bounded::<(i32, Vec<u8>)>(parts.len().max(1));
                for item in parts {
                    let _ = part_tx.send(item).await;
                }
                part_tx.close();

                let uploaded_bytes = Arc::new(AtomicU64::new(0));
                let mut tasks = tokio::task::JoinSet::new();
                for _ in 0..worker_count {
                    let rx = part_rx.clone();
                    let pool = Arc::clone(&self.upload_pool);
                    let client = self.client.clone();
                    let done_bytes = Arc::clone(&uploaded_bytes);
                    let progress_cb = Arc::clone(&on_progress);
                    let abort_cb = Arc::clone(&should_abort);
                    tasks.spawn(async move {
                        while let Ok((part_idx, chunk)) = rx.recv().await {
                            let part_len = chunk.len() as u64;
                            invoke_upload_part_with_retry(
                                &pool,
                                &client,
                                || tl::functions::upload::SaveFilePart {
                                    file_id,
                                    file_part: part_idx,
                                    bytes: chunk.clone(),
                                },
                                part_idx,
                                &abort_cb,
                            )
                            .await?;
                            let total_now = done_bytes
                                .fetch_add(part_len, Ordering::AcqRel)
                                .saturating_add(part_len);
                            progress_cb(total_now);
                        }
                        Ok::<(), TelegramError>(())
                    });
                }
                while let Some(joined) = tasks.join_next().await {
                    match joined {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            tasks.abort_all();
                            return Err(err);
                        }
                        Err(err) => {
                            tasks.abort_all();
                            return Err(TelegramError::Transport(err.to_string()));
                        }
                    }
                }
                if should_abort() {
                    return Err(TelegramError::Cancelled);
                }

                let uploaded = grammers_client::media::Uploaded {
                    raw: tl::types::InputFile {
                        id: file_id,
                        parts: total_parts,
                        name: filename,
                        md5_checksum: md5_hex,
                    }
                    .into(),
                };
                let mut last_send_err: Option<TelegramError> = None;
                for attempt in 0..=PART_RETRY_BACKOFF_MS.len() {
                    match self
                        .client
                        .send_message(peer, InputMessage::new().document(uploaded.clone()))
                        .await
                    {
                        Ok(sent) => {
                            on_progress(total_cipher_size);
                            return Ok(UploadedBlobRef {
                                channel_id: channel.channel_id,
                                message_id: i64::from(sent.id()),
                                cipher_size: total_cipher_size,
                            });
                        }
                        Err(err) => {
                            let mapped = map_invocation_error(err);
                            if let TelegramError::FloodWait { seconds } = mapped {
                                if seconds > 30 {
                                    return Err(mapped);
                                }
                                warn!(seconds, "send_message hit flood wait; sleeping");
                                if !sleep_interruptible(seconds.saturating_add(1), &should_abort)
                                    .await
                                {
                                    return Err(TelegramError::Cancelled);
                                }
                                continue;
                            }
                            let retryable = is_transient_upload_error(&mapped.to_string());
                            last_send_err = Some(mapped);
                            if let Some(&backoff_ms) = PART_RETRY_BACKOFF_MS.get(attempt)
                                && retryable
                            {
                                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                                continue;
                            }
                            break;
                        }
                    }
                }
                return Err(last_send_err.unwrap_or_else(|| {
                    TelegramError::Transport("upload failed without details".to_owned())
                }));
            }

            // Streaming upload untuk file besar (> 10 MiB) dengan SaveBigFilePart
            // per part 512 KiB melalui RawUploadPool (zero-Gzip), prefetch spawn_blocking,
            // resume O(1), dan retry per part.
            let (file_id, completed_parts, on_part_uploaded) = match resume {
                Some(r) => (r.file_id, r.completed_parts, Some(r.on_part_uploaded)),
                None => (rand::random::<i64>(), HashSet::new(), None),
            };
            let initial_uploaded_bytes: u64 = completed_parts
                .iter()
                .filter(|&&p| p >= 0 && p < total_parts)
                .map(|&p| upload_part_byte_len(p, total_cipher_size))
                .sum();
            let uploaded_bytes = Arc::new(AtomicU64::new(initial_uploaded_bytes));
            if initial_uploaded_bytes > 0 {
                on_progress(initial_uploaded_bytes);
            }

            let worker_count = self
                .upload_pool
                .connection_count()
                .min(total_parts as usize)
                .max(1);
            let (part_tx, part_rx) =
                async_channel::bounded::<Result<(i32, Vec<u8>), std::io::Error>>(worker_count * 2);

            let abort_producer = Arc::clone(&should_abort);
            let producer = tokio::task::spawn_blocking(move || {
                for part_idx in 0..total_parts {
                    if abort_producer() {
                        break;
                    }
                    if completed_parts.contains(&part_idx) {
                        continue;
                    }
                    let item = part_source
                        .read_part(part_idx, TELEGRAM_UPLOAD_PART_SIZE)
                        .map(|chunk| (part_idx, chunk));
                    let is_err = item.is_err();
                    if part_tx.send_blocking(item).is_err() || is_err {
                        break;
                    }
                }
                part_tx.close();
            });

            let mut tasks = tokio::task::JoinSet::new();
            for _ in 0..worker_count {
                let rx = part_rx.clone();
                let pool = Arc::clone(&self.upload_pool);
                let client = self.client.clone();
                let done_bytes = Arc::clone(&uploaded_bytes);
                let progress_cb = Arc::clone(&on_progress);
                let part_cb = on_part_uploaded.clone();
                let abort_cb = Arc::clone(&should_abort);

                tasks.spawn(async move {
                    while let Ok(item) = rx.recv().await {
                        if abort_cb() {
                            return Err(TelegramError::Cancelled);
                        }
                        let (current_part, chunk) = item.map_err(TelegramError::Io)?;
                        let part_len = chunk.len() as u64;
                        invoke_upload_part_with_retry(
                            &pool,
                            &client,
                            || tl::functions::upload::SaveBigFilePart {
                                file_id,
                                file_part: current_part,
                                file_total_parts: total_parts,
                                bytes: chunk.clone(),
                            },
                            current_part,
                            &abort_cb,
                        )
                        .await?;
                        let total_now = done_bytes
                            .fetch_add(part_len, Ordering::AcqRel)
                            .saturating_add(part_len);
                        if let Some(ref cb) = part_cb {
                            cb(current_part, total_now);
                        }
                        progress_cb(total_now);
                    }
                    Ok::<(), TelegramError>(())
                });
            }
            drop(part_rx);

            let mut first_err: Option<TelegramError> = None;
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                        tasks.abort_all();
                        break;
                    }
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(TelegramError::Transport(err.to_string()));
                        }
                        tasks.abort_all();
                        break;
                    }
                }
            }
            let _ = producer.await;

            if let Some(err) = first_err {
                return Err(err);
            }
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }

            let uploaded = grammers_client::media::Uploaded {
                raw: tl::types::InputFileBig {
                    id: file_id,
                    parts: total_parts,
                    name: filename,
                }
                .into(),
            };
            let mut last_send_err: Option<TelegramError> = None;
            for attempt in 0..=PART_RETRY_BACKOFF_MS.len() {
                match self
                    .client
                    .send_message(peer, InputMessage::new().document(uploaded.clone()))
                    .await
                {
                    Ok(sent) => {
                        debug!(
                            message_id = sent.id(),
                            cipher_size = total_cipher_size,
                            parts = total_parts,
                            resumed_bytes = initial_uploaded_bytes,
                            workers = worker_count,
                            "stream-uploaded big NDKB blob"
                        );
                        return Ok(UploadedBlobRef {
                            channel_id: channel.channel_id,
                            message_id: i64::from(sent.id()),
                            cipher_size: total_cipher_size,
                        });
                    }
                    Err(err) => {
                        let mapped = map_invocation_error(err);
                        if matches!(mapped, TelegramError::UploadPartsExpired) {
                            return Err(mapped);
                        }
                        if let TelegramError::FloodWait { seconds } = mapped {
                            if seconds > 30 {
                                return Err(mapped);
                            }
                            warn!(seconds, "big file send_message hit flood wait; sleeping");
                            if !sleep_interruptible(seconds.saturating_add(1), &should_abort).await
                            {
                                return Err(TelegramError::Cancelled);
                            }
                            continue;
                        }
                        let retryable = is_transient_upload_error(&mapped.to_string());
                        last_send_err = Some(mapped);
                        if let Some(&backoff_ms) = PART_RETRY_BACKOFF_MS.get(attempt)
                            && retryable
                        {
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            continue;
                        }
                        break;
                    }
                }
            }
            Err(last_send_err.unwrap_or_else(|| {
                TelegramError::Transport("failed to finalize uploaded document message".to_owned())
            }))
        })
    }

    fn download_ciphertext_block<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let mut refreshed = false;
            let mut loc = self
                .resolve_document_location(channel, message_id, false)
                .await?;
            let mut out = Vec::with_capacity(limit);
            let mut remaining = limit;
            let mut current_offset = offset;

            while remaining > 0 {
                let req_limit = mtproto_download_chunk_limit(current_offset, remaining);
                let req = tl::functions::upload::GetFile {
                    precise: false,
                    cdn_supported: false,
                    location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                        loc.location.clone(),
                    ),
                    offset: i64::try_from(current_offset)
                        .map_err(|_| TelegramError::Transport("offset overflow".to_owned()))?,
                    limit: i32::try_from(req_limit)
                        .map_err(|_| TelegramError::Transport("limit overflow".to_owned()))?,
                };

                match self.client.invoke_in_dc(loc.dc_id, &req).await {
                    Ok(tl::enums::upload::File::File(file)) => {
                        let returned_len = file.bytes.len();
                        let take = returned_len.min(remaining);
                        out.extend_from_slice(&file.bytes[..take]);
                        remaining -= take;
                        current_offset += returned_len as u64;
                        if returned_len == 0 || returned_len < req_limit {
                            break;
                        }
                    }
                    Ok(tl::enums::upload::File::CdnRedirect(_)) => {
                        return Err(TelegramError::Transport(
                            "unexpected CDN redirect response".to_owned(),
                        ));
                    }
                    Err(InvocationError::Rpc(err)) if err.code == FILE_MIGRATE_CODE => {
                        if let Some(target_dc) = err.value {
                            loc.dc_id = target_dc as i32;
                            continue;
                        }
                        return Err(TelegramError::Transport(err.to_string()));
                    }
                    Err(InvocationError::Rpc(err))
                        if !refreshed
                            && (err.name == "FILE_REFERENCE_EXPIRED"
                                || err.name == "FILE_REFERENCE_INVALID"
                                || err.name == "FILEREF_UPGRADE_NEEDED") =>
                    {
                        warn!(
                            message_id,
                            "file_reference expired, refreshing via getMessages"
                        );
                        refreshed = true;
                        loc = self
                            .resolve_document_location(channel, message_id, true)
                            .await?;
                        continue;
                    }
                    Err(err) => return Err(map_invocation_error(err)),
                }
            }

            Ok(out)
        })
    }

    fn upload_and_pin_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let uploaded = self
                .upload_snapshot_document(channel, filename, caption, ciphertext)
                .await?;
            if let Err(err) = self.pin_message(channel, uploaded.message_id).await {
                warn!(
                    ?err,
                    message_id = uploaded.message_id,
                    "failed to pin index snapshot message; continuing"
                );
            }
            Ok(uploaded)
        })
    }

    fn upload_snapshot_document<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let mut cursor = Cursor::new(ciphertext);
            let uploaded = self
                .client
                .upload_stream(&mut cursor, ciphertext.len(), filename.to_owned())
                .await?;
            let peer = self.resolve_channel_peer(channel, false).await?;
            let sent = self
                .client
                .send_message(peer, InputMessage::new().text(caption).document(uploaded))
                .await
                .map_err(map_invocation_error)?;
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id: i64::from(sent.id()),
                cipher_size: ciphertext.len() as u64,
            })
        })
    }

    fn pin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let msg_id_i32 = i32::try_from(message_id)
                .map_err(|_| TelegramError::Transport("message_id out of i32 range".to_owned()))?;
            let mut peer = self.resolve_channel_peer(channel, false).await?;
            let res = match self.client.pin_message(peer, msg_id_i32).await {
                Ok(()) => Ok(()),
                Err(InvocationError::Rpc(ref rpc)) if rpc.name == "CHANNEL_INVALID" => {
                    peer = self.resolve_channel_peer(channel, true).await?;
                    self.client.pin_message(peer, msg_id_i32).await
                }
                Err(err) => Err(err),
            };
            match res {
                Ok(()) => Ok(()),
                Err(InvocationError::Rpc(ref rpc)) if rpc.name == "MESSAGE_NOT_MODIFIED" => Ok(()),
                Err(err) => Err(map_invocation_error(err)),
            }
        })
    }

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        Box::pin(async move {
            let peer = self.resolve_channel_peer(channel, false).await?;
            if let Ok(Some(pinned)) = self.client.get_pinned_message(peer).await
                && pinned.text().starts_with(caption_prefix)
                && let Some(Media::Document(doc)) = pinned.media()
            {
                return Ok(Some(SnapshotMessageRef {
                    channel_id: channel.channel_id,
                    message_id: i64::from(pinned.id()),
                    caption: pinned.text().to_owned(),
                    size_bytes: doc.size().unwrap_or(0) as u64,
                    is_pinned: true,
                }));
            }

            let mut iter = self.client.iter_messages(peer).limit(50);
            while let Some(msg) = iter.next().await.map_err(map_invocation_error)? {
                if msg.text().starts_with(caption_prefix)
                    && let Some(Media::Document(doc)) = msg.media()
                {
                    return Ok(Some(SnapshotMessageRef {
                        channel_id: channel.channel_id,
                        message_id: i64::from(msg.id()),
                        caption: msg.text().to_owned(),
                        size_bytes: doc.size().unwrap_or(0) as u64,
                        is_pinned: false,
                    }));
                }
            }
            Ok(None)
        })
    }

    fn download_full_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut offset = 0u64;
            loop {
                let chunk = self
                    .download_ciphertext_block(
                        channel,
                        message_id,
                        offset,
                        MTPROTO_MAX_DOWNLOAD_CHUNK,
                    )
                    .await?;
                if chunk.is_empty() {
                    break;
                }
                let read = chunk.len();
                out.extend_from_slice(&chunk);
                offset += read as u64;
                if read < MTPROTO_MAX_DOWNLOAD_CHUNK {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn delete_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<usize, TelegramError>> + Send + 'a>> {
        let ids: Vec<i32> = message_ids
            .iter()
            .filter_map(|&id| i32::try_from(id).ok())
            .collect();
        Box::pin(async move {
            if ids.is_empty() {
                return Ok(0);
            }
            let mut peer = self.resolve_channel_peer(channel, false).await?;
            let mut deleted_total = 0usize;
            for chunk in ids.chunks(TELEGRAM_DELETE_BATCH_SIZE) {
                let res = match self.client.delete_messages(peer, chunk).await {
                    Ok(n) => Ok(n),
                    Err(InvocationError::Rpc(ref rpc)) if rpc.name == "CHANNEL_INVALID" => {
                        peer = self.resolve_channel_peer(channel, true).await?;
                        self.client.delete_messages(peer, chunk).await
                    }
                    Err(err) => Err(err),
                };
                match res {
                    Ok(n) => {
                        deleted_total = deleted_total.saturating_add(n.max(chunk.len()));
                    }
                    Err(InvocationError::Rpc(ref rpc)) if rpc.name == "MESSAGE_ID_INVALID" => {
                        deleted_total = deleted_total.saturating_add(chunk.len());
                    }
                    Err(err) => return Err(map_invocation_error(err)),
                }
            }
            {
                let mut cache = self.location_cache.lock().await;
                for &msg_id in message_ids {
                    cache.remove(&(channel.channel_id, msg_id));
                }
            }
            Ok(deleted_total)
        })
    }

    fn unpin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let msg_id_i32 = i32::try_from(message_id)
                .map_err(|_| TelegramError::Transport("message_id out of i32 range".to_owned()))?;
            let mut peer = self.resolve_channel_peer(channel, false).await?;
            let res = match self.client.unpin_message(peer, msg_id_i32).await {
                Ok(()) => Ok(()),
                Err(InvocationError::Rpc(ref rpc)) if rpc.name == "CHANNEL_INVALID" => {
                    peer = self.resolve_channel_peer(channel, true).await?;
                    self.client.unpin_message(peer, msg_id_i32).await
                }
                Err(err) => Err(err),
            };
            match res {
                Ok(()) => Ok(()),
                Err(InvocationError::Rpc(ref rpc))
                    if rpc.name == "MESSAGE_NOT_MODIFIED" || rpc.name == "MESSAGE_ID_INVALID" =>
                {
                    Ok(())
                }
                Err(err) => Err(map_invocation_error(err)),
            }
        })
    }

    fn list_snapshot_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        let prefix = caption_prefix.to_owned();
        Box::pin(async move {
            let peer = self.resolve_channel_peer(channel, false).await?;
            let mut found: HashMap<i64, SnapshotMessageRef> = HashMap::new();

            // 1. Pindai seluruh pesan yang sedang di-pin (termasuk legacy multi-pin).
            let mut pinned_iter = self
                .client
                .search_messages(peer)
                .filter(tl::enums::MessagesFilter::InputMessagesFilterPinned)
                .limit(200);
            while let Some(msg) = pinned_iter.next().await.map_err(map_invocation_error)? {
                if msg.text().starts_with(&prefix)
                    && let Some(Media::Document(doc)) = msg.media()
                {
                    let msg_id = i64::from(msg.id());
                    found.insert(
                        msg_id,
                        SnapshotMessageRef {
                            channel_id: channel.channel_id,
                            message_id: msg_id,
                            caption: msg.text().to_owned(),
                            size_bytes: doc.size().unwrap_or(0) as u64,
                            is_pinned: true,
                        },
                    );
                }
            }

            // 2. Pindai riwayat pesan snapshot berdasarkan prefix caption.
            let mut search_iter = self.client.search_messages(peer).query(&prefix).limit(200);
            while let Ok(Some(msg)) = search_iter.next().await {
                if msg.text().starts_with(&prefix)
                    && let Some(Media::Document(doc)) = msg.media()
                {
                    let msg_id = i64::from(msg.id());
                    found.entry(msg_id).or_insert_with(|| SnapshotMessageRef {
                        channel_id: channel.channel_id,
                        message_id: msg_id,
                        caption: msg.text().to_owned(),
                        size_bytes: doc.size().unwrap_or(0) as u64,
                        is_pinned: false,
                    });
                }
            }

            // 3. Fallback scan 100 pesan terakhir bila indeks pencarian Telegram belum terindeks.
            let mut recent_iter = self.client.iter_messages(peer).limit(100);
            while let Ok(Some(msg)) = recent_iter.next().await {
                if msg.text().starts_with(&prefix)
                    && let Some(Media::Document(doc)) = msg.media()
                {
                    let msg_id = i64::from(msg.id());
                    found.entry(msg_id).or_insert_with(|| SnapshotMessageRef {
                        channel_id: channel.channel_id,
                        message_id: msg_id,
                        caption: msg.text().to_owned(),
                        size_bytes: doc.size().unwrap_or(0) as u64,
                        is_pinned: false,
                    });
                }
            }

            let mut list: Vec<SnapshotMessageRef> = found.into_values().collect();
            list.sort_by_key(|a| std::cmp::Reverse(a.message_id));
            Ok(list)
        })
    }
}

fn is_transient_upload_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("read 0 bytes")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("broken pipe")
        || lower.contains("timed out")
        || lower.contains("dropped")
        || lower.contains("io failed")
        || lower.contains("unexpected eof")
        || lower.contains("eof")
        || lower.contains("bad status")
        || lower.contains("429")
        || lower.contains("missing home dc")
}

fn map_invocation_error(err: InvocationError) -> TelegramError {
    match err {
        InvocationError::Rpc(rpc) => {
            if let Some(seconds) = extract_flood_wait_secs(&rpc) {
                TelegramError::FloodWait { seconds }
            } else if rpc.name == "FILE_REFERENCE_EXPIRED" {
                TelegramError::FileReferenceExpired
            } else if rpc.name == "FILE_PART_MISSING" {
                TelegramError::UploadPartsExpired
            } else if rpc.code == 401 {
                TelegramError::AuthRequired
            } else {
                TelegramError::Transport(rpc.to_string())
            }
        }
        other => TelegramError::Transport(other.to_string()),
    }
}

/// Transport simulasi in-memory untuk pengujian unit & integrasi tanpa jaringan.
pub struct MockBlobTransport {
    blobs: Mutex<HashMap<(i64, i64), Vec<u8>>>,
    staged_parts: Mutex<HashMap<i64, HashMap<i32, Vec<u8>>>>,
    uploaded_part_calls: Mutex<usize>,
    captions: Mutex<HashMap<(i64, i64), String>>,
    pinned: Mutex<HashMap<i64, Vec<i64>>>,
    next_message_id: Mutex<i64>,
    download_calls: Mutex<usize>,
    delete_calls: Mutex<usize>,
    pin_calls: Mutex<usize>,
    unpin_calls: Mutex<usize>,
    inject_file_ref_expired_once: Mutex<bool>,
    inject_flood_wait_once: Mutex<Option<u64>>,
    inject_download_flood_wait_once: Mutex<Option<u64>>,
    inject_download_delays: Mutex<VecDeque<Duration>>,
    inject_delete_flood_wait_once: Mutex<Option<u64>>,
    inject_pin_flood_wait_once: Mutex<Option<u64>>,
}

impl Default for MockBlobTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBlobTransport {
    pub fn new() -> Self {
        Self {
            blobs: Mutex::new(HashMap::new()),
            staged_parts: Mutex::new(HashMap::new()),
            uploaded_part_calls: Mutex::new(0),
            captions: Mutex::new(HashMap::new()),
            pinned: Mutex::new(HashMap::new()),
            next_message_id: Mutex::new(1),
            download_calls: Mutex::new(0),
            delete_calls: Mutex::new(0),
            pin_calls: Mutex::new(0),
            unpin_calls: Mutex::new(0),
            inject_file_ref_expired_once: Mutex::new(false),
            inject_flood_wait_once: Mutex::new(None),
            inject_download_flood_wait_once: Mutex::new(None),
            inject_download_delays: Mutex::new(VecDeque::new()),
            inject_delete_flood_wait_once: Mutex::new(None),
            inject_pin_flood_wait_once: Mutex::new(None),
        }
    }

    /// Mengembalikan jumlah pemanggilan `pin_message` di mock transport.
    pub fn pin_call_count(&self) -> usize {
        *self.pin_calls.lock().unwrap()
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada `pin_message` berikutnya.
    pub fn fail_next_pin_with_flood_wait(&self, seconds: u64) {
        *self.inject_pin_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Mengembalikan jumlah pemanggilan batch `delete_messages` di mock transport.
    pub fn delete_call_count(&self) -> usize {
        *self.delete_calls.lock().unwrap()
    }

    /// Mengembalikan jumlah pemanggilan `unpin_message` di mock transport.
    pub fn unpin_call_count(&self) -> usize {
        *self.unpin_calls.lock().unwrap()
    }

    /// Mengembalikan daftar `message_id` yang saat ini masih di-pin.
    pub fn pinned_message_ids(&self, channel_id: i64) -> Vec<i64> {
        self.pinned
            .lock()
            .unwrap()
            .get(&channel_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Mengecek apakah pesan blob masih tersimpan di mock transport.
    pub fn blob_exists(&self, channel_id: i64, message_id: i64) -> bool {
        self.blobs
            .lock()
            .unwrap()
            .contains_key(&(channel_id, message_id))
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada `delete_messages` berikutnya.
    pub fn fail_next_delete_with_flood_wait(&self, seconds: u64) {
        *self.inject_delete_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Mengembalikan jumlah total part yang benar-benar diunggah via
    /// `upload_encrypted_stream` (part yang di-skip karena resume tidak dihitung).
    pub fn uploaded_part_call_count(&self) -> usize {
        *self.uploaded_part_calls.lock().unwrap()
    }

    /// Mereset penghitung unggahan part.
    pub fn reset_uploaded_part_call_count(&self) {
        *self.uploaded_part_calls.lock().unwrap() = 0;
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada upload berikutnya.
    pub fn fail_next_upload_with_flood_wait(&self, seconds: u64) {
        *self.inject_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada download berikutnya.
    pub fn fail_next_download_with_flood_wait(&self, seconds: u64) {
        *self.inject_download_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Menjadwalkan lama tiap unduhan blok berikutnya; setelah habis, unduhan
    /// kembali selesai seketika.
    pub fn delay_next_downloads(&self, delays: impl IntoIterator<Item = Duration>) {
        self.inject_download_delays.lock().unwrap().extend(delays);
    }

    /// Menyuntikkan blob ciphertext langsung ke channel simulasi (untuk unit test).
    pub fn seed_blob(&self, channel_id: i64, message_id: i64, ciphertext: Vec<u8>) {
        self.blobs
            .lock()
            .unwrap()
            .insert((channel_id, message_id), ciphertext);
    }

    /// Menjadwalkan error `FILE_REFERENCE_EXPIRED` satu kali pada unduhan berikutnya.
    pub fn fail_next_download_with_expired_ref(&self) {
        *self.inject_file_ref_expired_once.lock().unwrap() = true;
    }

    /// Mengembalikan jumlah total pemanggilan `download_ciphertext_block`.
    pub fn download_call_count(&self) -> usize {
        *self.download_calls.lock().unwrap()
    }

    /// Mereset penghitung pemanggilan download.
    pub fn reset_download_call_count(&self) {
        *self.download_calls.lock().unwrap() = 0;
    }
}

impl BlobTransport for MockBlobTransport {
    fn upload_encrypted_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        let payload = ciphertext.to_vec();
        Box::pin(async move {
            if let Some(secs) = self.inject_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            let len = payload.len() as u64;
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), payload);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
        })
    }

    fn upload_encrypted_stream<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        total_cipher_size: u64,
        mut part_source: Box<dyn CiphertextPartSource>,
        resume: Option<StreamUploadResume>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(secs) = self.inject_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }
            let total_parts = i32::try_from(
                total_cipher_size
                    .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
                    .max(1),
            )
            .map_err(|_| TelegramError::Transport("too many upload parts".to_owned()))?;
            let (file_id, completed_parts, on_part_uploaded) = match resume {
                Some(r) => (r.file_id, r.completed_parts, Some(r.on_part_uploaded)),
                None => (rand::random::<i64>(), HashSet::new(), None),
            };
            let mut total_now: u64 = completed_parts
                .iter()
                .filter(|&&p| p >= 0 && p < total_parts)
                .map(|&p| upload_part_byte_len(p, total_cipher_size))
                .sum();
            if total_now > 0 {
                on_progress(total_now);
            }

            for part_idx in 0..total_parts {
                if should_abort() {
                    return Err(TelegramError::Cancelled);
                }
                if completed_parts.contains(&part_idx) {
                    continue;
                }
                let chunk = part_source.read_part(part_idx, TELEGRAM_UPLOAD_PART_SIZE)?;
                let part_len = chunk.len() as u64;
                *self.uploaded_part_calls.lock().unwrap() += 1;
                self.staged_parts
                    .lock()
                    .unwrap()
                    .entry(file_id)
                    .or_default()
                    .insert(part_idx, chunk);
                total_now = total_now.saturating_add(part_len);
                if let Some(ref cb) = on_part_uploaded {
                    cb(part_idx, total_now);
                }
                on_progress(total_now);
            }

            if should_abort() {
                return Err(TelegramError::Cancelled);
            }

            let Some(parts_map) = self.staged_parts.lock().unwrap().remove(&file_id) else {
                return Err(TelegramError::UploadPartsExpired);
            };
            let mut assembled = Vec::with_capacity(usize::try_from(total_cipher_size).unwrap_or(0));
            for part_idx in 0..total_parts {
                let Some(bytes) = parts_map.get(&part_idx) else {
                    return Err(TelegramError::UploadPartsExpired);
                };
                assembled.extend_from_slice(bytes);
            }
            let len = assembled.len() as u64;
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), assembled);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
        })
    }

    fn download_ciphertext_block<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.download_calls.lock().unwrap() += 1;

            let delay = self.inject_download_delays.lock().unwrap().pop_front();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            if let Some(secs) = self.inject_download_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }

            // Simulasi refresh otomatis file_reference di transport layer:
            // bila diinjeksi, deteksi dan retry sekali secara transparan.
            let mut injected = self.inject_file_ref_expired_once.lock().unwrap();
            if *injected {
                *injected = false;
                drop(injected);
                let _ = Err::<(), TelegramError>(TelegramError::FileReferenceExpired);
                // Retry transparan setelah refresh.
                return self.read_mock_slice(channel.channel_id, message_id, offset, limit);
            }
            drop(injected);

            self.read_mock_slice(channel.channel_id, message_id, offset, limit)
        })
    }

    fn upload_and_pin_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let uploaded = self
                .upload_snapshot_document(channel, filename, caption, ciphertext)
                .await?;
            let _ = self.pin_message(channel, uploaded.message_id).await;
            Ok(uploaded)
        })
    }

    fn upload_snapshot_document<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        let payload = ciphertext.to_vec();
        let caption = caption.to_owned();
        Box::pin(async move {
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            let len = payload.len() as u64;
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), payload);
            self.captions
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), caption);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
        })
    }

    fn pin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.pin_calls.lock().unwrap() += 1;
            if let Some(secs) = self.inject_pin_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut pins = self.pinned.lock().unwrap();
            let entry = pins.entry(channel.channel_id).or_default();
            if !entry.contains(&message_id) {
                entry.push(message_id);
            }
            Ok(())
        })
    }

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        let prefix = caption_prefix.to_owned();
        Box::pin(async move {
            let list = self.list_snapshot_messages(channel, &prefix).await?;
            Ok(list.into_iter().find(|m| m.is_pinned))
        })
    }

    fn download_full_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            self.blobs
                .lock()
                .unwrap()
                .get(&(channel.channel_id, message_id))
                .cloned()
                .ok_or(TelegramError::ChannelNotFound)
        })
    }

    fn delete_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<usize, TelegramError>> + Send + 'a>> {
        let ids = message_ids.to_vec();
        Box::pin(async move {
            if ids.is_empty() {
                return Ok(0);
            }
            if let Some(secs) = self.inject_delete_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut deleted = 0usize;
            for chunk in ids.chunks(TELEGRAM_DELETE_BATCH_SIZE) {
                *self.delete_calls.lock().unwrap() += 1;
                let mut blobs = self.blobs.lock().unwrap();
                let mut captions = self.captions.lock().unwrap();
                let mut pins = self.pinned.lock().unwrap();
                for &msg_id in chunk {
                    blobs.remove(&(channel.channel_id, msg_id));
                    captions.remove(&(channel.channel_id, msg_id));
                    if let Some(list) = pins.get_mut(&channel.channel_id) {
                        list.retain(|&id| id != msg_id);
                    }
                    deleted += 1;
                }
            }
            Ok(deleted)
        })
    }

    fn unpin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.unpin_calls.lock().unwrap() += 1;
            if let Some(list) = self.pinned.lock().unwrap().get_mut(&channel.channel_id) {
                list.retain(|&id| id != message_id);
            }
            Ok(())
        })
    }

    fn list_snapshot_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        let prefix = caption_prefix.to_owned();
        Box::pin(async move {
            let pins: HashSet<i64> = self
                .pinned
                .lock()
                .unwrap()
                .get(&channel.channel_id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let blobs = self.blobs.lock().unwrap();
            let captions = self.captions.lock().unwrap();
            let mut list = Vec::new();
            for (&(ch_id, msg_id), cap) in captions.iter() {
                if ch_id == channel.channel_id && cap.starts_with(&prefix) {
                    let size_bytes = blobs.get(&(ch_id, msg_id)).map_or(0, |b| b.len() as u64);
                    list.push(SnapshotMessageRef {
                        channel_id: ch_id,
                        message_id: msg_id,
                        caption: cap.clone(),
                        size_bytes,
                        is_pinned: pins.contains(&msg_id),
                    });
                }
            }
            list.sort_by_key(|a| std::cmp::Reverse(a.message_id));
            Ok(list)
        })
    }
}

impl MockBlobTransport {
    fn read_mock_slice(
        &self,
        channel_id: i64,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, TelegramError> {
        let blobs = self.blobs.lock().unwrap();
        let data = blobs
            .get(&(channel_id, message_id))
            .ok_or(TelegramError::ChannelNotFound)?;
        let start = usize::try_from(offset)
            .map_err(|_| TelegramError::Transport("offset overflow".to_owned()))?;
        if start >= data.len() {
            return Ok(Vec::new());
        }
        let end = start.saturating_add(limit).min(data.len());
        Ok(data[start..end].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_params_use_nusadisk_identity() {
        let params = nusadisk_connection_params();
        assert_eq!(params.device_model, "NusaDisk Desktop");
        assert!(
            params.app_version.starts_with("NusaDisk "),
            "unexpected app_version: {}",
            params.app_version
        );
    }

    #[test]
    fn qr_login_url_uses_base64url_without_padding() {
        let url = encode_qr_login_url(&[0xfb, 0xff, 0x00]);
        assert_eq!(url, "tg://login?token=-_8A");
    }

    #[test]
    fn auth_challenge_debug_redacts_qr_token() {
        let challenge = AuthChallenge::QrCodeReady {
            login_url: "tg://login?token=SECRET123".to_owned(),
            expires_at: 99,
        };
        let dbg = format!("{challenge:?}");
        assert!(!dbg.contains("SECRET123"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(dbg.contains("expires_at: 99"));
    }

    #[test]
    fn mtproto_download_chunk_limit_respects_4k_and_1mb_rules() {
        assert_eq!(mtproto_download_chunk_limit(0, 17), 4 * 1024);
        assert_eq!(mtproto_download_chunk_limit(0, 123_472), 128 * 1024);
        assert_eq!(mtproto_download_chunk_limit(0, 512 * 1024), 512 * 1024);
        assert_eq!(mtproto_download_chunk_limit(0, 1_048_576), 512 * 1024);
        assert_eq!(mtproto_download_chunk_limit(524_288, 75_712), 128 * 1024);
        // Pastikan semua hasil selalu membagi habis 1 MiB.
        for (off, rem) in [
            (0, 1),
            (0, 4096),
            (0, 65536),
            (0, 100_000),
            (524_288, 524_288),
            (1_044_480, 100_000),
        ] {
            let lim = mtproto_download_chunk_limit(off, rem);
            assert_eq!(lim % 4096, 0);
            assert_eq!(1_048_576 % lim, 0);
            assert!(lim <= 512 * 1024);
        }
    }

    #[tokio::test]
    async fn mock_transport_batches_delete_messages_and_handles_flood_wait() {
        let ch = TelegramChannelInfo {
            channel_id: 42,
            access_hash: 1,
            title: "Test".to_owned(),
        };
        let transport = MockBlobTransport::new();
        let ids: Vec<i64> = (1..=105).collect();
        for &id in &ids {
            transport.seed_blob(ch.channel_id, id, vec![1, 2, 3]);
        }

        transport.fail_next_delete_with_flood_wait(5);
        let err = transport.delete_messages(&ch, &ids).await.unwrap_err();
        assert!(matches!(err, TelegramError::FloodWait { seconds: 5 }));
        assert!(transport.blob_exists(ch.channel_id, 1));

        let deleted = transport.delete_messages(&ch, &ids).await.unwrap();
        assert_eq!(deleted, 105);
        assert_eq!(transport.delete_call_count(), 2);
        assert!(!transport.blob_exists(ch.channel_id, 1));
        assert!(!transport.blob_exists(ch.channel_id, 105));
    }

    #[test]
    fn extract_flood_wait_recognizes_flood_premium_wait_and_standard_flood_wait() {
        let make_rpc = |code: i32, name: &str, value: Option<u32>| grammers_mtsender::RpcError {
            code,
            name: name.to_owned(),
            value,
            caused_by: None,
        };
        assert_eq!(
            extract_flood_wait_secs(&make_rpc(420, "FLOOD_PREMIUM_WAIT", Some(3))),
            Some(3)
        );
        assert_eq!(
            extract_flood_wait_secs(&make_rpc(420, "FLOOD_WAIT", Some(421))),
            Some(421)
        );
        assert_eq!(
            extract_flood_wait_secs(&make_rpc(420, "SLOWMODE_WAIT", Some(10))),
            Some(10)
        );
        assert_eq!(
            extract_flood_wait_secs(&make_rpc(400, "CHANNEL_INVALID", None)),
            None
        );
    }
}
