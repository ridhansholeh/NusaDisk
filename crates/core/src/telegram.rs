//! Integrasi Telegram MTProto (`grammers` 0.12) dan abstraksi
//! [`BlobTransport`] (beserta [`MockBlobTransport`] untuk pengujian offline).
//!
//! Seluruh sesi MTProto disimpan dalam bentuk JSON terenkripsi **Windows DPAPI**
//! (`telegram.session.dpapi`) — tidak pernah plaintext di disk. Log `tracing`
//! tidak pernah mencetak `api_hash`, kode OTP, password 2FA, atau auth key.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grammers_client::Client;
use grammers_client::client::{LoginToken, PasswordToken, SignInError};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_mtsender::{ConnectionParams, InvocationError, SenderPool};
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

const SESSION_DPAPI_ENTROPY: &[u8] = b"nusadisk-telegram-session-v1";
const MTPROTO_MAX_DOWNLOAD_CHUNK: usize = 512 * 1024;
const FILE_MIGRATE_CODE: i32 = 303;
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

/// Referensi pesan snapshot indeks (`NUSADISK_INDEX_v1`) yang ditemukan di channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMessageRef {
    pub channel_id: i64,
    pub message_id: i64,
    pub caption: String,
    pub size_bytes: u64,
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
    #[error("Telegram FLOOD_WAIT: wait {seconds}s")]
    FloodWait { seconds: u64 },
    #[error("Telegram transport error: {0}")]
    Transport(String),
    #[error("security error: {0}")]
    Security(#[from] SecurityError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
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
        let runner = pool.runner;
        let runner_task = tokio::spawn(async move {
            runner.run().await;
        });

        Ok(Self {
            client,
            session,
            session_path,
            runner_task: AsyncMutex::new(Some(runner_task)),
            login_token: AsyncMutex::new(None),
            password_token: AsyncMutex::new(None),
            location_cache: AsyncMutex::new(HashMap::new()),
        })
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
        let messages = self
            .client
            .get_messages_by_id(channel.to_peer_ref(), &[msg_id_i32])
            .await
            .map_err(map_invocation_error)?;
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

    /// Menutup task background `SenderPoolRunner` secara rapi.
    pub async fn shutdown(&self) {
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
        Box::pin(async move {
            let mut cursor = Cursor::new(ciphertext);
            let uploaded = self
                .client
                .upload_stream(&mut cursor, ciphertext.len(), filename.to_owned())
                .await?;
            let sent = self
                .client
                .send_message(
                    channel.to_peer_ref(),
                    InputMessage::new().document(uploaded),
                )
                .await
                .map_err(map_invocation_error)?;

            debug!(
                message_id = sent.id(),
                cipher_size = ciphertext.len(),
                "uploaded NDKB blob"
            );
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id: i64::from(sent.id()),
                cipher_size: ciphertext.len() as u64,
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
            let mut refreshed = false;
            let mut loc = self
                .resolve_document_location(channel, message_id, false)
                .await?;
            let mut out = Vec::with_capacity(limit);
            let mut remaining = limit;
            let mut current_offset = offset;

            while remaining > 0 {
                let chunk_len = remaining.min(MTPROTO_MAX_DOWNLOAD_CHUNK);
                let req = tl::functions::upload::GetFile {
                    precise: true,
                    cdn_supported: false,
                    location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                        loc.location.clone(),
                    ),
                    offset: i64::try_from(current_offset)
                        .map_err(|_| TelegramError::Transport("offset overflow".to_owned()))?,
                    limit: i32::try_from(chunk_len)
                        .map_err(|_| TelegramError::Transport("limit overflow".to_owned()))?,
                };

                match self.client.invoke_in_dc(loc.dc_id, &req).await {
                    Ok(tl::enums::upload::File::File(file)) => {
                        let read_len = file.bytes.len();
                        out.extend_from_slice(&file.bytes);
                        if read_len == 0 || read_len < chunk_len {
                            break;
                        }
                        current_offset += read_len as u64;
                        remaining -= read_len;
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
            let mut cursor = Cursor::new(ciphertext);
            let uploaded = self
                .client
                .upload_stream(&mut cursor, ciphertext.len(), filename.to_owned())
                .await?;
            let peer = channel.to_peer_ref();
            let sent = self
                .client
                .send_message(peer, InputMessage::new().text(caption).document(uploaded))
                .await
                .map_err(map_invocation_error)?;
            if let Err(err) = self.client.pin_message(peer, sent.id()).await {
                warn!(
                    ?err,
                    message_id = sent.id(),
                    "failed to pin index snapshot message; continuing"
                );
            }
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id: i64::from(sent.id()),
                cipher_size: ciphertext.len() as u64,
            })
        })
    }

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        Box::pin(async move {
            let peer = channel.to_peer_ref();
            if let Ok(Some(pinned)) = self.client.get_pinned_message(peer).await
                && pinned.text().starts_with(caption_prefix)
                && let Some(Media::Document(doc)) = pinned.media()
            {
                return Ok(Some(SnapshotMessageRef {
                    channel_id: channel.channel_id,
                    message_id: i64::from(pinned.id()),
                    caption: pinned.text().to_owned(),
                    size_bytes: doc.size().unwrap_or(0) as u64,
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
}

fn map_invocation_error(err: InvocationError) -> TelegramError {
    match err {
        InvocationError::Rpc(rpc) => {
            if rpc.name == "FLOOD_WAIT" {
                TelegramError::FloodWait {
                    seconds: u64::from(rpc.value.unwrap_or(1)),
                }
            } else if rpc.name == "FILE_REFERENCE_EXPIRED" {
                TelegramError::FileReferenceExpired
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
    captions: Mutex<HashMap<(i64, i64), String>>,
    pinned: Mutex<HashMap<i64, i64>>,
    next_message_id: Mutex<i64>,
    download_calls: Mutex<usize>,
    inject_file_ref_expired_once: Mutex<bool>,
    inject_flood_wait_once: Mutex<Option<u64>>,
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
            captions: Mutex::new(HashMap::new()),
            pinned: Mutex::new(HashMap::new()),
            next_message_id: Mutex::new(1),
            download_calls: Mutex::new(0),
            inject_file_ref_expired_once: Mutex::new(false),
            inject_flood_wait_once: Mutex::new(None),
        }
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada upload berikutnya.
    pub fn fail_next_upload_with_flood_wait(&self, seconds: u64) {
        *self.inject_flood_wait_once.lock().unwrap() = Some(seconds);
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

    fn download_ciphertext_block<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.download_calls.lock().unwrap() += 1;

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
            self.pinned
                .lock()
                .unwrap()
                .insert(channel.channel_id, message_id);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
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
            let pinned_id = self
                .pinned
                .lock()
                .unwrap()
                .get(&channel.channel_id)
                .copied();
            if let Some(msg_id) = pinned_id
                && let Some(cap) = self
                    .captions
                    .lock()
                    .unwrap()
                    .get(&(channel.channel_id, msg_id))
                    .cloned()
                && cap.starts_with(&prefix)
            {
                let size_bytes = self
                    .blobs
                    .lock()
                    .unwrap()
                    .get(&(channel.channel_id, msg_id))
                    .map_or(0, |b| b.len() as u64);
                return Ok(Some(SnapshotMessageRef {
                    channel_id: channel.channel_id,
                    message_id: msg_id,
                    caption: cap,
                    size_bytes,
                }));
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
            self.blobs
                .lock()
                .unwrap()
                .get(&(channel.channel_id, message_id))
                .cloned()
                .ok_or(TelegramError::ChannelNotFound)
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
}
