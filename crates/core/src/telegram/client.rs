//! Transport Telegram sungguhan lewat `grammers`.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use grammers_client::Client;
use grammers_client::client::{LoginToken, PasswordToken, SignInError};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_mtsender::{InvocationError, SenderPool};
use grammers_session::Session as _;
use grammers_session::types::{PeerInfo, UpdateState, UpdatesState};
use grammers_tl_types as tl;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tracing::{debug, info};

use crate::security::ensure_secret_store;
use crate::vault::DEFAULT_UPLOAD_CONNECTIONS;

use super::*;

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
    /// auth key lama) untuk alur login QR / Nomor HP baru. Ditolak lebih dulu bila
    /// sesinya nanti tidak bisa disimpan.
    pub fn connect_fresh(api_id: i32, session_path: PathBuf) -> Result<Self, TelegramError> {
        ensure_secret_store()?;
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
            let mut failure = None;
            while let Some(msg) = search_iter.next().await.unwrap_or_else(|err| {
                failure = Some(err);
                None
            }) {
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
            while let Some(msg) = recent_iter.next().await.unwrap_or_else(|err| {
                failure = Some(err);
                None
            }) {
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

            // Tanpa hasil, pencarian yang gagal tidak boleh dikira "tidak ada".
            if let Some(err) = failure
                && found.is_empty()
            {
                return Err(map_invocation_error(err));
            }

            let mut list: Vec<SnapshotMessageRef> = found.into_values().collect();
            list.sort_by_key(|a| std::cmp::Reverse(a.message_id));
            Ok(list)
        })
    }

    fn list_messages_after<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        after: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelMessage>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let peer = self.resolve_channel_peer(channel, false).await?;
            let mut iter = self.client.iter_messages(peer);
            let mut found = Vec::new();
            while let Some(msg) = iter.next().await.map_err(map_invocation_error)? {
                let id = i64::from(msg.id());
                if id <= after {
                    break;
                }
                found.push(ChannelMessage {
                    id,
                    date: msg.date().as_second(),
                    caption: msg.text().to_owned(),
                });
            }
            found.reverse();
            Ok(found)
        })
    }

    fn existing_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<HashSet<i64>, TelegramError>> + Send + 'a>> {
        let ids: Vec<i32> = message_ids
            .iter()
            .filter_map(|&id| i32::try_from(id).ok())
            .collect();
        Box::pin(async move {
            let peer = self.resolve_channel_peer(channel, false).await?;
            let mut existing = HashSet::new();
            for chunk in ids.chunks(TELEGRAM_DELETE_BATCH_SIZE) {
                let messages = self
                    .client
                    .get_messages_by_id(peer, chunk)
                    .await
                    .map_err(map_invocation_error)?;
                // Pesan yang sudah dihapus bisa kembali sebagai pesan kosong.
                let kept = messages.into_iter().flatten();
                existing.extend(
                    kept.filter(|msg| msg.media().is_some())
                        .map(|msg| i64::from(msg.id())),
                );
            }
            Ok(existing)
        })
    }

    fn server_time<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<i64, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let config = self
                .client
                .invoke(&tl::functions::help::GetConfig {})
                .await
                .map_err(map_invocation_error)?;
            let tl::enums::Config::Config(config) = config;
            Ok(i64::from(config.date))
        })
    }
}

pub(super) fn map_invocation_error(err: InvocationError) -> TelegramError {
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
