//! NusaDisk core engine.
//!
//! Menyediakan Runtime Tokio terisolasi (`EngineHandle`), kriptografi `NDKB` v1
//! (`crypto`), database metadata SQLite WAL (`db`), wrapper keamanan lokal
//! Windows DPAPI (`security`), transport MTProto `grammers` 0.12 (`telegram`),
//! pipeline upload/download terenkripsi (`storage`), dan manajemen siklus hidup
//! vault (`vault`).

pub mod crypto;
pub mod db;
pub mod packfile;
pub mod recovery;
pub mod security;
pub mod storage;
pub mod telegram;
pub mod thumbnail;
pub mod transfer;
pub mod vault;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender, bounded, unbounded};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::crypto::{KdfParams, RootKey};
use crate::db::{NodeRecord, TransferDirection, TransferStatus, VaultDb};
use crate::packfile::{
    DEFAULT_PACKFILE_TARGET_BYTES, PACKFILE_FILE_THRESHOLD_BYTES, PackfileInput,
    upload_packfile_batch,
};
use crate::recovery::{
    INDEX_SNAPSHOT_CAPTION_PREFIX, backup_index_snapshot, load_last_snapshot_meta,
    restore_index_snapshot_to_path,
};
use crate::storage::{
    DEFAULT_MAX_BLOB_PLAIN_SIZE, StorageError, download_file_decrypted, upload_file_encrypted,
};
use crate::telegram::{
    AuthChallenge, BlobTransport, GrammersTransport, QrPollOutcome, TelegramChannelInfo,
    TelegramError, TelegramSessionState, clear_session_file,
};
use crate::thumbnail::decrypt_thumbnail;
use crate::transfer::{
    TransferControl, TransferJobView, expand_upload_paths, new_download_job, new_upload_job,
};
use crate::vault::{
    VaultState, default_data_dir, initialize_new_vault, load_channel_info, load_telegram_api_id,
    load_wrapped_root_key, save_channel_info, save_telegram_api_id, unlock_vault_with_passphrase,
    unlock_vault_with_recovery_key,
};

/// Kapasitas default channel perintah dari UI ke engine.
const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// Perintah yang dikirim dari antarmuka desktop ke engine background.
///
/// Implementasi `Debug` meredaksi seluruh field rahasia (`api_hash`, `code`,
/// `password`, `passphrase`, `recovery_key`).
#[derive(Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// Pemeriksaan hidup (liveness) untuk memverifikasi bridge Tokio ↔ GPUI.
    Ping { seq: u64 },
    /// Minta snapshot status engine terkini.
    QueryStatus,
    /// Periksa ulang keaktifan sesi Telegram lokal dan sambungkan otomatis bila valid.
    TelegramReconnect,
    /// Mulai autentikasi Telegram via QR code (polling otomatis di background).
    TelegramStartQrLogin { api_id: i32, api_hash: String },
    /// Batalkan proses polling autentikasi QR code Telegram yang sedang berjalan.
    TelegramCancelQrLogin,
    /// Minta kode OTP Telegram untuk autentikasi pertama.
    TelegramRequestCode {
        api_id: i32,
        api_hash: String,
        phone: String,
    },
    /// Kirim kode OTP Telegram.
    TelegramSubmitCode { code: String },
    /// Kirim password 2FA Telegram.
    TelegramSubmitPassword { password: String },
    /// Minta daftar Private Channel Telegram milik akun.
    TelegramListChannels,
    /// Buat 1 Private Channel Telegram baru sebagai vault arsip.
    TelegramCreateChannel { title: String },
    /// Pilih Private Channel Telegram yang akan digunakan vault.
    TelegramSelectChannel { channel: TelegramChannelInfo },
    /// Inisialisasi vault baru dengan Master Passphrase.
    InitializeVault {
        passphrase: String,
        channel: Option<TelegramChannelInfo>,
    },
    /// Buka kunci vault menggunakan Master Passphrase.
    UnlockWithPassphrase { passphrase: String },
    /// Buka kunci vault menggunakan Recovery Key Base32.
    UnlockWithRecoveryKey { recovery_key: String },
    /// Kunci kembali vault dan hapus `RootKey` dari memori.
    LockVault,
    /// Ambil daftar node aktif di bawah `parent_id`.
    ListNodes { parent_id: Option<String> },
    /// Ambil snapshot Explorer terfilter (kategori + pencarian + breadcrumbs).
    ListNodesFiltered {
        parent_id: Option<String>,
        category: Option<String>,
        search: Option<String>,
    },
    /// Buat folder virtual baru di bawah `parent_id`.
    CreateFolder {
        parent_id: Option<String>,
        name: String,
    },
    /// Ganti nama file/folder virtual.
    RenameNode { node_id: String, new_name: String },
    /// Soft-delete node ke sampah.
    DeleteNode { node_id: String },
    /// Dekripsi dan kirim thumbnail WebP lokal untuk sekumpulan `node_ids`.
    LoadThumbnails { node_ids: Vec<String> },
    /// Masukkan sekumpulan file/folder lokal ke antrean upload terenkripsi.
    EnqueueUploads {
        paths: Vec<PathBuf>,
        parent_id: Option<String>,
    },
    /// Masukkan 1 file vault ke antrean download & verifikasi BLAKE3.
    EnqueueDownload { node_id: String, dest_path: PathBuf },
    /// Jeda job transfer aktif.
    PauseTransfer { job_id: String },
    /// Lanjutkan job transfer yang dijeda.
    ResumeTransfer { job_id: String },
    /// Batalkan job transfer.
    CancelTransfer { job_id: String },
    /// Hapus riwayat job transfer yang sudah selesai/dibatalkan/gagal.
    ClearFinishedTransfers,
    /// Cadangkan snapshot indeks SQLite terenkripsi (`NUSADISK_INDEX_v1`) sekarang.
    BackupIndexNow,
    /// Periksa apakah channel Telegram memiliki snapshot indeks `NUSADISK_INDEX_v1`.
    CheckChannelSnapshot { channel: TelegramChannelInfo },
    /// Pulihkan database SQLite vault dari snapshot indeks ter-pin di channel.
    RestoreFromSnapshot {
        channel: TelegramChannelInfo,
        message_id: i64,
        passphrase: Option<String>,
        recovery_key: Option<String>,
    },
    /// Unggah dan enkripsi satu file lokal ke Private Channel aktif.
    UploadFile {
        local_path: PathBuf,
        parent_id: Option<String>,
    },
    /// Unduh, dekripsi, dan verifikasi hash BLAKE3 satu file ke `dest_path`.
    DownloadFile { node_id: String, dest_path: PathBuf },
    /// Hentikan loop engine secara rapi.
    Shutdown,
}

impl fmt::Debug for EngineCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ping { seq } => f.debug_struct("Ping").field("seq", seq).finish(),
            Self::QueryStatus => f.write_str("QueryStatus"),
            Self::TelegramReconnect => f.write_str("TelegramReconnect"),
            Self::TelegramStartQrLogin { api_id, .. } => f
                .debug_struct("TelegramStartQrLogin")
                .field("api_id", api_id)
                .field("api_hash", &"[REDACTED]")
                .finish(),
            Self::TelegramCancelQrLogin => f.write_str("TelegramCancelQrLogin"),
            Self::TelegramRequestCode { api_id, phone, .. } => f
                .debug_struct("TelegramRequestCode")
                .field("api_id", api_id)
                .field("api_hash", &"[REDACTED]")
                .field("phone", phone)
                .finish(),
            Self::TelegramSubmitCode { .. } => f
                .debug_struct("TelegramSubmitCode")
                .field("code", &"[REDACTED]")
                .finish(),
            Self::TelegramSubmitPassword { .. } => f
                .debug_struct("TelegramSubmitPassword")
                .field("password", &"[REDACTED]")
                .finish(),
            Self::TelegramListChannels => f.write_str("TelegramListChannels"),
            Self::TelegramCreateChannel { title } => f
                .debug_struct("TelegramCreateChannel")
                .field("title", title)
                .finish(),
            Self::TelegramSelectChannel { channel } => f
                .debug_struct("TelegramSelectChannel")
                .field("channel_id", &channel.channel_id)
                .finish(),
            Self::InitializeVault { channel, .. } => f
                .debug_struct("InitializeVault")
                .field("passphrase", &"[REDACTED]")
                .field("channel_set", &channel.is_some())
                .finish(),
            Self::UnlockWithPassphrase { .. } => f
                .debug_struct("UnlockWithPassphrase")
                .field("passphrase", &"[REDACTED]")
                .finish(),
            Self::UnlockWithRecoveryKey { .. } => f
                .debug_struct("UnlockWithRecoveryKey")
                .field("recovery_key", &"[REDACTED]")
                .finish(),
            Self::LockVault => f.write_str("LockVault"),
            Self::ListNodes { parent_id } => f
                .debug_struct("ListNodes")
                .field("parent_id", parent_id)
                .finish(),
            Self::ListNodesFiltered {
                parent_id,
                category,
                search,
            } => f
                .debug_struct("ListNodesFiltered")
                .field("parent_id", parent_id)
                .field("category", category)
                .field("search", search)
                .finish(),
            Self::CreateFolder { parent_id, name } => f
                .debug_struct("CreateFolder")
                .field("parent_id", parent_id)
                .field("name", name)
                .finish(),
            Self::RenameNode { node_id, new_name } => f
                .debug_struct("RenameNode")
                .field("node_id", node_id)
                .field("new_name", new_name)
                .finish(),
            Self::DeleteNode { node_id } => f
                .debug_struct("DeleteNode")
                .field("node_id", node_id)
                .finish(),
            Self::LoadThumbnails { node_ids } => f
                .debug_struct("LoadThumbnails")
                .field("count", &node_ids.len())
                .finish(),
            Self::EnqueueUploads { paths, parent_id } => f
                .debug_struct("EnqueueUploads")
                .field("count", &paths.len())
                .field("parent_id", parent_id)
                .finish(),
            Self::EnqueueDownload { node_id, dest_path } => f
                .debug_struct("EnqueueDownload")
                .field("node_id", node_id)
                .field("dest_path", dest_path)
                .finish(),
            Self::PauseTransfer { job_id } => f
                .debug_struct("PauseTransfer")
                .field("job_id", job_id)
                .finish(),
            Self::ResumeTransfer { job_id } => f
                .debug_struct("ResumeTransfer")
                .field("job_id", job_id)
                .finish(),
            Self::CancelTransfer { job_id } => f
                .debug_struct("CancelTransfer")
                .field("job_id", job_id)
                .finish(),
            Self::ClearFinishedTransfers => f.write_str("ClearFinishedTransfers"),
            Self::BackupIndexNow => f.write_str("BackupIndexNow"),
            Self::CheckChannelSnapshot { channel } => f
                .debug_struct("CheckChannelSnapshot")
                .field("channel_id", &channel.channel_id)
                .finish(),
            Self::RestoreFromSnapshot {
                channel,
                message_id,
                ..
            } => f
                .debug_struct("RestoreFromSnapshot")
                .field("channel_id", &channel.channel_id)
                .field("message_id", message_id)
                .field("passphrase", &"[REDACTED]")
                .field("recovery_key", &"[REDACTED]")
                .finish(),
            Self::UploadFile {
                local_path,
                parent_id,
            } => f
                .debug_struct("UploadFile")
                .field("local_path", local_path)
                .field("parent_id", parent_id)
                .finish(),
            Self::DownloadFile { node_id, dest_path } => f
                .debug_struct("DownloadFile")
                .field("node_id", node_id)
                .field("dest_path", dest_path)
                .finish(),
            Self::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// Snapshot status ringkas engine untuk ditampilkan di antarmuka.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStatus {
    pub channel_connected: bool,
    pub active_bot_workers: usize,
    pub index_synced: bool,
    pub engine_ready: bool,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            channel_connected: false,
            active_bot_workers: 0,
            index_synced: false,
            engine_ready: true,
        }
    }
}

/// Event yang dipancarkan oleh engine background ke antarmuka desktop.
///
/// `VaultInitialized.recovery_key` selalu disamarkan dalam output `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Balasan atas [`EngineCommand::Ping`].
    Pong { seq: u64, uptime_ms: u64 },
    /// Balasan atas [`EngineCommand::QueryStatus`].
    Status(EngineStatus),
    /// Perubahan status siklus hidup vault.
    VaultStateChanged(VaultState),
    /// Perubahan status koneksi / validitas sesi Telegram.
    TelegramSessionChanged {
        state: TelegramSessionState,
        api_id: Option<i32>,
    },
    /// Hasil langkah autentikasi Telegram.
    TelegramAuthUpdated(AuthChallenge),
    /// Daftar Private Channel Telegram yang berhasil diambil.
    TelegramChannelsListed(Vec<TelegramChannelInfo>),
    /// Vault baru berhasil diinisialisasi; `recovery_key` hanya ditampilkan sekali.
    VaultInitialized { recovery_key: String },
    /// Pesan error ramah-pengguna untuk operasi vault/Telegram.
    VaultError { message: String },
    /// Daftar node di bawah `parent_id`.
    NodesListed {
        parent_id: Option<String>,
        nodes: Vec<NodeRecord>,
    },
    /// Snapshot Explorer lengkap (breadcrumb + node terfilter + total node aktif).
    ExplorerSnapshot {
        parent_id: Option<String>,
        breadcrumbs: Vec<NodeRecord>,
        nodes: Vec<NodeRecord>,
        total_active_nodes: usize,
    },
    /// Thumbnail WebP terdekripsi yang siap ditampilkan di Galeri.
    ThumbnailsLoaded {
        items: Vec<(String, u32, u32, Vec<u8>)>,
    },
    /// Pembaruan daftar job antrean transfer.
    TransferQueueUpdated { jobs: Vec<TransferJobView> },
    /// Pembaruan status backup snapshot indeks (`NUSADISK_INDEX_v1`).
    IndexBackupUpdated {
        last_snapshot_at: Option<i64>,
        message_id: Option<i64>,
        in_progress: bool,
    },
    /// Ditemukan snapshot indeks ter-pin di channel saat onboarding/pemulihan.
    ChannelSnapshotFound {
        channel_id: i64,
        message_id: i64,
        caption: String,
    },
    /// Pemulihan vault dari snapshot indeks berhasil.
    SnapshotRestored { node_count: usize },
    /// Transfer file tunggal selesai (beserta hash BLAKE3 hex).
    TransferFinished {
        direction: TransferDirection,
        name: String,
        blake3_hex: String,
        deduplicated: bool,
    },
    /// Menandakan loop engine telah berhenti dengan rapi.
    ShutdownComplete,
}

impl fmt::Debug for EngineEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pong { seq, uptime_ms } => f
                .debug_struct("Pong")
                .field("seq", seq)
                .field("uptime_ms", uptime_ms)
                .finish(),
            Self::Status(s) => f.debug_tuple("Status").field(s).finish(),
            Self::VaultStateChanged(v) => f.debug_tuple("VaultStateChanged").field(v).finish(),
            Self::TelegramSessionChanged { state, api_id } => f
                .debug_struct("TelegramSessionChanged")
                .field("state", state)
                .field("api_id", api_id)
                .finish(),
            Self::TelegramAuthUpdated(a) => f.debug_tuple("TelegramAuthUpdated").field(a).finish(),
            Self::TelegramChannelsListed(c) => f
                .debug_struct("TelegramChannelsListed")
                .field("count", &c.len())
                .finish(),
            Self::VaultInitialized { .. } => f
                .debug_struct("VaultInitialized")
                .field("recovery_key", &"[REDACTED]")
                .finish(),
            Self::VaultError { message } => f
                .debug_struct("VaultError")
                .field("message", message)
                .finish(),
            Self::NodesListed { parent_id, nodes } => f
                .debug_struct("NodesListed")
                .field("parent_id", parent_id)
                .field("count", &nodes.len())
                .finish(),
            Self::ExplorerSnapshot {
                parent_id,
                breadcrumbs,
                nodes,
                total_active_nodes,
            } => f
                .debug_struct("ExplorerSnapshot")
                .field("parent_id", parent_id)
                .field("breadcrumbs", &breadcrumbs.len())
                .field("nodes", &nodes.len())
                .field("total_active_nodes", total_active_nodes)
                .finish(),
            Self::ThumbnailsLoaded { items } => f
                .debug_struct("ThumbnailsLoaded")
                .field("count", &items.len())
                .finish(),
            Self::TransferQueueUpdated { jobs } => f
                .debug_struct("TransferQueueUpdated")
                .field("count", &jobs.len())
                .finish(),
            Self::IndexBackupUpdated {
                last_snapshot_at,
                message_id,
                in_progress,
            } => f
                .debug_struct("IndexBackupUpdated")
                .field("last_snapshot_at", last_snapshot_at)
                .field("message_id", message_id)
                .field("in_progress", in_progress)
                .finish(),
            Self::ChannelSnapshotFound {
                channel_id,
                message_id,
                ..
            } => f
                .debug_struct("ChannelSnapshotFound")
                .field("channel_id", channel_id)
                .field("message_id", message_id)
                .finish(),
            Self::SnapshotRestored { node_count } => f
                .debug_struct("SnapshotRestored")
                .field("node_count", node_count)
                .finish(),
            Self::TransferFinished {
                direction,
                name,
                blake3_hex,
                deduplicated,
            } => f
                .debug_struct("TransferFinished")
                .field("direction", direction)
                .field("name", name)
                .field("blake3_hex", blake3_hex)
                .field("deduplicated", deduplicated)
                .finish(),
            Self::ShutdownComplete => f.write_str("ShutdownComplete"),
        }
    }
}

/// Error yang dihasilkan saat berinteraksi dengan [`EngineHandle`].
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("failed to spawn core Tokio runtime thread: {0}")]
    ThreadSpawn(#[source] std::io::Error),
    #[error("failed to initialize core Tokio runtime: {0}")]
    RuntimeInit(#[source] std::io::Error),
    #[error("core engine command channel is closed")]
    ChannelClosed,
}

/// Handle thread-safe ke background Tokio runtime milik NusaDisk.
///
/// Saat nilai ini di-drop, sinyal [`EngineCommand::Shutdown`] dikirim dan
/// thread background di-join agar tidak meninggalkan task yatim.
pub struct EngineHandle {
    command_tx: Sender<EngineCommand>,
    event_rx: Receiver<EngineEvent>,
    worker_thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Menjalankan runtime Tokio multi-thread di thread khusus bernama
    /// `nusadisk-core-rt` menggunakan direktori data default `%LOCALAPPDATA%\NusaDisk`.
    pub fn start() -> Result<Self, EngineError> {
        Self::start_with_data_dir(default_data_dir())
    }

    /// Menjalankan runtime Tokio dengan direktori data kustom (misal untuk pengujian).
    pub fn start_with_data_dir(data_dir: PathBuf) -> Result<Self, EngineError> {
        Self::start_with_options(data_dir, KdfParams::default())
    }

    pub(crate) fn start_with_options(
        data_dir: PathBuf,
        kdf_params: KdfParams,
    ) -> Result<Self, EngineError> {
        let (command_tx, command_rx) = bounded(COMMAND_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = unbounded();

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), std::io::Error>>(1);

        let worker_thread = thread::Builder::new()
            .name("nusadisk-core-rt".to_string())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                let _ = ready_tx.send(Ok(()));
                runtime.block_on(run_engine_loop(data_dir, kdf_params, command_rx, event_tx));
            })
            .map_err(EngineError::ThreadSpawn)?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                command_tx,
                event_rx,
                worker_thread: Some(worker_thread),
            }),
            Ok(Err(err)) => {
                let _ = worker_thread.join();
                Err(EngineError::RuntimeInit(err))
            }
            Err(_) => {
                let _ = worker_thread.join();
                Err(EngineError::ChannelClosed)
            }
        }
    }

    /// Mengirim perintah ke background engine secara non-blocking.
    pub fn send(&self, command: EngineCommand) -> Result<(), EngineError> {
        self.command_tx
            .try_send(command)
            .map_err(|_| EngineError::ChannelClosed)
    }

    /// Mengembalikan clone receiver event untuk dikonsumsi oleh bridge UI.
    pub fn events(&self) -> Receiver<EngineEvent> {
        self.event_rx.clone()
    }

    /// Menghentikan background engine secara eksplisit dan menunggu thread selesai.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.worker_thread.take() {
            let _ = self.command_tx.try_send(EngineCommand::Shutdown);
            if handle.join().is_err() {
                warn!("core engine worker thread panicked during shutdown");
            }
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum InternalEvent {
    ReconnectFinished {
        generation: u64,
        transport: Option<Arc<GrammersTransport>>,
        state: TelegramSessionState,
    },
    QrAuthorized {
        api_id: i32,
        user_display: String,
    },
    TransferWorkerFinished {
        uploaded_any: bool,
    },
    BackupFinished {
        result: Result<(i64, i64), String>,
    },
    RestoreFinished {
        channel: TelegramChannelInfo,
        result: Result<(RootKey, usize), String>,
    },
}

struct EngineContext {
    db: Option<VaultDb>,
    db_path: PathBuf,
    session_path: PathBuf,
    kdf_params: KdfParams,
    root_key: Option<RootKey>,
    channel: Option<TelegramChannelInfo>,
    api_id: Option<i32>,
    pending_auth_api_id: Option<i32>,
    session_state: TelegramSessionState,
    transport: Option<Arc<GrammersTransport>>,
    qr_poll_task: Option<tokio::task::JoinHandle<()>>,
    reconnect_gen: u64,
    reconnect_task: Option<tokio::task::JoinHandle<()>>,
    transfer_control: TransferControl,
    transfer_task: Option<tokio::task::JoinHandle<()>>,
    backup_in_progress: bool,
    backup_pending: bool,
    last_filter: (Option<String>, Option<String>, Option<String>),
    status: EngineStatus,
}

impl EngineContext {
    fn cancel_qr_poll(&mut self) {
        if let Some(handle) = self.qr_poll_task.take() {
            handle.abort();
        }
    }

    fn cancel_reconnect(&mut self) {
        self.reconnect_gen = self.reconnect_gen.wrapping_add(1);
        if let Some(handle) = self.reconnect_task.take() {
            handle.abort();
        }
    }

    fn cancel_transfer_worker(&mut self) {
        if let Some(handle) = self.transfer_task.take() {
            handle.abort();
        }
    }

    async fn emit_explorer_snapshot(
        &self,
        parent_id: Option<String>,
        category: Option<String>,
        search: Option<String>,
        event_tx: &Sender<EngineEvent>,
    ) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let breadcrumbs = parent_id
            .as_deref()
            .and_then(|pid| db.list_ancestors(pid).ok())
            .unwrap_or_default();
        let nodes = match db.list_nodes_filtered(
            parent_id.as_deref(),
            category.as_deref(),
            search.as_deref(),
        ) {
            Ok(n) => n,
            Err(err) => {
                let _ = emit(
                    event_tx,
                    EngineEvent::VaultError {
                        message: err.to_string(),
                    },
                )
                .await;
                return;
            }
        };
        let total_active_nodes = db.count_active_nodes().unwrap_or(0);
        let _ = emit(
            event_tx,
            EngineEvent::ExplorerSnapshot {
                parent_id,
                breadcrumbs,
                nodes,
                total_active_nodes,
            },
        )
        .await;
    }

    async fn emit_transfer_queue(&self, event_tx: &Sender<EngineEvent>) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        if let Ok(records) = db.list_transfer_jobs(100) {
            let jobs = records.iter().map(TransferJobView::from).collect();
            let _ = emit(event_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
        }
    }

    async fn spawn_backup_if_ready(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if self.backup_in_progress {
            self.backup_pending = true;
            return;
        }
        let (Some(root_key), Some(channel), Some(transport)) = (
            self.root_key.as_ref(),
            self.channel.clone(),
            self.transport.clone(),
        ) else {
            return;
        };
        self.backup_pending = false;
        let key_bytes = *root_key.as_bytes();
        let db_path = self.db_path.clone();
        self.backup_in_progress = true;
        let (last_at, last_msg) = self
            .db
            .as_ref()
            .map(load_last_snapshot_meta)
            .unwrap_or((None, None));
        let _ = emit(
            event_tx,
            EngineEvent::IndexBackupUpdated {
                last_snapshot_at: last_at,
                message_id: last_msg,
                in_progress: true,
            },
        )
        .await;
        let tx = internal_tx.clone();
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("nusadisk-backup".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let rk = RootKey::from_bytes(key_bytes);
                let result = rt_handle.block_on(async move {
                    match VaultDb::open(&db_path) {
                        Ok(db) => backup_index_snapshot(
                            &db,
                            transport.as_ref(),
                            &rk,
                            &channel,
                            unix_now(),
                        )
                        .await
                        .map(|out| (out.created_at, out.message_id))
                        .map_err(|e| e.to_string()),
                        Err(err) => Err(err.to_string()),
                    }
                });
                let _ = tx.send_blocking(InternalEvent::BackupFinished { result });
            })
            .ok();
    }

    async fn start_transfer_worker_if_idle(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if self
            .transfer_task
            .as_ref()
            .is_some_and(|h| !h.is_finished())
        {
            return;
        }
        let (Some(root_key), Some(channel), Some(transport)) = (
            self.root_key.as_ref(),
            self.channel.clone(),
            self.transport.clone(),
        ) else {
            return;
        };
        let key_bytes = *root_key.as_bytes();
        let db_path = self.db_path.clone();
        let control = self.transfer_control.clone();
        let worker_event_tx = event_tx.clone();
        let worker_internal_tx = internal_tx.clone();

        let rt_handle = tokio::runtime::Handle::current();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("nusadisk-transfer".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let rk = RootKey::from_bytes(key_bytes);
                let uploaded_any = rt_handle.block_on(run_transfer_worker(
                    db_path,
                    rk,
                    channel,
                    transport,
                    control,
                    worker_event_tx,
                ));
                let _ = worker_internal_tx
                    .send_blocking(InternalEvent::TransferWorkerFinished { uploaded_any });
                let _ = done_tx.send(());
            });
        if spawned.is_ok() {
            self.transfer_task = Some(tokio::spawn(async move {
                let _ = done_rx.await;
            }));
        }
    }

    async fn replace_transport(&mut self, next: Arc<GrammersTransport>) {
        if let Some(prev) = self.transport.replace(next) {
            prev.shutdown().await;
        }
    }

    async fn mark_authorized(
        &mut self,
        api_id: Option<i32>,
        user_display: String,
        event_tx: &Sender<EngineEvent>,
    ) {
        if let Some(id) = api_id {
            self.api_id = Some(id);
            if let Some(db) = self.db.as_ref()
                && let Err(err) = save_telegram_api_id(db, id)
            {
                warn!(?err, "failed to persist telegram_api_id in vault_meta");
            }
        }
        self.pending_auth_api_id = None;
        self.session_state = TelegramSessionState::Connected {
            user_display: Some(user_display),
        };
        self.status.channel_connected = self.channel.is_some();
        let _ = emit(
            event_tx,
            EngineEvent::TelegramSessionChanged {
                state: self.session_state.clone(),
                api_id: self.api_id,
            },
        )
        .await;
        let _ = emit(event_tx, EngineEvent::Status(self.status.clone())).await;
    }

    async fn spawn_session_check(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        self.cancel_reconnect();
        if self.transport.is_some()
            && matches!(self.session_state, TelegramSessionState::Connected { .. })
        {
            return;
        }

        let has_session_file = self.session_path.exists();
        let has_channel = self.channel.is_some();
        if !has_session_file && !has_channel {
            return;
        }

        let Some(api_id) = self.api_id.filter(|_| has_session_file) else {
            self.session_state = TelegramSessionState::SessionRevoked;
            self.status.channel_connected = false;
            let _ = emit(
                event_tx,
                EngineEvent::TelegramSessionChanged {
                    state: self.session_state.clone(),
                    api_id: self.api_id,
                },
            )
            .await;
            let _ = emit(event_tx, EngineEvent::Status(self.status.clone())).await;
            return;
        };

        self.session_state = TelegramSessionState::Connecting;
        let _ = emit(
            event_tx,
            EngineEvent::TelegramSessionChanged {
                state: self.session_state.clone(),
                api_id: self.api_id,
            },
        )
        .await;

        let generation = self.reconnect_gen;
        let session_path = self.session_path.clone();
        let tx = internal_tx.clone();
        self.reconnect_task = Some(tokio::spawn(async move {
            let transport = match GrammersTransport::connect(api_id, session_path.clone()) {
                Ok(t) => Arc::new(t),
                Err(err) => {
                    warn!(?err, "failed to initialize Telegram reconnect transport");
                    let _ = tx
                        .send(InternalEvent::ReconnectFinished {
                            generation,
                            transport: None,
                            state: TelegramSessionState::Disconnected,
                        })
                        .await;
                    return;
                }
            };

            match transport.verify_session().await {
                Ok(TelegramSessionState::Connected { user_display }) => {
                    info!("Telegram session verified and reconnected");
                    let _ = tx
                        .send(InternalEvent::ReconnectFinished {
                            generation,
                            transport: Some(transport),
                            state: TelegramSessionState::Connected { user_display },
                        })
                        .await;
                }
                Ok(TelegramSessionState::SessionRevoked) => {
                    warn!("Telegram session was revoked; clearing local session file");
                    transport.shutdown().await;
                    clear_session_file(&session_path);
                    let _ = tx
                        .send(InternalEvent::ReconnectFinished {
                            generation,
                            transport: None,
                            state: TelegramSessionState::SessionRevoked,
                        })
                        .await;
                }
                Ok(other) => {
                    transport.shutdown().await;
                    let _ = tx
                        .send(InternalEvent::ReconnectFinished {
                            generation,
                            transport: None,
                            state: other,
                        })
                        .await;
                }
                Err(err) => {
                    warn!(?err, "Telegram auto-reconnect failed");
                    transport.shutdown().await;
                    let _ = tx
                        .send(InternalEvent::ReconnectFinished {
                            generation,
                            transport: None,
                            state: TelegramSessionState::Disconnected,
                        })
                        .await;
                }
            }
        }));
    }

    fn current_vault_state(&self) -> VaultState {
        let Some(db) = self.db.as_ref() else {
            return VaultState::NeedsOnboarding;
        };
        if let Some(_rk) = self.root_key.as_ref() {
            let node_count = db.count_active_nodes().unwrap_or(0);
            return VaultState::Unlocked {
                channel: self.channel.clone(),
                node_count,
            };
        }
        if matches!(load_wrapped_root_key(db), Ok(Some(_))) {
            return VaultState::Locked {
                channel_title: self.channel.as_ref().map(|c| c.title.clone()),
            };
        }
        VaultState::NeedsOnboarding
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

async fn emit(event_tx: &Sender<EngineEvent>, event: EngineEvent) -> bool {
    event_tx.send(event).await.is_ok()
}

async fn run_engine_loop(
    data_dir: PathBuf,
    kdf_params: KdfParams,
    command_rx: Receiver<EngineCommand>,
    event_tx: Sender<EngineEvent>,
) {
    let started_at = Instant::now();
    let _ = std::fs::create_dir_all(&data_dir);
    let db_path = data_dir.join("vault.db");
    let session_path = data_dir.join("telegram.session.dpapi");

    let db = match VaultDb::open(&db_path) {
        Ok(db) => Some(db),
        Err(err) => {
            warn!(?err, "failed to open vault SQLite database");
            None
        }
    };
    let channel = db
        .as_ref()
        .and_then(|d| load_channel_info(d).ok().flatten());
    let api_id = db
        .as_ref()
        .and_then(|d| load_telegram_api_id(d).ok().flatten());
    let (internal_tx, internal_rx) = unbounded::<InternalEvent>();
    if let Some(ref d) = db {
        let _ = d.reset_interrupted_jobs_to_queued(unix_now());
    }
    let (last_snap_at, last_snap_msg) = db
        .as_ref()
        .map(load_last_snapshot_meta)
        .unwrap_or((None, None));
    let mut ctx = EngineContext {
        db,
        db_path,
        session_path,
        kdf_params,
        root_key: None,
        channel,
        api_id,
        pending_auth_api_id: None,
        session_state: TelegramSessionState::Disconnected,
        transport: None,
        qr_poll_task: None,
        reconnect_gen: 0,
        reconnect_task: None,
        transfer_control: TransferControl::new(),
        transfer_task: None,
        backup_in_progress: false,
        backup_pending: false,
        last_filter: (None, Some("all".to_owned()), None),
        status: EngineStatus::default(),
    };

    info!("nusadisk-core Tokio engine started");
    let initial_vault_state = ctx.current_vault_state();
    let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
    let _ = emit(
        &event_tx,
        EngineEvent::VaultStateChanged(initial_vault_state.clone()),
    )
    .await;
    if last_snap_at.is_some() || last_snap_msg.is_some() {
        let _ = emit(
            &event_tx,
            EngineEvent::IndexBackupUpdated {
                last_snapshot_at: last_snap_at,
                message_id: last_snap_msg,
                in_progress: false,
            },
        )
        .await;
    }
    ctx.emit_transfer_queue(&event_tx).await;

    if matches!(initial_vault_state, VaultState::Locked { .. }) {
        ctx.spawn_session_check(&internal_tx, &event_tx).await;
    }

    loop {
        let command = tokio::select! {
            internal = internal_rx.recv() => {
                if let Ok(event) = internal {
                    match event {
                        InternalEvent::ReconnectFinished {
                            generation,
                            transport,
                            state,
                        } => {
                            if generation != ctx.reconnect_gen {
                                if let Some(stale) = transport {
                                    stale.shutdown().await;
                                }
                                continue;
                            }
                            ctx.reconnect_task = None;
                            if let Some(next_transport) = transport {
                                ctx.replace_transport(next_transport).await;
                            }
                            ctx.session_state = state;
                            ctx.status.channel_connected = matches!(
                                ctx.session_state,
                                TelegramSessionState::Connected { .. }
                            ) && ctx.channel.is_some();
                            let _ = emit(
                                &event_tx,
                                EngineEvent::TelegramSessionChanged {
                                    state: ctx.session_state.clone(),
                                    api_id: ctx.api_id,
                                },
                            )
                            .await;
                            let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
                        }
                        InternalEvent::QrAuthorized {
                            api_id,
                            user_display,
                        } => {
                            ctx.mark_authorized(Some(api_id), user_display, &event_tx)
                                .await;
                        }
                        InternalEvent::TransferWorkerFinished { uploaded_any } => {
                            ctx.transfer_task = None;
                            ctx.emit_transfer_queue(&event_tx).await;
                            let (p, c, s) = ctx.last_filter.clone();
                            ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                            if uploaded_any {
                                ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
                            }
                        }
                        InternalEvent::BackupFinished { result } => {
                            ctx.backup_in_progress = false;
                            match result {
                                Ok((at, msg_id)) => {
                                    ctx.status.index_synced = true;
                                    let _ = emit(
                                        &event_tx,
                                        EngineEvent::IndexBackupUpdated {
                                            last_snapshot_at: Some(at),
                                            message_id: Some(msg_id),
                                            in_progress: false,
                                        },
                                    )
                                    .await;
                                    let _ =
                                        emit(&event_tx, EngineEvent::Status(ctx.status.clone()))
                                            .await;
                                }
                                Err(message) => {
                                    warn!(?message, "index backup snapshot failed");
                                    let (last_at, last_msg) = ctx
                                        .db
                                        .as_ref()
                                        .map(load_last_snapshot_meta)
                                        .unwrap_or((None, None));
                                    let _ = emit(
                                        &event_tx,
                                        EngineEvent::IndexBackupUpdated {
                                            last_snapshot_at: last_at,
                                            message_id: last_msg,
                                            in_progress: false,
                                        },
                                    )
                                    .await;
                                    let _ =
                                        emit(&event_tx, EngineEvent::VaultError { message }).await;
                                }
                            }
                            if ctx.backup_pending {
                                ctx.backup_pending = false;
                                ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
                            }
                        }
                        InternalEvent::RestoreFinished { channel, result } => match result {
                            Ok((root_key, node_count)) => {
                                if let Ok(reopened) = VaultDb::open(&ctx.db_path) {
                                    let _ = save_channel_info(&reopened, &channel);
                                    if let Some(id) = ctx.api_id {
                                        let _ = save_telegram_api_id(&reopened, id);
                                    }
                                    ctx.db = Some(reopened);
                                }
                                ctx.root_key = Some(root_key);
                                ctx.channel = Some(channel);
                                ctx.status.channel_connected = ctx.transport.is_some();
                                ctx.status.index_synced = true;
                                let _ =
                                    emit(&event_tx, EngineEvent::SnapshotRestored { node_count })
                                        .await;
                                let _ = emit(
                                    &event_tx,
                                    EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                                )
                                .await;
                                let _ =
                                    emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
                            }
                            Err(message) => {
                                let _ = emit(&event_tx, EngineEvent::VaultError { message }).await;
                            }
                        },
                    }
                }
                continue;
            }
            cmd = command_rx.recv() => match cmd {
                Ok(c) => c,
                Err(_) => break,
            }
        };

        match command {
            EngineCommand::Ping { seq } => {
                let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                debug!(seq, uptime_ms, "core engine received ping");
                if !emit(&event_tx, EngineEvent::Pong { seq, uptime_ms }).await {
                    break;
                }
            }
            EngineCommand::QueryStatus => {
                if !emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await {
                    break;
                }
            }
            EngineCommand::TelegramReconnect => {
                ctx.spawn_session_check(&internal_tx, &event_tx).await;
            }
            EngineCommand::TelegramStartQrLogin { api_id, api_hash } => {
                ctx.cancel_reconnect();
                ctx.cancel_qr_poll();
                let transport =
                    match GrammersTransport::connect_fresh(api_id, ctx.session_path.clone()) {
                        Ok(t) => Arc::new(t),
                        Err(err) => {
                            let _ = emit(
                                &event_tx,
                                EngineEvent::VaultError {
                                    message: err.to_string(),
                                },
                            )
                            .await;
                            continue;
                        }
                    };
                ctx.pending_auth_api_id = Some(api_id);
                ctx.replace_transport(Arc::clone(&transport)).await;

                let poll_event_tx = event_tx.clone();
                let poll_internal_tx = internal_tx.clone();
                let poll_transport = Arc::clone(&transport);
                ctx.qr_poll_task = Some(tokio::spawn(async move {
                    let mut last_url: Option<String> = None;
                    loop {
                        match poll_transport.poll_qr_login(api_id, &api_hash).await {
                            Ok(QrPollOutcome::Pending {
                                login_url,
                                expires_at,
                            }) => {
                                if last_url.as_deref() != Some(login_url.as_str()) {
                                    last_url = Some(login_url.clone());
                                    if !emit(
                                        &poll_event_tx,
                                        EngineEvent::TelegramAuthUpdated(
                                            AuthChallenge::QrCodeReady {
                                                login_url,
                                                expires_at,
                                            },
                                        ),
                                    )
                                    .await
                                    {
                                        break;
                                    }
                                }
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                            Ok(QrPollOutcome::PasswordRequired { hint }) => {
                                let _ = emit(
                                    &poll_event_tx,
                                    EngineEvent::TelegramAuthUpdated(
                                        AuthChallenge::PasswordRequired { hint },
                                    ),
                                )
                                .await;
                                break;
                            }
                            Ok(QrPollOutcome::Authorized { user_display }) => {
                                let _ = poll_internal_tx
                                    .send(InternalEvent::QrAuthorized {
                                        api_id,
                                        user_display: user_display.clone(),
                                    })
                                    .await;
                                let _ = emit(
                                    &poll_event_tx,
                                    EngineEvent::TelegramAuthUpdated(AuthChallenge::Authorized {
                                        user_display,
                                    }),
                                )
                                .await;
                                break;
                            }
                            Err(TelegramError::FloodWait { seconds }) => {
                                if seconds > 60 {
                                    let _ = emit(
                                        &poll_event_tx,
                                        EngineEvent::VaultError {
                                            message: TelegramError::FloodWait { seconds }
                                                .to_string(),
                                        },
                                    )
                                    .await;
                                    break;
                                }
                                tokio::time::sleep(Duration::from_secs(seconds.clamp(1, 30))).await;
                            }
                            Err(TelegramError::Transport(msg))
                                if msg.contains("AUTH_TOKEN_EXPIRED") =>
                            {
                                last_url = None;
                                tokio::time::sleep(Duration::from_secs(1)).await;
                            }
                            Err(err) => {
                                let _ = emit(
                                    &poll_event_tx,
                                    EngineEvent::VaultError {
                                        message: err.to_string(),
                                    },
                                )
                                .await;
                                break;
                            }
                        }
                    }
                }));
            }
            EngineCommand::TelegramCancelQrLogin => {
                ctx.cancel_qr_poll();
            }
            EngineCommand::TelegramRequestCode {
                api_id,
                api_hash,
                phone,
            } => {
                ctx.cancel_reconnect();
                ctx.cancel_qr_poll();
                let transport =
                    match GrammersTransport::connect_fresh(api_id, ctx.session_path.clone()) {
                        Ok(t) => Arc::new(t),
                        Err(err) => {
                            let _ = emit(
                                &event_tx,
                                EngineEvent::VaultError {
                                    message: err.to_string(),
                                },
                            )
                            .await;
                            continue;
                        }
                    };
                match transport.request_login_code(&phone, &api_hash).await {
                    Ok(challenge) => {
                        ctx.pending_auth_api_id = Some(api_id);
                        ctx.replace_transport(transport).await;
                        let _ = emit(&event_tx, EngineEvent::TelegramAuthUpdated(challenge)).await;
                    }
                    Err(err) => {
                        transport.shutdown().await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::TelegramSubmitCode { code } => {
                let Some(transport) = ctx.transport.clone() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "Telegram client is not connected".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match transport.sign_in_with_code(&code).await {
                    Ok(challenge) => {
                        if let AuthChallenge::Authorized { ref user_display } = challenge {
                            ctx.mark_authorized(
                                ctx.pending_auth_api_id,
                                user_display.clone(),
                                &event_tx,
                            )
                            .await;
                        }
                        let _ = emit(&event_tx, EngineEvent::TelegramAuthUpdated(challenge)).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::TelegramSubmitPassword { password } => {
                let Some(transport) = ctx.transport.clone() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "Telegram client is not connected".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match transport.check_password(&password).await {
                    Ok(challenge) => {
                        if let AuthChallenge::Authorized { ref user_display } = challenge {
                            ctx.mark_authorized(
                                ctx.pending_auth_api_id,
                                user_display.clone(),
                                &event_tx,
                            )
                            .await;
                        }
                        let _ = emit(&event_tx, EngineEvent::TelegramAuthUpdated(challenge)).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::TelegramListChannels => {
                let Some(transport) = ctx.transport.clone() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "Telegram client is not connected".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match transport.list_private_channels().await {
                    Ok(channels) => {
                        let _ =
                            emit(&event_tx, EngineEvent::TelegramChannelsListed(channels)).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::TelegramCreateChannel { title } => {
                let Some(transport) = ctx.transport.clone() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "Telegram client is not connected".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match transport.create_private_channel(&title).await {
                    Ok(channel) => {
                        if let Some(db) = ctx.db.as_ref() {
                            let _ = save_channel_info(db, &channel);
                        }
                        ctx.channel = Some(channel.clone());
                        ctx.status.channel_connected = true;
                        let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::TelegramChannelsListed(vec![channel]),
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::TelegramSelectChannel { channel } => {
                if let Some(db) = ctx.db.as_ref()
                    && let Err(err) = save_channel_info(db, &channel)
                {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: err.to_string(),
                        },
                    )
                    .await;
                    continue;
                }
                ctx.channel = Some(channel);
                ctx.status.channel_connected = ctx.transport.is_some();
                let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
                let _ = emit(
                    &event_tx,
                    EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                )
                .await;
            }
            EngineCommand::InitializeVault {
                passphrase,
                channel,
            } => {
                let Some(db) = ctx.db.as_ref() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "database unavailable".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                let effective_channel = channel.or_else(|| ctx.channel.clone());
                match initialize_new_vault(
                    db,
                    &passphrase,
                    effective_channel.as_ref(),
                    ctx.kdf_params,
                ) {
                    Ok((root_key, recovery_key)) => {
                        ctx.root_key = Some(root_key);
                        ctx.channel = effective_channel;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultInitialized {
                                recovery_key: recovery_key.to_string(),
                            },
                        )
                        .await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::UnlockWithPassphrase { passphrase } => {
                let Some(db) = ctx.db.as_ref() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "database unavailable".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match unlock_vault_with_passphrase(db, &passphrase) {
                    Ok(root_key) => {
                        ctx.root_key = Some(root_key);
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                        )
                        .await;
                        if matches!(ctx.session_state, TelegramSessionState::Disconnected) {
                            ctx.spawn_session_check(&internal_tx, &event_tx).await;
                        }
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::UnlockWithRecoveryKey { recovery_key } => {
                let Some(db) = ctx.db.as_ref() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "database unavailable".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match unlock_vault_with_recovery_key(db, &recovery_key) {
                    Ok(root_key) => {
                        ctx.root_key = Some(root_key);
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                        )
                        .await;
                        if matches!(ctx.session_state, TelegramSessionState::Disconnected) {
                            ctx.spawn_session_check(&internal_tx, &event_tx).await;
                        }
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::LockVault => {
                ctx.cancel_transfer_worker();
                ctx.root_key = None;
                let _ = emit(
                    &event_tx,
                    EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                )
                .await;
            }
            EngineCommand::ListNodes { parent_id } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                match db.list_children(parent_id.as_deref()) {
                    Ok(nodes) => {
                        let _ =
                            emit(&event_tx, EngineEvent::NodesListed { parent_id, nodes }).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::ListNodesFiltered {
                parent_id,
                category,
                search,
            } => {
                ctx.last_filter = (parent_id.clone(), category.clone(), search.clone());
                ctx.emit_explorer_snapshot(parent_id, category, search, &event_tx)
                    .await;
            }
            EngineCommand::CreateFolder { parent_id, name } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match db.create_folder(parent_id.as_deref(), trimmed, unix_now()) {
                    Ok(_) => {
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::RenameNode { node_id, new_name } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                match db.rename_node(&node_id, &new_name, unix_now()) {
                    Ok(_) => {
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::DeleteNode { node_id } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                match db.soft_delete_node(&node_id, unix_now()) {
                    Ok(()) => {
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::LoadThumbnails { node_ids } => {
                let (Some(db), Some(root_key)) = (ctx.db.as_ref(), ctx.root_key.as_ref()) else {
                    continue;
                };
                if let Ok(records) = db.list_thumbnails_for_nodes(&node_ids) {
                    let mut items = Vec::with_capacity(records.len());
                    for rec in records {
                        if let Ok(webp) =
                            decrypt_thumbnail(root_key, &rec.node_id, &rec.encrypted_webp)
                        {
                            items.push((rec.node_id, rec.width, rec.height, webp));
                        }
                    }
                    if !items.is_empty() {
                        let _ = emit(&event_tx, EngineEvent::ThumbnailsLoaded { items }).await;
                    }
                }
            }
            EngineCommand::EnqueueUploads { paths, parent_id } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                if ctx.root_key.is_none() || ctx.channel.is_none() || ctx.transport.is_none() {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "vault must be unlocked and connected to Telegram".to_owned(),
                        },
                    )
                    .await;
                    continue;
                }
                let now = unix_now();
                match expand_upload_paths(db, &paths, parent_id.as_deref(), now) {
                    Ok(items) => {
                        for item in &items {
                            let job = new_upload_job(item, now);
                            let _ = db.insert_transfer_job(&job);
                        }
                        ctx.emit_transfer_queue(&event_tx).await;
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                            .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::EnqueueDownload { node_id, dest_path } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                if ctx.root_key.is_none() || ctx.channel.is_none() || ctx.transport.is_none() {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "vault must be unlocked and connected to Telegram".to_owned(),
                        },
                    )
                    .await;
                    continue;
                }
                let size_bytes = db
                    .get_node(&node_id)
                    .ok()
                    .flatten()
                    .map_or(0, |n| n.size_bytes);
                let job = new_download_job(&node_id, &dest_path, size_bytes, unix_now());
                if let Err(err) = db.insert_transfer_job(&job) {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: err.to_string(),
                        },
                    )
                    .await;
                    continue;
                }
                ctx.emit_transfer_queue(&event_tx).await;
                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                    .await;
            }
            EngineCommand::PauseTransfer { job_id } => {
                ctx.transfer_control.pause(&job_id);
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(Some(job)) = db.get_transfer_job(&job_id)
                    && matches!(
                        job.status,
                        TransferStatus::Queued
                            | TransferStatus::Running
                            | TransferStatus::WaitingFlood
                    )
                {
                    let _ = db.update_transfer_job(
                        &job_id,
                        TransferStatus::Paused,
                        job.bytes_done,
                        job.bytes_total,
                        job.resume_state.as_deref(),
                        None,
                        unix_now(),
                    );
                }
                ctx.emit_transfer_queue(&event_tx).await;
            }
            EngineCommand::ResumeTransfer { job_id } => {
                ctx.transfer_control.resume(&job_id);
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(Some(job)) = db.get_transfer_job(&job_id)
                    && matches!(job.status, TransferStatus::Paused | TransferStatus::Failed)
                {
                    let _ = db.update_transfer_job(
                        &job_id,
                        TransferStatus::Queued,
                        job.bytes_done,
                        job.bytes_total,
                        job.resume_state.as_deref(),
                        None,
                        unix_now(),
                    );
                }
                ctx.emit_transfer_queue(&event_tx).await;
                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                    .await;
            }
            EngineCommand::CancelTransfer { job_id } => {
                ctx.transfer_control.cancel(&job_id);
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(Some(job)) = db.get_transfer_job(&job_id)
                    && !matches!(job.status, TransferStatus::Completed)
                {
                    let _ = db.update_transfer_job(
                        &job_id,
                        TransferStatus::Cancelled,
                        job.bytes_done,
                        job.bytes_total,
                        job.resume_state.as_deref(),
                        None,
                        unix_now(),
                    );
                }
                ctx.emit_transfer_queue(&event_tx).await;
            }
            EngineCommand::ClearFinishedTransfers => {
                if let Some(db) = ctx.db.as_ref() {
                    let _ = db.clear_finished_transfer_jobs();
                }
                ctx.emit_transfer_queue(&event_tx).await;
            }
            EngineCommand::BackupIndexNow => {
                ctx.spawn_backup_if_ready(&internal_tx, &event_tx).await;
            }
            EngineCommand::CheckChannelSnapshot { channel } => {
                let Some(transport) = ctx.transport.clone() else {
                    continue;
                };
                let tx = event_tx.clone();
                tokio::spawn(async move {
                    if let Ok(Some(snap)) = transport
                        .find_latest_snapshot(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
                        .await
                    {
                        let _ = tx
                            .send(EngineEvent::ChannelSnapshotFound {
                                channel_id: snap.channel_id,
                                message_id: snap.message_id,
                                caption: snap.caption,
                            })
                            .await;
                    }
                });
            }
            EngineCommand::RestoreFromSnapshot {
                channel,
                message_id,
                passphrase,
                recovery_key,
            } => {
                let Some(transport) = ctx.transport.clone() else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "Telegram client is not connected".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                ctx.cancel_transfer_worker();
                // Tutup handle DB lama sebelum file diganti di Windows.
                ctx.db = None;
                let dest_path = ctx.db_path.clone();
                let tx = internal_tx.clone();
                let ch_clone = channel.clone();
                tokio::spawn(async move {
                    let result = restore_index_snapshot_to_path(
                        transport.as_ref(),
                        &ch_clone,
                        message_id,
                        passphrase.as_deref(),
                        recovery_key.as_deref(),
                        &dest_path,
                    )
                    .await
                    .map_err(|e| e.to_string());
                    let _ = tx
                        .send(InternalEvent::RestoreFinished { channel, result })
                        .await;
                });
            }
            EngineCommand::UploadFile {
                local_path,
                parent_id,
            } => {
                let (Some(db), Some(root_key), Some(channel), Some(transport)) = (
                    ctx.db.as_mut(),
                    ctx.root_key.as_ref(),
                    ctx.channel.as_ref(),
                    ctx.transport.as_deref(),
                ) else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "vault must be unlocked and connected to Telegram".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match upload_file_encrypted(
                    db,
                    transport,
                    root_key,
                    channel,
                    &local_path,
                    parent_id.as_deref(),
                    DEFAULT_MAX_BLOB_PLAIN_SIZE,
                    unix_now(),
                )
                .await
                {
                    Ok(outcome) => {
                        let blake3_hex = blake3::Hash::from_bytes(outcome.blake3_hash)
                            .to_hex()
                            .to_string();
                        let _ = emit(
                            &event_tx,
                            EngineEvent::TransferFinished {
                                direction: TransferDirection::Upload,
                                name: outcome.node.name,
                                blake3_hex,
                                deduplicated: outcome.deduplicated,
                            },
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::DownloadFile { node_id, dest_path } => {
                let (Some(db), Some(root_key), Some(channel), Some(transport)) = (
                    ctx.db.as_ref(),
                    ctx.root_key.as_ref(),
                    ctx.channel.as_ref(),
                    ctx.transport.as_deref(),
                ) else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::VaultError {
                            message: "vault must be unlocked and connected to Telegram".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match download_file_decrypted(
                    db, transport, root_key, channel, &node_id, &dest_path,
                )
                .await
                {
                    Ok(hash) => {
                        let blake3_hex = blake3::Hash::from_bytes(hash).to_hex().to_string();
                        let name = dest_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file")
                            .to_owned();
                        let _ = emit(
                            &event_tx,
                            EngineEvent::TransferFinished {
                                direction: TransferDirection::Download,
                                name,
                                blake3_hex,
                                deduplicated: false,
                            },
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::Shutdown => {
                info!("nusadisk-core Tokio engine shutting down");
                ctx.cancel_transfer_worker();
                ctx.cancel_reconnect();
                ctx.cancel_qr_poll();
                if let Some(transport) = ctx.transport.take() {
                    transport.shutdown().await;
                }
                let _ = emit(&event_tx, EngineEvent::ShutdownComplete).await;
                break;
            }
        }
    }
}

async fn emit_queue_snapshot(db: &VaultDb, event_tx: &Sender<EngineEvent>) {
    if let Ok(records) = db.list_transfer_jobs(100) {
        let jobs = records.iter().map(TransferJobView::from).collect();
        let _ = emit(event_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
    }
}

async fn run_transfer_worker(
    db_path: PathBuf,
    root_key: RootKey,
    channel: TelegramChannelInfo,
    transport: Arc<GrammersTransport>,
    control: TransferControl,
    event_tx: Sender<EngineEvent>,
) -> bool {
    let Ok(mut db) = VaultDb::open(&db_path) else {
        return false;
    };
    let mut uploaded_any = false;

    loop {
        let Ok(records) = db.list_transfer_jobs(100) else {
            break;
        };
        let queued: Vec<_> = records
            .into_iter()
            .filter(|j| j.status == TransferStatus::Queued)
            .collect();
        if queued.is_empty() {
            break;
        }

        let mut small_uploads = Vec::new();
        let mut other_jobs = Vec::new();
        for job in queued {
            if control.is_cancelled(&job.id) {
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Cancelled,
                    job.bytes_done,
                    job.bytes_total,
                    None,
                    None,
                    unix_now(),
                );
                control.clear(&job.id);
                continue;
            }
            if control.is_paused(&job.id) {
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Paused,
                    job.bytes_done,
                    job.bytes_total,
                    None,
                    None,
                    unix_now(),
                );
                continue;
            }
            if job.direction == TransferDirection::Upload
                && job.bytes_total <= PACKFILE_FILE_THRESHOLD_BYTES
            {
                small_uploads.push(job);
            } else {
                other_jobs.push(job);
            }
        }

        if small_uploads.len() >= 2 {
            let started = Instant::now();
            let mut inputs = Vec::with_capacity(small_uploads.len());
            let mut total_bytes = 0u64;
            for job in &small_uploads {
                total_bytes = total_bytes.saturating_add(job.bytes_total);
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Running,
                    0,
                    job.bytes_total,
                    None,
                    None,
                    unix_now(),
                );
                let path = PathBuf::from(&job.local_path);
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file.bin")
                    .to_owned();
                let mime = mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_owned();
                inputs.push(PackfileInput {
                    local_path: path,
                    parent_id: job.target_parent.clone(),
                    file_name,
                    mime_type: Some(mime),
                });
            }
            emit_queue_snapshot(&db, &event_tx).await;

            match upload_packfile_batch(
                &mut db,
                transport.as_ref(),
                &root_key,
                &channel,
                &inputs,
                DEFAULT_PACKFILE_TARGET_BYTES,
                unix_now(),
                |_| {},
            )
            .await
            {
                Ok(outcome) => {
                    let elapsed_ms = started.elapsed().as_millis().max(1) as u64;
                    let _speed = total_bytes.saturating_mul(1000) / elapsed_ms;
                    for job in &small_uploads {
                        let _ = db.update_transfer_job(
                            &job.id,
                            TransferStatus::Completed,
                            job.bytes_total,
                            job.bytes_total,
                            None,
                            None,
                            unix_now(),
                        );
                        control.clear(&job.id);
                    }
                    if outcome.packed_file_count > 0 || outcome.deduplicated_count > 0 {
                        uploaded_any = true;
                    }
                }
                Err(StorageError::Telegram(TelegramError::FloodWait { seconds })) => {
                    let wait = seconds.clamp(1, 60);
                    for job in &small_uploads {
                        let _ = db.update_transfer_job(
                            &job.id,
                            TransferStatus::WaitingFlood,
                            0,
                            job.bytes_total,
                            None,
                            Some(&format!("FLOOD_WAIT {wait}s")),
                            unix_now(),
                        );
                    }
                    emit_queue_snapshot(&db, &event_tx).await;
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    for job in &small_uploads {
                        if !control.is_cancelled(&job.id) && !control.is_paused(&job.id) {
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Queued,
                                0,
                                job.bytes_total,
                                None,
                                None,
                                unix_now(),
                            );
                        }
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    for job in &small_uploads {
                        let _ = db.update_transfer_job(
                            &job.id,
                            TransferStatus::Failed,
                            0,
                            job.bytes_total,
                            None,
                            Some(&msg),
                            unix_now(),
                        );
                        control.clear(&job.id);
                    }
                }
            }
            emit_queue_snapshot(&db, &event_tx).await;
            continue;
        }

        // Single upload atau download diproses satu per satu.
        let mut to_run = small_uploads;
        to_run.extend(other_jobs);
        for job in to_run {
            if control.is_cancelled(&job.id) {
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Cancelled,
                    job.bytes_done,
                    job.bytes_total,
                    None,
                    None,
                    unix_now(),
                );
                control.clear(&job.id);
                emit_queue_snapshot(&db, &event_tx).await;
                continue;
            }
            if control.is_paused(&job.id) {
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Paused,
                    job.bytes_done,
                    job.bytes_total,
                    None,
                    None,
                    unix_now(),
                );
                emit_queue_snapshot(&db, &event_tx).await;
                continue;
            }

            let _ = db.update_transfer_job(
                &job.id,
                TransferStatus::Running,
                0,
                job.bytes_total,
                None,
                None,
                unix_now(),
            );
            emit_queue_snapshot(&db, &event_tx).await;

            let res: Result<(), StorageError> = match job.direction {
                TransferDirection::Upload => {
                    let path = PathBuf::from(&job.local_path);
                    match upload_file_encrypted(
                        &mut db,
                        transport.as_ref(),
                        &root_key,
                        &channel,
                        &path,
                        job.target_parent.as_deref(),
                        DEFAULT_MAX_BLOB_PLAIN_SIZE,
                        unix_now(),
                    )
                    .await
                    {
                        Ok(outcome) => {
                            uploaded_any = true;
                            let blake3_hex = blake3::Hash::from_bytes(outcome.blake3_hash)
                                .to_hex()
                                .to_string();
                            let _ = emit(
                                &event_tx,
                                EngineEvent::TransferFinished {
                                    direction: TransferDirection::Upload,
                                    name: outcome.node.name,
                                    blake3_hex,
                                    deduplicated: outcome.deduplicated,
                                },
                            )
                            .await;
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                TransferDirection::Download => {
                    let Some(ref node_id) = job.node_id else {
                        let _ = db.update_transfer_job(
                            &job.id,
                            TransferStatus::Failed,
                            0,
                            job.bytes_total,
                            None,
                            Some("missing node_id"),
                            unix_now(),
                        );
                        continue;
                    };
                    let dest = PathBuf::from(&job.local_path);
                    match download_file_decrypted(
                        &db,
                        transport.as_ref(),
                        &root_key,
                        &channel,
                        node_id,
                        &dest,
                    )
                    .await
                    {
                        Ok(hash) => {
                            let blake3_hex = blake3::Hash::from_bytes(hash).to_hex().to_string();
                            let name = dest
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("file")
                                .to_owned();
                            let _ = emit(
                                &event_tx,
                                EngineEvent::TransferFinished {
                                    direction: TransferDirection::Download,
                                    name,
                                    blake3_hex,
                                    deduplicated: false,
                                },
                            )
                            .await;
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
            };

            match res {
                Ok(()) => {
                    let _ = db.update_transfer_job(
                        &job.id,
                        TransferStatus::Completed,
                        job.bytes_total,
                        job.bytes_total,
                        None,
                        None,
                        unix_now(),
                    );
                    control.clear(&job.id);
                }
                Err(StorageError::Telegram(TelegramError::FloodWait { seconds })) => {
                    let wait = seconds.clamp(1, 60);
                    let _ = db.update_transfer_job(
                        &job.id,
                        TransferStatus::WaitingFlood,
                        0,
                        job.bytes_total,
                        None,
                        Some(&format!("FLOOD_WAIT {wait}s")),
                        unix_now(),
                    );
                    emit_queue_snapshot(&db, &event_tx).await;
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    if !control.is_cancelled(&job.id) && !control.is_paused(&job.id) {
                        let _ = db.update_transfer_job(
                            &job.id,
                            TransferStatus::Queued,
                            0,
                            job.bytes_total,
                            None,
                            None,
                            unix_now(),
                        );
                    }
                }
                Err(err) => {
                    let _ = db.update_transfer_job(
                        &job.id,
                        TransferStatus::Failed,
                        0,
                        job.bytes_total,
                        None,
                        Some(&err.to_string()),
                        unix_now(),
                    );
                    control.clear(&job.id);
                }
            }
            emit_queue_snapshot(&db, &event_tx).await;
        }
    }

    uploaded_any
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use uuid::Uuid;

    #[test]
    fn ping_and_query_status_round_trip() {
        let dir = std::env::temp_dir().join(format!("nusadisk-engine-ping-{}", Uuid::now_v7()));
        let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
            .expect("engine should start");
        let events = engine.events();

        let initial = events
            .recv_blocking()
            .expect("should receive initial status");
        assert_eq!(initial, EngineEvent::Status(EngineStatus::default()));
        let initial_state = events
            .recv_blocking()
            .expect("should receive initial vault state");
        assert_eq!(
            initial_state,
            EngineEvent::VaultStateChanged(VaultState::NeedsOnboarding)
        );
        assert!(matches!(
            events
                .recv_blocking()
                .expect("should receive initial queue"),
            EngineEvent::TransferQueueUpdated { .. }
        ));

        engine
            .send(EngineCommand::Ping { seq: 42 })
            .expect("ping command should send");
        let pong = events.recv_blocking().expect("should receive pong");
        match pong {
            EngineEvent::Pong { seq, uptime_ms } => {
                assert_eq!(seq, 42);
                assert!(uptime_ms < Duration::from_secs(30).as_millis() as u64);
            }
            other => panic!("expected Pong event, got {other:?}"),
        }

        engine
            .send(EngineCommand::QueryStatus)
            .expect("query status should send");
        let queried = events.recv_blocking().expect("should receive status");
        assert!(matches!(queried, EngineEvent::Status(s) if s.engine_ready));

        engine.shutdown();
        let shutdown = events
            .recv_blocking()
            .expect("should receive shutdown complete");
        assert_eq!(shutdown, EngineEvent::ShutdownComplete);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_onboarding_lock_unlock_lifecycle_and_debug_redaction() {
        let dir =
            std::env::temp_dir().join(format!("nusadisk-engine-lifecycle-{}", Uuid::now_v7()));
        let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
            .expect("engine should start");
        let events = engine.events();

        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::Status(_)
        ));
        assert_eq!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::NeedsOnboarding)
        );
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::TransferQueueUpdated { .. }
        ));

        let qr_cmd = EngineCommand::TelegramStartQrLogin {
            api_id: 12345,
            api_hash: "super-secret-api-hash".to_owned(),
        };
        let qr_dbg = format!("{qr_cmd:?}");
        assert!(!qr_dbg.contains("super-secret-api-hash"));
        assert!(qr_dbg.contains("[REDACTED]"));

        let init_cmd = EngineCommand::InitializeVault {
            passphrase: "super-secret-passphrase".to_owned(),
            channel: None,
        };
        assert!(!format!("{init_cmd:?}").contains("super-secret-passphrase"));
        engine.send(init_cmd).unwrap();

        let recovery_key = match events.recv_blocking().unwrap() {
            EngineEvent::VaultInitialized { recovery_key } => recovery_key,
            other => panic!("expected VaultInitialized, got {other:?}"),
        };
        let redacted_dbg = format!(
            "{:?}",
            EngineEvent::VaultInitialized {
                recovery_key: recovery_key.clone()
            }
        );
        assert!(!redacted_dbg.contains(&recovery_key));
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        ));

        // Lock vault.
        engine.send(EngineCommand::LockVault).unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Locked { .. })
        ));

        // Wrong passphrase rejected.
        engine
            .send(EngineCommand::UnlockWithPassphrase {
                passphrase: "wrong-password".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultError { .. }
        ));

        // Correct passphrase unlocks.
        engine
            .send(EngineCommand::UnlockWithPassphrase {
                passphrase: "super-secret-passphrase".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        ));

        // Lock again, reject foreign Recovery Key, then unlock with real Recovery Key.
        engine.send(EngineCommand::LockVault).unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Locked { .. })
        ));
        let foreign_rk = crate::crypto::format_recovery_key(&RootKey::generate()).to_string();
        engine
            .send(EngineCommand::UnlockWithRecoveryKey {
                recovery_key: foreign_rk,
            })
            .unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultError { .. }
        ));
        engine
            .send(EngineCommand::UnlockWithRecoveryKey { recovery_key })
            .unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        ));

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_vault_without_session_reports_session_revoked_on_startup() {
        let dir = std::env::temp_dir().join(format!("nusadisk-engine-revoked-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = VaultDb::open(&dir.join("vault.db")).unwrap();
        let channel = TelegramChannelInfo {
            channel_id: 1001,
            access_hash: 42,
            title: "Vault Test".to_owned(),
        };
        initialize_new_vault(
            &db,
            "super-secret-passphrase",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();
        drop(db);

        let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
            .expect("engine should start");
        let events = engine.events();

        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::Status(_)
        ));
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::VaultStateChanged(VaultState::Locked { .. })
        ));
        assert!(matches!(
            events.recv_blocking().unwrap(),
            EngineEvent::TransferQueueUpdated { .. }
        ));
        let session_event = events.recv_blocking().unwrap();
        assert_eq!(
            session_event,
            EngineEvent::TelegramSessionChanged {
                state: TelegramSessionState::SessionRevoked,
                api_id: None,
            }
        );

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
