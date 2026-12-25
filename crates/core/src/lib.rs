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
pub mod staging;
pub mod storage;
pub mod telegram;
pub mod thumbnail;
pub mod transfer;
pub mod updater;
pub mod vault;
pub mod workers;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender, bounded, unbounded};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};
pub use zeroize::Zeroizing;

use crate::crypto::{BLOB_ID_LEN, KdfParams, RootKey};
pub use crate::db::VaultStats;
use crate::db::{
    BotWorkerRecord, NodeRecord, TransferDirection, TransferStatus, TrashedNodeRecord, VaultDb,
};
use crate::packfile::{
    DEFAULT_PACKFILE_TARGET_BYTES, PACKFILE_FILE_THRESHOLD_BYTES, PackfileInput,
    upload_packfile_batch_streaming,
};
use crate::recovery::{
    BACKUP_DEBOUNCE_SECS, INDEX_SNAPSHOT_CAPTION_PREFIX, META_PENDING_PIN_MSG_ID,
    backup_index_snapshot_with_retention, load_last_snapshot_meta, restore_index_snapshot_to_path,
};
use crate::staging::{ClaimOutcome, Staging, UPLOAD_DELAY_SECS, UploadClaim, upload_staged_file};
use crate::storage::{
    DEFAULT_MAX_BLOB_PLAIN_SIZE, StorageError, download_file_decrypted,
    download_file_decrypted_with_progress, upload_file_encrypted,
    upload_file_encrypted_with_progress,
};
use crate::telegram::{
    AuthChallenge, BlobTransport, GrammersTransport, QrPollOutcome, TELEGRAM_DELETE_BATCH_SIZE,
    TelegramChannelInfo, TelegramError, TelegramSessionState, clear_session_file,
};
use crate::thumbnail::decrypt_thumbnail;
use crate::transfer::{
    TransferControl, TransferJobView, expand_upload_paths, new_download_job, new_upload_job,
};
pub use crate::updater::{
    APP_VERSION, AUTO_CHECK_COOLDOWN_SECS, InstallMode, UpdateReleaseInfo, UpdateState,
    detect_install_mode, effective_signing_pubkey, launch_verified_update,
};
pub use crate::vault::{
    DEFAULT_CACHE_LIMIT_BYTES, DEFAULT_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS,
    MIN_UPLOAD_CONNECTIONS, VfsSettings,
};
use crate::vault::{
    VaultState, change_vault_passphrase, default_data_dir, export_vault_recovery_key,
    initialize_new_vault, load_channel_info, load_telegram_api_id, load_vfs_settings,
    load_wrapped_root_key, save_channel_info, save_telegram_api_id, save_vfs_settings,
    unlock_vault_with_passphrase, unlock_vault_with_recovery_key,
};
pub use crate::workers::BotWorkerView;
use crate::workers::{BotWorkerPool, MAX_BOT_WORKERS, decrypt_bot_token, encrypt_bot_token};

/// Snapshot sesi baca aktif yang dapat dipakai oleh virtual filesystem (WinFsp).
#[derive(Clone)]
pub struct VaultReadSession {
    pub root_key: Arc<RootKey>,
    pub channel: Option<TelegramChannelInfo>,
    pub transport: Arc<BotWorkerPool>,
}

/// Handle thread-safe bagi `nusadisk-vfs` untuk membaca metadata SQLite lokal
/// dan mengunduh blok ciphertext `NDKB` v1 melalui [`BotWorkerPool`] tanpa
/// memblokir thread UI GPUI.
#[derive(Clone)]
pub struct VaultReadHandle {
    db_path: PathBuf,
    data_dir: PathBuf,
    rt_handle: tokio::runtime::Handle,
    session: Arc<RwLock<Option<VaultReadSession>>>,
    drive_changed: Arc<tokio::sync::Notify>,
    staging: Arc<Staging>,
}

impl VaultReadHandle {
    /// Penampungan file yang ditulis lewat drive virtual.
    pub fn staging(&self) -> &Arc<Staging> {
        &self.staging
    }

    /// Memberi tahu engine bahwa drive virtual mengubah isi database. Panggilan
    /// beruntun digabung, jadi menghapus ribuan file tidak membanjiri engine.
    pub fn notify_drive_changed(&self) {
        self.drive_changed.notify_one();
    }

    pub fn db_path(&self) -> &std::path::Path {
        &self.db_path
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    pub fn rt_handle(&self) -> &tokio::runtime::Handle {
        &self.rt_handle
    }

    pub fn session(&self) -> Option<VaultReadSession> {
        self.session.read().ok().and_then(|g| g.clone())
    }

    pub(crate) fn set_session(&self, next: Option<VaultReadSession>) {
        if let Ok(mut guard) = self.session.write() {
            *guard = next;
        }
    }
}

/// Jeda penggabungan perubahan beruntun dari drive virtual.
const DRIVE_CHANGE_DELAY: Duration = Duration::from_millis(250);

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
    /// Pindahkan sekumpulan node ke folder lain (`None` = root vault).
    MoveNodes {
        node_ids: Vec<String>,
        target_parent_id: Option<String>,
    },
    /// Minta seluruh folder aktif untuk dialog "Pindahkan ke…".
    ListAllFolders,
    /// Soft-delete node ke sampah (beserta seluruh subtree aktif).
    DeleteNode { node_id: String },
    /// Pulihkan node (beserta subtree yang memiliki timestamp sama) dari sampah.
    RestoreNode { node_id: String },
    /// Hapus permanen sekumpulan node (aktif atau sampah) + antrekan hapus blob Telegram.
    PurgeNodes { node_ids: Vec<String> },
    /// Kosongkan seluruh isi sampah secara permanen + antrekan hapus blob Telegram.
    EmptyTrash,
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
    /// Mencoba lagi semua unggahan dari drive virtual yang gagal.
    RetryDriveUploads,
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
    /// Tambahkan Bot Worker admin `readonly` baru (maks 8 bot).
    AddBotWorker {
        display_name: String,
        token: String,
        api_hash: String,
    },
    /// Hapus Bot Worker beserta sesi DPAPI lokalnya.
    RemoveBotWorker { worker_id: String },
    /// Aktifkan/nonaktifkan Bot Worker.
    ToggleBotWorker { worker_id: String, enabled: bool },
    /// Uji koneksi Bot Worker terhadap server Telegram.
    TestBotWorker { worker_id: String },
    /// Minta daftar Bot Worker terkini.
    ListBotWorkers,
    /// Simpan pengaturan virtual drive, cache LRU, dan System Tray.
    SaveVfsSettings { settings: VfsSettings },
    /// Jeda seluruh job transfer aktif/menunggu.
    PauseAllTransfers,
    /// Lanjutkan seluruh job transfer yang dijeda.
    ResumeAllTransfers,
    /// Ganti Master Passphrase dengan me-rewrap `RootKey`.
    ChangePassphrase {
        old_passphrase: Zeroizing<String>,
        new_passphrase: Zeroizing<String>,
    },
    /// Verifikasi Master Passphrase lalu tampilkan Recovery Key.
    ExportRecoveryKey { passphrase: Zeroizing<String> },
    /// Periksa rilis terbaru di GitHub (`force = true` mengabaikan cooldown & skip).
    CheckForUpdates { force: bool },
    /// Unduh dan verifikasi (Minisign Ed25519 + SHA-256) rilis yang dipilih.
    DownloadAndVerifyUpdate { release: UpdateReleaseInfo },
    /// Lewati notifikasi otomatis untuk versi tertentu.
    SkipUpdateVersion { version: String },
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
            Self::MoveNodes {
                node_ids,
                target_parent_id,
            } => f
                .debug_struct("MoveNodes")
                .field("count", &node_ids.len())
                .field("target_parent_id", target_parent_id)
                .finish(),
            Self::ListAllFolders => f.write_str("ListAllFolders"),
            Self::DeleteNode { node_id } => f
                .debug_struct("DeleteNode")
                .field("node_id", node_id)
                .finish(),
            Self::RestoreNode { node_id } => f
                .debug_struct("RestoreNode")
                .field("node_id", node_id)
                .finish(),
            Self::PurgeNodes { node_ids } => f
                .debug_struct("PurgeNodes")
                .field("count", &node_ids.len())
                .finish(),
            Self::EmptyTrash => f.write_str("EmptyTrash"),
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
            Self::RetryDriveUploads => f.write_str("RetryDriveUploads"),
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
            Self::AddBotWorker { display_name, .. } => f
                .debug_struct("AddBotWorker")
                .field("display_name", display_name)
                .field("token", &"[REDACTED]")
                .field("api_hash", &"[REDACTED]")
                .finish(),
            Self::RemoveBotWorker { worker_id } => f
                .debug_struct("RemoveBotWorker")
                .field("worker_id", worker_id)
                .finish(),
            Self::ToggleBotWorker { worker_id, enabled } => f
                .debug_struct("ToggleBotWorker")
                .field("worker_id", worker_id)
                .field("enabled", enabled)
                .finish(),
            Self::TestBotWorker { worker_id } => f
                .debug_struct("TestBotWorker")
                .field("worker_id", worker_id)
                .finish(),
            Self::ListBotWorkers => f.write_str("ListBotWorkers"),
            Self::SaveVfsSettings { settings } => {
                f.debug_tuple("SaveVfsSettings").field(settings).finish()
            }
            Self::PauseAllTransfers => f.write_str("PauseAllTransfers"),
            Self::ResumeAllTransfers => f.write_str("ResumeAllTransfers"),
            Self::ChangePassphrase { .. } => f
                .debug_struct("ChangePassphrase")
                .field("old_passphrase", &"[REDACTED]")
                .field("new_passphrase", &"[REDACTED]")
                .finish(),
            Self::ExportRecoveryKey { .. } => f
                .debug_struct("ExportRecoveryKey")
                .field("passphrase", &"[REDACTED]")
                .finish(),
            Self::CheckForUpdates { force } => f
                .debug_struct("CheckForUpdates")
                .field("force", force)
                .finish(),
            Self::DownloadAndVerifyUpdate { release } => f
                .debug_struct("DownloadAndVerifyUpdate")
                .field("version", &release.version)
                .finish(),
            Self::SkipUpdateVersion { version } => f
                .debug_struct("SkipUpdateVersion")
                .field("version", version)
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
    /// Snapshot Explorer lengkap (breadcrumb + node terfilter + item sampah + ringkasan).
    ExplorerSnapshot {
        parent_id: Option<String>,
        breadcrumbs: Vec<NodeRecord>,
        nodes: Vec<NodeRecord>,
        trashed_items: Vec<TrashedNodeRecord>,
        vault_stats: VaultStats,
        trash_count: usize,
    },
    /// Pemindahan node selesai; `renamed` berisi nama baru item yang bentrok.
    NodesMoved { renamed: Vec<String> },
    /// Pemindahan node ditolak; tidak ada node yang berpindah.
    MoveNodesFailed {
        /// Folder dipindahkan ke dirinya sendiri atau ke subfoldernya.
        into_descendant: bool,
        message: String,
    },
    /// Seluruh folder aktif di vault, terurut menurut nama.
    AllFoldersListed { folders: Vec<NodeRecord> },
    /// Blob orphan yang telah dihapus permanen dari indeks (untuk eviction cache VFS).
    BlobsPurged { blob_ids: Vec<[u8; BLOB_ID_LEN]> },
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
    /// Pembaruan daftar Bot Worker (tanpa token).
    BotWorkersUpdated(Vec<BotWorkerView>),
    /// Bot Worker berhasil ditambahkan dan terhubung.
    BotWorkerAdded {
        display_name: String,
        warning: Option<String>,
    },
    /// Hasil pengujian koneksi satu Bot Worker.
    BotWorkerTested {
        worker_id: String,
        ok: bool,
        message: Option<String>,
    },
    /// Kesalahan saat menambahkan atau memproses Bot Worker.
    BotActionError { message: String },
    /// Pengaturan virtual drive & cache dimuat atau disimpan.
    VfsSettingsLoaded(VfsSettings),
    /// Master Passphrase berhasil diperbarui.
    PassphraseChanged,
    /// Recovery Key berhasil diverifikasi & dibuka untuk ditampilkan.
    RecoveryKeyExported { recovery_key: Zeroizing<String> },
    /// Kesalahan pada operasi keamanan (ganti passphrase / ekspor Recovery Key).
    SecurityActionError { message: String },
    /// Pembaruan status checker/downloader auto-updater.
    UpdateStateChanged(UpdateState),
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
                trashed_items,
                vault_stats,
                trash_count,
            } => f
                .debug_struct("ExplorerSnapshot")
                .field("parent_id", parent_id)
                .field("breadcrumbs", &breadcrumbs.len())
                .field("nodes", &nodes.len())
                .field("trashed_items", &trashed_items.len())
                .field("vault_stats", vault_stats)
                .field("trash_count", trash_count)
                .finish(),
            Self::NodesMoved { renamed } => f
                .debug_struct("NodesMoved")
                .field("renamed", &renamed.len())
                .finish(),
            Self::MoveNodesFailed {
                into_descendant,
                message,
            } => f
                .debug_struct("MoveNodesFailed")
                .field("into_descendant", into_descendant)
                .field("message", message)
                .finish(),
            Self::AllFoldersListed { folders } => f
                .debug_struct("AllFoldersListed")
                .field("count", &folders.len())
                .finish(),
            Self::BlobsPurged { blob_ids } => f
                .debug_struct("BlobsPurged")
                .field("count", &blob_ids.len())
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
            Self::BotWorkersUpdated(workers) => f
                .debug_struct("BotWorkersUpdated")
                .field("count", &workers.len())
                .finish(),
            Self::BotWorkerAdded {
                display_name,
                warning,
            } => f
                .debug_struct("BotWorkerAdded")
                .field("display_name", display_name)
                .field("warning", warning)
                .finish(),
            Self::BotWorkerTested {
                worker_id,
                ok,
                message,
            } => f
                .debug_struct("BotWorkerTested")
                .field("worker_id", worker_id)
                .field("ok", ok)
                .field("message", message)
                .finish(),
            Self::BotActionError { message } => f
                .debug_struct("BotActionError")
                .field("message", message)
                .finish(),
            Self::VfsSettingsLoaded(settings) => {
                f.debug_tuple("VfsSettingsLoaded").field(settings).finish()
            }
            Self::PassphraseChanged => f.write_str("PassphraseChanged"),
            Self::RecoveryKeyExported { .. } => f
                .debug_struct("RecoveryKeyExported")
                .field("recovery_key", &"[REDACTED]")
                .finish(),
            Self::SecurityActionError { message } => f
                .debug_struct("SecurityActionError")
                .field("message", message)
                .finish(),
            Self::UpdateStateChanged(state) => {
                f.debug_tuple("UpdateStateChanged").field(state).finish()
            }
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
    read_handle: VaultReadHandle,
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

        let (ready_tx, ready_rx) =
            std::sync::mpsc::sync_channel::<Result<VaultReadHandle, std::io::Error>>(1);
        let thread_data_dir = data_dir.clone();

        let worker_thread = thread::Builder::new()
            .name("nusadisk-core-rt".to_string())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let worker_threads = std::thread::available_parallelism()
                    .map(|n| n.get().clamp(4, 8))
                    .unwrap_or(4);
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(worker_threads)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                let read_handle = VaultReadHandle {
                    db_path: thread_data_dir.join("vault.db"),
                    data_dir: thread_data_dir.clone(),
                    rt_handle: runtime.handle().clone(),
                    session: Arc::new(RwLock::new(None)),
                    drive_changed: Arc::default(),
                    staging: Arc::new(Staging::new(thread_data_dir.join("staging"))),
                };
                let _ = ready_tx.send(Ok(read_handle.clone()));
                runtime.block_on(run_engine_loop(
                    thread_data_dir,
                    kdf_params,
                    read_handle,
                    command_rx,
                    event_tx,
                ));
            })
            .map_err(EngineError::ThreadSpawn)?;

        match ready_rx.recv() {
            Ok(Ok(read_handle)) => Ok(Self {
                command_tx,
                event_rx,
                read_handle,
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

    /// Mengembalikan handle baca thread-safe untuk lapisan `nusadisk-vfs`.
    pub fn read_handle(&self) -> VaultReadHandle {
        self.read_handle.clone()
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
    /// Isi database diubah lewat drive virtual.
    DriveChanged,
    TransferWorkerFinished {
        uploaded_any: bool,
    },
    TransferJobUploaded,
    BackupDebounceElapsed,
    BackupFinished {
        result: Result<(i64, i64, Option<u64>), String>,
    },
    SnapshotPinRetryElapsed,
    SnapshotPinRetryFinished {
        retry_after_secs: Option<u64>,
    },
    TelegramDeleteDrainFinished {
        deleted: usize,
        remaining: usize,
        retry_after_secs: Option<u64>,
    },
    TelegramDeleteRetryElapsed,
    RestoreFinished {
        channel: TelegramChannelInfo,
        result: Result<(RootKey, usize), String>,
    },
    BotConnected {
        record: BotWorkerRecord,
        transport: Arc<GrammersTransport>,
        source: BotConnectSource,
    },
    BotConnectFailed {
        worker_id: String,
        error: String,
        source: BotConnectSource,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BotConnectSource {
    Add,
    Test,
    Reconnect,
}

struct EngineContext {
    db: Option<VaultDb>,
    data_dir: PathBuf,
    db_path: PathBuf,
    session_path: PathBuf,
    kdf_params: KdfParams,
    root_key: Option<RootKey>,
    channel: Option<TelegramChannelInfo>,
    api_id: Option<i32>,
    pending_auth_api_id: Option<i32>,
    session_state: TelegramSessionState,
    transport: Option<Arc<GrammersTransport>>,
    worker_pool: Arc<BotWorkerPool>,
    bot_transports: HashMap<String, Arc<GrammersTransport>>,
    read_handle: VaultReadHandle,
    qr_poll_task: Option<tokio::task::JoinHandle<()>>,
    reconnect_gen: u64,
    reconnect_task: Option<tokio::task::JoinHandle<()>>,
    transfer_control: TransferControl,
    transfer_wake: Arc<tokio::sync::Notify>,
    transfer_task: Option<tokio::task::JoinHandle<()>>,
    backup_in_progress: bool,
    backup_pending: bool,
    backup_pending_purge_old: bool,
    backup_debounce_task: Option<tokio::task::JoinHandle<()>>,
    pin_retry_in_progress: bool,
    pin_retry_task: Option<tokio::task::JoinHandle<()>>,
    delete_drain_in_progress: bool,
    delete_drain_pending: bool,
    delete_retry_task: Option<tokio::task::JoinHandle<()>>,
    last_filter: (Option<String>, Option<String>, Option<String>),
    vfs_settings: VfsSettings,
    status: EngineStatus,
}

impl EngineContext {
    fn sync_read_handle(&self) {
        if let Some(rk) = self.root_key.as_ref() {
            self.read_handle.set_session(Some(VaultReadSession {
                root_key: Arc::new(RootKey::from_bytes(*rk.as_bytes())),
                channel: self.channel.clone(),
                transport: Arc::clone(&self.worker_pool),
            }));
        } else {
            self.read_handle.set_session(None);
            self.read_handle.staging.lock();
        }
    }

    fn bot_session_path(&self, worker_id: &str) -> PathBuf {
        self.data_dir
            .join("bots")
            .join(format!("bot_{worker_id}.session.dpapi"))
    }

    fn build_bot_worker_views(&self) -> Vec<BotWorkerView> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let Ok(records) = db.list_bot_workers() else {
            return Vec::new();
        };
        let pool_views: HashMap<String, BotWorkerView> = self
            .worker_pool
            .views(unix_now())
            .into_iter()
            .map(|v| (v.id.clone(), v))
            .collect();
        let now = unix_now();
        records
            .into_iter()
            .map(|rec| {
                if let Some(pv) = pool_views.get(&rec.id) {
                    BotWorkerView {
                        id: rec.id,
                        display_name: rec.display_name,
                        bot_user_id: rec.bot_user_id.or(pv.bot_user_id),
                        enabled: rec.enabled,
                        connected: true,
                        in_flight: pv.in_flight,
                        flood_until: pv.flood_until.or(rec.flood_until.filter(|&t| t > now)),
                        last_error: pv.last_error.clone().or(rec.last_error),
                    }
                } else {
                    BotWorkerView {
                        id: rec.id,
                        display_name: rec.display_name,
                        bot_user_id: rec.bot_user_id,
                        enabled: rec.enabled,
                        connected: false,
                        in_flight: 0,
                        flood_until: rec.flood_until.filter(|&t| t > now),
                        last_error: rec.last_error,
                    }
                }
            })
            .collect()
    }

    async fn emit_bot_workers(&mut self, event_tx: &Sender<EngineEvent>) {
        let views = self.build_bot_worker_views();
        self.status.active_bot_workers = self.worker_pool.active_worker_count();
        let _ = emit(event_tx, EngineEvent::BotWorkersUpdated(views)).await;
        let _ = emit(event_tx, EngineEvent::Status(self.status.clone())).await;
    }

    async fn shutdown_all_bots(&mut self) {
        self.worker_pool.clear_workers();
        let bots: Vec<Arc<GrammersTransport>> =
            self.bot_transports.drain().map(|(_, t)| t).collect();
        for bot in bots {
            bot.shutdown().await;
        }
        self.status.active_bot_workers = 0;
    }

    fn spawn_reconnect_bots(&self, internal_tx: &Sender<InternalEvent>) {
        let Some(api_id) = self.api_id else {
            return;
        };
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let Ok(records) = db.list_bot_workers() else {
            return;
        };
        let channel = self.channel.clone();
        for rec in records {
            if !rec.enabled || self.bot_transports.contains_key(&rec.id) {
                continue;
            }
            let session_path = self.bot_session_path(&rec.id);
            if !session_path.exists() {
                continue;
            }
            let tx = internal_tx.clone();
            let ch_opt = channel.clone();
            tokio::spawn(async move {
                let transport = match GrammersTransport::connect(api_id, session_path) {
                    Ok(t) => Arc::new(t),
                    Err(err) => {
                        let _ = tx
                            .send(InternalEvent::BotConnectFailed {
                                worker_id: rec.id,
                                error: err.to_string(),
                                source: BotConnectSource::Reconnect,
                            })
                            .await;
                        return;
                    }
                };
                match transport.verify_session().await {
                    Ok(TelegramSessionState::Connected { .. }) => {
                        if let Some(ref ch) = ch_opt
                            && let Err(err) = transport.verify_channel_access(ch).await
                        {
                            warn!(worker = %rec.display_name, ?err, "bot channel access verification warning");
                        }
                        let _ = tx
                            .send(InternalEvent::BotConnected {
                                record: rec,
                                transport,
                                source: BotConnectSource::Reconnect,
                            })
                            .await;
                    }
                    Ok(TelegramSessionState::SessionRevoked) => {
                        transport.shutdown().await;
                        let _ = tx
                            .send(InternalEvent::BotConnectFailed {
                                worker_id: rec.id,
                                error: "Bot session revoked; remove and re-add token".to_owned(),
                                source: BotConnectSource::Reconnect,
                            })
                            .await;
                    }
                    Ok(_) | Err(_) => {
                        transport.shutdown().await;
                        let _ = tx
                            .send(InternalEvent::BotConnectFailed {
                                worker_id: rec.id,
                                error: "Bot reconnect failed".to_owned(),
                                source: BotConnectSource::Reconnect,
                            })
                            .await;
                    }
                }
            });
        }
    }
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

    fn cancel_backup_debounce(&mut self) {
        if let Some(handle) = self.backup_debounce_task.take() {
            handle.abort();
        }
    }

    fn cancel_delete_retry(&mut self) {
        if let Some(handle) = self.delete_retry_task.take() {
            handle.abort();
        }
    }

    fn cancel_pin_retry(&mut self) {
        if let Some(handle) = self.pin_retry_task.take() {
            handle.abort();
        }
    }

    fn schedule_pin_retry(&mut self, delay_secs: u64, internal_tx: &Sender<InternalEvent>) {
        self.cancel_pin_retry();
        let tx = internal_tx.clone();
        self.pin_retry_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay_secs.max(2))).await;
            let _ = tx.send(InternalEvent::SnapshotPinRetryElapsed).await;
        }));
    }

    fn spawn_pending_snapshot_pin_if_ready(&mut self, internal_tx: &Sender<InternalEvent>) {
        if self.pin_retry_in_progress {
            return;
        }
        if !matches!(self.session_state, TelegramSessionState::Connected { .. }) {
            return;
        }
        let (Some(transport), Some(channel), Some(db)) = (
            self.transport.clone(),
            self.channel.clone(),
            self.db.as_ref(),
        ) else {
            return;
        };
        if db
            .get_meta(META_PENDING_PIN_MSG_ID)
            .ok()
            .flatten()
            .is_none()
        {
            return;
        }
        self.cancel_pin_retry();
        self.pin_retry_in_progress = true;
        let db_path = self.db_path.clone();
        let tx = internal_tx.clone();
        tokio::spawn(async move {
            let target_id_opt = VaultDb::open_existing(&db_path)
                .or_else(|_| VaultDb::open(&db_path))
                .ok()
                .and_then(|db| {
                    let pending_id = db
                        .get_meta(META_PENDING_PIN_MSG_ID)
                        .ok()
                        .flatten()
                        .and_then(|b| b.try_into().ok())
                        .map(i64::from_le_bytes)?;
                    let latest_id = load_last_snapshot_meta(&db).1;
                    Some(
                        latest_id
                            .filter(|&id| id > pending_id)
                            .unwrap_or(pending_id),
                    )
                });
            let retry_after_secs = if let Some(target_id) = target_id_opt {
                match transport.pin_message(&channel, target_id).await {
                    Ok(()) => {
                        if let Ok(db) =
                            VaultDb::open_existing(&db_path).or_else(|_| VaultDb::open(&db_path))
                        {
                            let _ = db.delete_meta(META_PENDING_PIN_MSG_ID);
                        }
                        if let Ok(list) = transport
                            .list_snapshot_messages(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
                            .await
                        {
                            for msg in list
                                .into_iter()
                                .filter(|m| m.message_id != target_id && m.is_pinned)
                                .take(crate::recovery::NORMAL_SNAPSHOT_RETENTION)
                            {
                                if let Err(err) =
                                    transport.unpin_message(&channel, msg.message_id).await
                                {
                                    warn!(
                                        ?err,
                                        message_id = msg.message_id,
                                        "failed to unpin older snapshot during pin retry"
                                    );
                                    break;
                                }
                            }
                        }
                        None
                    }
                    Err(TelegramError::FloodWait { seconds }) => Some(seconds.saturating_add(2)),
                    Err(err) => {
                        warn!(
                            ?err,
                            message_id = target_id,
                            "retrying snapshot pin failed; will retry later"
                        );
                        Some(30)
                    }
                }
            } else {
                None
            };
            let _ = tx
                .send(InternalEvent::SnapshotPinRetryFinished { retry_after_secs })
                .await;
        });
    }

    fn schedule_debounced_backup(&mut self, internal_tx: &Sender<InternalEvent>) {
        self.cancel_backup_debounce();
        let tx = internal_tx.clone();
        self.backup_debounce_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(BACKUP_DEBOUNCE_SECS)).await;
            let _ = tx.send(InternalEvent::BackupDebounceElapsed).await;
        }));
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
        let is_trash = category.as_deref() == Some("trash");
        let (breadcrumbs, nodes, trashed_items) = if is_trash {
            let items = match db.list_trashed_nodes(search.as_deref()) {
                Ok(t) => t,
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
            (Vec::new(), Vec::new(), items)
        } else {
            let bc = parent_id
                .as_deref()
                .and_then(|pid| db.list_ancestors(pid).ok())
                .unwrap_or_default();
            let list = match db.list_nodes_filtered(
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
            (bc, list, Vec::new())
        };
        let vault_stats = load_vault_stats(db);
        let trash_count = db.count_trashed_top_level_nodes().unwrap_or(0);
        let _ = emit(
            event_tx,
            EngineEvent::ExplorerSnapshot {
                parent_id: if is_trash { None } else { parent_id },
                breadcrumbs,
                nodes,
                trashed_items,
                vault_stats,
                trash_count,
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

    async fn spawn_backup_now(
        &mut self,
        purge_old_snapshots: bool,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        self.cancel_backup_debounce();
        if self.backup_in_progress {
            self.backup_pending = true;
            if purge_old_snapshots {
                self.backup_pending_purge_old = true;
            }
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
        self.backup_pending_purge_old = false;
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
                        Ok(db) => backup_index_snapshot_with_retention(
                            &db,
                            transport.as_ref(),
                            &rk,
                            &channel,
                            unix_now(),
                            purge_old_snapshots,
                        )
                        .await
                        .map(|res| {
                            info!(
                                message_id = res.outcome.message_id,
                                pinned = res.pinned,
                                pin_retry_after_secs = ?res.pin_retry_after_secs,
                                unpinned = res.unpinned_count,
                                deleted_old = res.deleted_old_snapshots,
                                queued_old = res.queued_old_snapshots,
                                purge_old_snapshots,
                                "index snapshot backup finished"
                            );
                            (
                                res.outcome.created_at,
                                res.outcome.message_id,
                                res.pin_retry_after_secs,
                            )
                        })
                        .map_err(|e| e.to_string()),
                        Err(err) => Err(err.to_string()),
                    }
                });
                let _ = tx.send_blocking(InternalEvent::BackupFinished { result });
            })
            .ok();
    }

    fn spawn_telegram_delete_drain_if_ready(&mut self, internal_tx: &Sender<InternalEvent>) {
        if self.delete_drain_in_progress {
            self.delete_drain_pending = true;
            return;
        }
        if !matches!(self.session_state, TelegramSessionState::Connected { .. }) {
            return;
        }
        let (Some(transport), Some(channel), Some(db)) = (
            self.transport.clone(),
            self.channel.clone(),
            self.db.as_ref(),
        ) else {
            return;
        };
        if db.count_pending_telegram_deletes().unwrap_or(0) == 0 {
            return;
        }

        self.cancel_delete_retry();
        self.delete_drain_in_progress = true;
        self.delete_drain_pending = false;
        let db_path = self.db_path.clone();
        let tx = internal_tx.clone();
        tokio::spawn(async move {
            let mut deleted_total = 0usize;
            let mut retry_after_secs: Option<u64> = None;

            loop {
                let batch =
                    match VaultDb::open_existing(&db_path).or_else(|_| VaultDb::open(&db_path)) {
                        Ok(db) => db
                            .list_pending_telegram_deletes(TELEGRAM_DELETE_BATCH_SIZE)
                            .unwrap_or_default(),
                        Err(err) => {
                            warn!(?err, "failed to open DB for telegram delete drain");
                            retry_after_secs = Some(30);
                            break;
                        }
                    };
                if batch.is_empty() {
                    break;
                }

                let mut by_channel: HashMap<i64, Vec<i64>> = HashMap::new();
                for item in batch {
                    by_channel
                        .entry(item.channel_id)
                        .or_default()
                        .push(item.message_id);
                }

                let mut hit_error = false;
                for (ch_id, msg_ids) in by_channel {
                    let target_channel = if ch_id == channel.channel_id {
                        channel.clone()
                    } else {
                        TelegramChannelInfo {
                            channel_id: ch_id,
                            access_hash: 0,
                            title: String::new(),
                        }
                    };
                    match transport.delete_messages(&target_channel, &msg_ids).await {
                        Ok(n) => {
                            deleted_total = deleted_total.saturating_add(n);
                            if let Ok(db) = VaultDb::open_existing(&db_path)
                                .or_else(|_| VaultDb::open(&db_path))
                            {
                                let _ = db.remove_pending_telegram_deletes(ch_id, &msg_ids);
                            }
                        }
                        Err(TelegramError::FloodWait { seconds }) => {
                            let err_msg = format!("FLOOD_WAIT {seconds}s");
                            if let Ok(db) = VaultDb::open_existing(&db_path)
                                .or_else(|_| VaultDb::open(&db_path))
                            {
                                let _ = db.record_pending_telegram_delete_error(
                                    ch_id, &msg_ids, &err_msg,
                                );
                            }
                            retry_after_secs = Some(seconds.saturating_add(1).max(2));
                            hit_error = true;
                            break;
                        }
                        Err(err) => {
                            let err_msg = err.to_string();
                            if let Ok(db) = VaultDb::open_existing(&db_path)
                                .or_else(|_| VaultDb::open(&db_path))
                            {
                                let _ = db.record_pending_telegram_delete_error(
                                    ch_id, &msg_ids, &err_msg,
                                );
                            }
                            warn!(?err, count = msg_ids.len(), "telegram delete drain failed");
                            retry_after_secs = Some(30);
                            hit_error = true;
                            break;
                        }
                    }
                }

                if hit_error {
                    break;
                }
            }

            let remaining = VaultDb::open_existing(&db_path)
                .or_else(|_| VaultDb::open(&db_path))
                .ok()
                .and_then(|db| db.count_pending_telegram_deletes().ok())
                .unwrap_or(0);
            let _ = tx
                .send(InternalEvent::TelegramDeleteDrainFinished {
                    deleted: deleted_total,
                    remaining,
                    retry_after_secs,
                })
                .await;
        });
    }

    /// Mengantrekan file baru dari drive virtual yang sudah selesai ditulis.
    async fn queue_drive_uploads(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        let Some(db) = self.db.as_mut() else {
            return;
        };
        let now = unix_now();
        let ready = now - UPLOAD_DELAY_SECS;
        let queued = self.read_handle.staging.queue_uploads(db, ready, now);
        if let Err(err) = &queued {
            warn!(?err, "failed to queue drive uploads");
        }
        if db.has_staged_closed_after(ready).unwrap_or(false) {
            let handle = self.read_handle.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(UPLOAD_DELAY_SECS as u64)).await;
                handle.notify_drive_changed();
            });
        }
        let active = db.has_active_uploads(None).unwrap_or(false);
        if queued.is_ok_and(|count| count > 0) {
            self.emit_transfer_queue(event_tx).await;
        }
        if active {
            self.start_transfer_worker_if_idle(internal_tx, event_tx)
                .await;
        }
    }

    fn pause_transfer(&self, job_id: &str) {
        self.transfer_control.pause(job_id);
        if let Some(db) = self.db.as_ref()
            && let Ok(Some(job)) = db.get_transfer_job(job_id)
            && matches!(
                job.status,
                TransferStatus::Queued | TransferStatus::Running | TransferStatus::WaitingFlood
            )
        {
            let _ = db.update_transfer_job(
                job_id,
                TransferStatus::Paused,
                job.bytes_done,
                job.bytes_total,
                job.resume_state.as_deref(),
                None,
                unix_now(),
            );
        }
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
            self.transfer_wake.notify_one();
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
        let wake = Arc::clone(&self.transfer_wake);
        let worker_pool = Arc::clone(&self.worker_pool);
        let staging = Arc::clone(&self.read_handle.staging);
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
                    worker_pool,
                    staging,
                    control,
                    wake,
                    worker_event_tx,
                    worker_internal_tx.clone(),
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
        next.set_upload_connections(self.vfs_settings.normalized_upload_connections());
        self.worker_pool
            .set_fallback(Some(Arc::clone(&next) as Arc<dyn BlobTransport>));
        if let Some(prev) = self.transport.replace(next) {
            prev.shutdown().await;
        }
        self.sync_read_handle();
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
            return VaultState::Unlocked {
                channel: self.channel.clone(),
                stats: load_vault_stats(db),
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

/// Statistik hanya informatif, jadi kegagalan query tidak boleh menahan UI.
fn load_vault_stats(db: &VaultDb) -> VaultStats {
    db.vault_stats().unwrap_or_else(|err| {
        warn!(?err, "failed to compute vault stats");
        VaultStats::default()
    })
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
    read_handle: VaultReadHandle,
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
    let vfs_settings = db.as_ref().map(load_vfs_settings).unwrap_or_default();
    let (internal_tx, internal_rx) = unbounded::<InternalEvent>();
    let (drive_changed, drive_tx) = (read_handle.drive_changed.clone(), internal_tx.clone());
    tokio::spawn(async move {
        loop {
            drive_changed.notified().await;
            tokio::time::sleep(DRIVE_CHANGE_DELAY).await;
            if drive_tx.send(InternalEvent::DriveChanged).await.is_err() {
                break;
            }
        }
    });
    let mut db = db;
    if let Some(d) = db.as_mut() {
        let now = unix_now();
        let _ = d.reset_interrupted_jobs_to_queued(now);
        let recovered = read_handle
            .staging
            .recover(d, now)
            .and_then(|()| read_handle.staging.queue_uploads(d, now, now));
        if let Err(err) = recovered {
            warn!(?err, "failed to restore pending drive uploads");
        }
    }
    let (last_snap_at, last_snap_msg) = db
        .as_ref()
        .map(load_last_snapshot_meta)
        .unwrap_or((None, None));
    let mut ctx = EngineContext {
        db,
        data_dir,
        db_path,
        session_path,
        kdf_params,
        root_key: None,
        channel,
        api_id,
        pending_auth_api_id: None,
        session_state: TelegramSessionState::Disconnected,
        transport: None,
        worker_pool: Arc::new(BotWorkerPool::new()),
        bot_transports: HashMap::new(),
        read_handle,
        qr_poll_task: None,
        reconnect_gen: 0,
        reconnect_task: None,
        transfer_control: TransferControl::new(),
        transfer_wake: Arc::new(tokio::sync::Notify::new()),
        transfer_task: None,
        backup_in_progress: false,
        backup_pending: false,
        backup_pending_purge_old: false,
        backup_debounce_task: None,
        pin_retry_in_progress: false,
        pin_retry_task: None,
        delete_drain_in_progress: false,
        delete_drain_pending: false,
        delete_retry_task: None,
        last_filter: (None, Some("all".to_owned()), None),
        vfs_settings: vfs_settings.clone(),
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
    let _ = emit(&event_tx, EngineEvent::VfsSettingsLoaded(vfs_settings)).await;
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
    let _ = emit(
        &event_tx,
        EngineEvent::BotWorkersUpdated(ctx.build_bot_worker_views()),
    )
    .await;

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
                                ctx.spawn_reconnect_bots(&internal_tx);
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
                            if matches!(ctx.session_state, TelegramSessionState::Connected { .. }) {
                                ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                                ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
                            }
                            ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                .await;
                        }
                        InternalEvent::QrAuthorized {
                            api_id,
                            user_display,
                        } => {
                            ctx.mark_authorized(Some(api_id), user_display, &event_tx)
                                .await;
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
                            ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                .await;
                        }
                        InternalEvent::TransferJobUploaded => {
                            let (p, c, s) = ctx.last_filter.clone();
                            ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        }
                        InternalEvent::DriveChanged => {
                            // Folder yang sedang dibuka bisa saja ikut terhapus.
                            let (parent, category, search) = ctx.last_filter.clone();
                            let parent = parent.filter(|id| {
                                ctx.db
                                    .as_ref()
                                    .is_some_and(|db| matches!(db.get_node(id), Ok(Some(_))))
                            });
                            ctx.last_filter.0 = parent.clone();
                            ctx.emit_explorer_snapshot(parent, category, search, &event_tx)
                                .await;
                            ctx.queue_drive_uploads(&internal_tx, &event_tx).await;
                            ctx.schedule_debounced_backup(&internal_tx);
                        }
                        InternalEvent::TransferWorkerFinished { uploaded_any } => {
                            ctx.transfer_task = None;
                            ctx.emit_transfer_queue(&event_tx).await;
                            let (p, c, s) = ctx.last_filter.clone();
                            ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                            if uploaded_any {
                                ctx.schedule_debounced_backup(&internal_tx);
                            }
                            if let Some(db) = ctx.db.as_ref()
                                && db
                                    .list_transfer_jobs(100)
                                    .ok()
                                    .is_some_and(|jobs| {
                                        jobs.iter().any(|j| j.status == TransferStatus::Queued)
                                    })
                            {
                                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                    .await;
                            }
                        }
                        InternalEvent::BackupDebounceElapsed => {
                            ctx.backup_debounce_task = None;
                            ctx.spawn_backup_now(false, &internal_tx, &event_tx).await;
                        }
                        InternalEvent::BackupFinished { result } => {
                            ctx.backup_in_progress = false;
                            match result {
                                Ok((at, msg_id, pin_retry_after_secs)) => {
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
                                    if let Some(delay) = pin_retry_after_secs {
                                        ctx.schedule_pin_retry(delay, &internal_tx);
                                    } else {
                                        ctx.cancel_pin_retry();
                                    }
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
                                let purge_old = ctx.backup_pending_purge_old;
                                ctx.backup_pending = false;
                                ctx.backup_pending_purge_old = false;
                                ctx.spawn_backup_now(purge_old, &internal_tx, &event_tx)
                                    .await;
                            }
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                        }
                        InternalEvent::SnapshotPinRetryElapsed => {
                            ctx.pin_retry_task = None;
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
                        }
                        InternalEvent::SnapshotPinRetryFinished { retry_after_secs } => {
                            ctx.pin_retry_in_progress = false;
                            if let Some(delay) = retry_after_secs {
                                ctx.schedule_pin_retry(delay, &internal_tx);
                            } else {
                                info!("pending index snapshot pinned successfully");
                            }
                        }
                        InternalEvent::TelegramDeleteDrainFinished {
                            deleted,
                            remaining,
                            retry_after_secs,
                        } => {
                            ctx.delete_drain_in_progress = false;
                            if deleted > 0 {
                                info!(deleted, remaining, "drained pending Telegram deletions");
                            }
                            if ctx.delete_drain_pending {
                                ctx.delete_drain_pending = false;
                                ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            } else if remaining > 0
                                && let Some(delay) = retry_after_secs
                            {
                                ctx.cancel_delete_retry();
                                let tx = internal_tx.clone();
                                ctx.delete_retry_task = Some(tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_secs(delay)).await;
                                    let _ = tx.send(InternalEvent::TelegramDeleteRetryElapsed).await;
                                }));
                            }
                        }
                        InternalEvent::TelegramDeleteRetryElapsed => {
                            ctx.delete_retry_task = None;
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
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
                                ctx.sync_read_handle();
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
                        InternalEvent::BotConnected {
                            record,
                            transport,
                            source,
                        } => {
                            let warning = record.last_error.clone();
                            let worker_id = record.id.clone();
                            let display_name = record.display_name.clone();
                            if let Some(db) = ctx.db.as_ref() {
                                let _ = db.update_bot_worker_status(
                                    &record.id,
                                    None,
                                    warning.as_deref(),
                                );
                            }
                            ctx.worker_pool.upsert_worker(
                                record.id.clone(),
                                record.display_name,
                                record.bot_user_id,
                                record.enabled,
                                Arc::clone(&transport) as Arc<dyn BlobTransport>,
                            );
                            ctx.bot_transports.insert(record.id, transport);
                            ctx.sync_read_handle();
                            ctx.emit_bot_workers(&event_tx).await;
                            match source {
                                BotConnectSource::Add => {
                                    let _ = emit(
                                        &event_tx,
                                        EngineEvent::BotWorkerAdded {
                                            display_name,
                                            warning,
                                        },
                                    )
                                    .await;
                                }
                                BotConnectSource::Test => {
                                    let _ = emit(
                                        &event_tx,
                                        EngineEvent::BotWorkerTested {
                                            worker_id,
                                            ok: warning.is_none(),
                                            message: warning,
                                        },
                                    )
                                    .await;
                                }
                                BotConnectSource::Reconnect => {}
                            }
                        }
                        InternalEvent::BotConnectFailed {
                            worker_id,
                            error,
                            source,
                        } => {
                            if let Some(db) = ctx.db.as_ref() {
                                let _ = db.update_bot_worker_status(
                                    &worker_id,
                                    None,
                                    Some(&error),
                                );
                            }
                            ctx.emit_bot_workers(&event_tx).await;
                            if source == BotConnectSource::Test {
                                let _ = emit(
                                    &event_tx,
                                    EngineEvent::BotWorkerTested {
                                        worker_id,
                                        ok: false,
                                        message: Some(error),
                                    },
                                )
                                .await;
                            }
                        }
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
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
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
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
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
                ctx.sync_read_handle();
                ctx.status.channel_connected = ctx.transport.is_some();
                let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
                let _ = emit(
                    &event_tx,
                    EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                )
                .await;
                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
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
                        ctx.sync_read_handle();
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
                        ctx.sync_read_handle();
                        ctx.spawn_reconnect_bots(&internal_tx);
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                        )
                        .await;
                        if matches!(ctx.session_state, TelegramSessionState::Disconnected) {
                            ctx.spawn_session_check(&internal_tx, &event_tx).await;
                        } else {
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
                            ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                .await;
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
                        ctx.sync_read_handle();
                        ctx.spawn_reconnect_bots(&internal_tx);
                        let _ = emit(
                            &event_tx,
                            EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                        )
                        .await;
                        if matches!(ctx.session_state, TelegramSessionState::Disconnected) {
                            ctx.spawn_session_check(&internal_tx, &event_tx).await;
                        } else {
                            ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                            ctx.spawn_pending_snapshot_pin_if_ready(&internal_tx);
                            ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                .await;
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
                ctx.cancel_backup_debounce();
                ctx.cancel_pin_retry();
                ctx.cancel_delete_retry();
                ctx.shutdown_all_bots().await;
                ctx.root_key = None;
                ctx.sync_read_handle();
                let _ = emit(
                    &event_tx,
                    EngineEvent::VaultStateChanged(ctx.current_vault_state()),
                )
                .await;
                let _ = emit(&event_tx, EngineEvent::Status(ctx.status.clone())).await;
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
                        ctx.schedule_debounced_backup(&internal_tx);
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
                        ctx.schedule_debounced_backup(&internal_tx);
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
            EngineCommand::MoveNodes {
                node_ids,
                target_parent_id,
            } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                let event = match db.move_nodes(&node_ids, target_parent_id.as_deref(), unix_now())
                {
                    Ok(outcome) => {
                        if outcome.moved_count > 0 {
                            ctx.schedule_debounced_backup(&internal_tx);
                        }
                        EngineEvent::NodesMoved {
                            renamed: outcome.renamed,
                        }
                    }
                    Err(err) => EngineEvent::MoveNodesFailed {
                        into_descendant: matches!(err, db::DbError::MoveIntoDescendant(_)),
                        message: err.to_string(),
                    },
                };
                // Juga setelah gagal: penyebabnya bisa tampilan yang sudah usang.
                let (p, c, s) = ctx.last_filter.clone();
                ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                let _ = emit(&event_tx, event).await;
            }
            EngineCommand::ListAllFolders => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                let event = match db.list_all_folders() {
                    Ok(folders) => EngineEvent::AllFoldersListed { folders },
                    Err(err) => EngineEvent::VaultError {
                        message: err.to_string(),
                    },
                };
                let _ = emit(&event_tx, event).await;
            }
            EngineCommand::DeleteNode { node_id } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                match db.soft_delete_node(&node_id, unix_now()) {
                    Ok(()) => {
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.schedule_debounced_backup(&internal_tx);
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
            EngineCommand::RestoreNode { node_id } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.restore_node(&node_id, unix_now()) {
                    Ok(_) => {
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.schedule_debounced_backup(&internal_tx);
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
            EngineCommand::PurgeNodes { node_ids } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.purge_nodes(&node_ids, unix_now()) {
                    Ok(outcome) => {
                        if !outcome.orphan_blob_ids.is_empty() {
                            let _ = emit(
                                &event_tx,
                                EngineEvent::BlobsPurged {
                                    blob_ids: outcome.orphan_blob_ids,
                                },
                            )
                            .await;
                        }
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                        ctx.spawn_backup_now(true, &internal_tx, &event_tx).await;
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
            EngineCommand::EmptyTrash => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.empty_trash(unix_now()) {
                    Ok(outcome) => {
                        if !outcome.orphan_blob_ids.is_empty() {
                            let _ = emit(
                                &event_tx,
                                EngineEvent::BlobsPurged {
                                    blob_ids: outcome.orphan_blob_ids,
                                },
                            )
                            .await;
                        }
                        let (p, c, s) = ctx.last_filter.clone();
                        ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        ctx.spawn_telegram_delete_drain_if_ready(&internal_tx);
                        ctx.spawn_backup_now(true, &internal_tx, &event_tx).await;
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
                ctx.pause_transfer(&job_id);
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
            EngineCommand::RetryDriveUploads => {
                if let Some(db) = ctx.db.as_ref()
                    && let Err(err) = db.retry_failed_drive_uploads(unix_now())
                {
                    warn!(?err, "failed to retry drive uploads");
                }
                ctx.emit_transfer_queue(&event_tx).await;
                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                    .await;
            }
            EngineCommand::CancelTransfer { job_id } => {
                let only_copy_is_local = ctx
                    .db
                    .as_ref()
                    .and_then(|db| db.get_transfer_job(&job_id).ok()?)
                    .is_some_and(|job| job.is_staged_upload());
                if only_copy_is_local {
                    // Membatalkannya akan menghilangkan isi file, jadi hanya
                    // dijeda; file dibuang dengan menghapusnya.
                    ctx.pause_transfer(&job_id);
                    ctx.emit_transfer_queue(&event_tx).await;
                    continue;
                }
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
                        None,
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
                ctx.spawn_backup_now(false, &internal_tx, &event_tx).await;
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
            EngineCommand::AddBotWorker {
                display_name,
                token,
                api_hash,
            } => {
                let Some(api_id) = ctx.api_id.or(ctx.pending_auth_api_id) else {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::BotActionError {
                            message: "Telegram API ID is required before adding bot workers"
                                .to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(existing) = db.list_bot_workers()
                    && existing.len() >= MAX_BOT_WORKERS
                {
                    let _ = emit(
                        &event_tx,
                        EngineEvent::BotActionError {
                            message: format!("Maximum of {MAX_BOT_WORKERS} bot workers reached"),
                        },
                    )
                    .await;
                    continue;
                }
                let worker_id = uuid::Uuid::now_v7().to_string();
                let bots_dir = ctx.data_dir.join("bots");
                let _ = std::fs::create_dir_all(&bots_dir);
                let session_path = ctx.bot_session_path(&worker_id);
                let transport = match GrammersTransport::connect_fresh(api_id, session_path) {
                    Ok(t) => Arc::new(t),
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                        continue;
                    }
                };
                let trimmed_name = display_name.trim().to_owned();
                let token_dpapi = match encrypt_bot_token(&token) {
                    Ok(blob) => blob,
                    Err(err) => {
                        transport.shutdown().await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                        continue;
                    }
                };
                let tx = internal_tx.clone();
                let evt_tx = event_tx.clone();
                let db_path = ctx.db_path.clone();
                let ch_opt = ctx.channel.clone();
                tokio::spawn(async move {
                    match transport.bot_sign_in(&token, &api_hash).await {
                        Ok((bot_uid, bot_label)) => {
                            let final_name = if trimmed_name.is_empty() {
                                bot_label
                            } else {
                                trimmed_name
                            };
                            let last_error = if let Some(ref ch) = ch_opt {
                                transport
                                    .verify_channel_access(ch)
                                    .await
                                    .err()
                                    .map(|e| e.to_string())
                            } else {
                                None
                            };
                            let record = BotWorkerRecord {
                                id: worker_id,
                                display_name: final_name,
                                bot_user_id: bot_uid,
                                token_dpapi,
                                enabled: true,
                                flood_until: None,
                                last_error,
                                created_at: unix_now(),
                            };
                            if let Ok(db) = VaultDb::open(&db_path) {
                                let _ = db.insert_bot_worker(&record);
                            }
                            let _ = tx
                                .send(InternalEvent::BotConnected {
                                    record,
                                    transport,
                                    source: BotConnectSource::Add,
                                })
                                .await;
                        }
                        Err(err) => {
                            transport.shutdown().await;
                            let _ = evt_tx
                                .send(EngineEvent::BotActionError {
                                    message: err.to_string(),
                                })
                                .await;
                        }
                    }
                });
            }
            EngineCommand::RemoveBotWorker { worker_id } => {
                ctx.worker_pool.remove_worker(&worker_id);
                if let Some(bot) = ctx.bot_transports.remove(&worker_id) {
                    bot.shutdown().await;
                }
                clear_session_file(&ctx.bot_session_path(&worker_id));
                if let Some(db) = ctx.db.as_ref() {
                    let _ = db.delete_bot_worker(&worker_id);
                }
                ctx.sync_read_handle();
                ctx.emit_bot_workers(&event_tx).await;
            }
            EngineCommand::ToggleBotWorker { worker_id, enabled } => {
                if let Some(db) = ctx.db.as_ref() {
                    let _ = db.set_bot_worker_enabled(&worker_id, enabled);
                }
                ctx.worker_pool.set_worker_enabled(&worker_id, enabled);
                if enabled {
                    ctx.spawn_reconnect_bots(&internal_tx);
                }
                ctx.emit_bot_workers(&event_tx).await;
            }
            EngineCommand::TestBotWorker { worker_id } => {
                let Some(bot) = ctx.bot_transports.get(&worker_id).cloned() else {
                    let rec_opt = ctx
                        .db
                        .as_ref()
                        .and_then(|db| db.get_bot_worker(&worker_id).ok().flatten());
                    let Some(mut rec) = rec_opt else {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotWorkerTested {
                                worker_id,
                                ok: false,
                                message: Some("Bot worker not found".to_owned()),
                            },
                        )
                        .await;
                        continue;
                    };
                    if !rec.enabled {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotWorkerTested {
                                worker_id,
                                ok: false,
                                message: Some("Bot is disabled".to_owned()),
                            },
                        )
                        .await;
                        continue;
                    }
                    if decrypt_bot_token(&rec.token_dpapi).is_err() {
                        let msg = "DPAPI token unreadable".to_owned();
                        if let Some(db) = ctx.db.as_ref() {
                            let _ = db.update_bot_worker_status(&worker_id, None, Some(&msg));
                        }
                        ctx.emit_bot_workers(&event_tx).await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotWorkerTested {
                                worker_id,
                                ok: false,
                                message: Some(msg),
                            },
                        )
                        .await;
                        continue;
                    }
                    let session_path = ctx.bot_session_path(&worker_id);
                    let Some(api_id) = ctx.api_id else {
                        let msg = "Bot session unavailable; remove and re-add token".to_owned();
                        if let Some(db) = ctx.db.as_ref() {
                            let _ = db.update_bot_worker_status(&worker_id, None, Some(&msg));
                        }
                        ctx.emit_bot_workers(&event_tx).await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotWorkerTested {
                                worker_id,
                                ok: false,
                                message: Some(msg),
                            },
                        )
                        .await;
                        continue;
                    };
                    if !session_path.exists() {
                        let msg = "Bot session unavailable; remove and re-add token".to_owned();
                        if let Some(db) = ctx.db.as_ref() {
                            let _ = db.update_bot_worker_status(&worker_id, None, Some(&msg));
                        }
                        ctx.emit_bot_workers(&event_tx).await;
                        let _ = emit(
                            &event_tx,
                            EngineEvent::BotWorkerTested {
                                worker_id,
                                ok: false,
                                message: Some(msg),
                            },
                        )
                        .await;
                        continue;
                    }
                    let tx = internal_tx.clone();
                    let ch_opt = ctx.channel.clone();
                    tokio::spawn(async move {
                        let transport = match GrammersTransport::connect(api_id, session_path) {
                            Ok(t) => Arc::new(t),
                            Err(err) => {
                                let _ = tx
                                    .send(InternalEvent::BotConnectFailed {
                                        worker_id: rec.id,
                                        error: err.to_string(),
                                        source: BotConnectSource::Test,
                                    })
                                    .await;
                                return;
                            }
                        };
                        match transport.verify_session().await {
                            Ok(TelegramSessionState::Connected { .. }) => {
                                rec.last_error = if let Some(ref ch) = ch_opt {
                                    transport
                                        .verify_channel_access(ch)
                                        .await
                                        .err()
                                        .map(|e| e.to_string())
                                } else {
                                    None
                                };
                                let _ = tx
                                    .send(InternalEvent::BotConnected {
                                        record: rec,
                                        transport,
                                        source: BotConnectSource::Test,
                                    })
                                    .await;
                            }
                            Ok(TelegramSessionState::SessionRevoked) => {
                                transport.shutdown().await;
                                let _ = tx
                                    .send(InternalEvent::BotConnectFailed {
                                        worker_id: rec.id,
                                        error: "Bot session revoked; remove and re-add token"
                                            .to_owned(),
                                        source: BotConnectSource::Test,
                                    })
                                    .await;
                            }
                            Ok(_) => {
                                transport.shutdown().await;
                                let _ = tx
                                    .send(InternalEvent::BotConnectFailed {
                                        worker_id: rec.id,
                                        error: "Bot disconnected".to_owned(),
                                        source: BotConnectSource::Test,
                                    })
                                    .await;
                            }
                            Err(err) => {
                                transport.shutdown().await;
                                let _ = tx
                                    .send(InternalEvent::BotConnectFailed {
                                        worker_id: rec.id,
                                        error: err.to_string(),
                                        source: BotConnectSource::Test,
                                    })
                                    .await;
                            }
                        }
                    });
                    continue;
                };
                let tx = internal_tx.clone();
                let db_path = ctx.db_path.clone();
                let ch_opt = ctx.channel.clone();
                tokio::spawn(async move {
                    let msg = match bot.verify_session().await {
                        Ok(TelegramSessionState::Connected { .. }) => {
                            if let Some(ref ch) = ch_opt {
                                bot.verify_channel_access(ch)
                                    .await
                                    .err()
                                    .map(|e| e.to_string())
                            } else {
                                None
                            }
                        }
                        Ok(TelegramSessionState::SessionRevoked) => {
                            Some("Bot session revoked".to_owned())
                        }
                        Ok(_) => Some("Bot disconnected".to_owned()),
                        Err(err) => Some(err.to_string()),
                    };
                    if let Ok(db) = VaultDb::open(&db_path) {
                        let _ = db.update_bot_worker_status(&worker_id, None, msg.as_deref());
                    }
                    if let Some(err_msg) = msg {
                        let _ = tx
                            .send(InternalEvent::BotConnectFailed {
                                worker_id,
                                error: err_msg,
                                source: BotConnectSource::Test,
                            })
                            .await;
                    } else if let Ok(db) = VaultDb::open(&db_path)
                        && let Ok(Some(mut record)) = db.get_bot_worker(&worker_id)
                    {
                        record.last_error = None;
                        let _ = tx
                            .send(InternalEvent::BotConnected {
                                record,
                                transport: bot,
                                source: BotConnectSource::Test,
                            })
                            .await;
                    } else {
                        let _ = tx
                            .send(InternalEvent::BotConnectFailed {
                                worker_id,
                                error: "Bot worker record not found".to_owned(),
                                source: BotConnectSource::Test,
                            })
                            .await;
                    }
                });
            }
            EngineCommand::ListBotWorkers => {
                ctx.emit_bot_workers(&event_tx).await;
            }
            EngineCommand::SaveVfsSettings { mut settings } => {
                settings.upload_connections = settings.normalized_upload_connections();
                ctx.vfs_settings = settings.clone();
                if let Some(ref transport) = ctx.transport {
                    transport.set_upload_connections(settings.upload_connections);
                }
                if let Some(db) = ctx.db.as_ref() {
                    let _ = save_vfs_settings(db, &settings);
                }
                let _ = emit(&event_tx, EngineEvent::VfsSettingsLoaded(settings)).await;
            }
            EngineCommand::PauseAllTransfers => {
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(records) = db.list_transfer_jobs(200)
                {
                    let now = unix_now();
                    for job in records {
                        if matches!(
                            job.status,
                            TransferStatus::Queued
                                | TransferStatus::Running
                                | TransferStatus::WaitingFlood
                        ) {
                            ctx.transfer_control.pause(&job.id);
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Paused,
                                job.bytes_done,
                                job.bytes_total,
                                job.resume_state.as_deref(),
                                None,
                                now,
                            );
                        }
                    }
                }
                ctx.emit_transfer_queue(&event_tx).await;
            }
            EngineCommand::ResumeAllTransfers => {
                if let Some(db) = ctx.db.as_ref()
                    && let Ok(records) = db.list_transfer_jobs(200)
                {
                    let now = unix_now();
                    for job in records {
                        if matches!(job.status, TransferStatus::Paused) {
                            ctx.transfer_control.resume(&job.id);
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Queued,
                                job.bytes_done,
                                job.bytes_total,
                                job.resume_state.as_deref(),
                                None,
                                now,
                            );
                        }
                    }
                }
                ctx.emit_transfer_queue(&event_tx).await;
                ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                    .await;
            }
            EngineCommand::ChangePassphrase {
                old_passphrase,
                new_passphrase,
            } => {
                let db_path = ctx.db_path.clone();
                let params = ctx.kdf_params;
                let res = tokio::task::spawn_blocking(move || {
                    let db = VaultDb::open_existing(&db_path)?;
                    change_vault_passphrase(&db, &old_passphrase, &new_passphrase, params)
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        let _ = emit(&event_tx, EngineEvent::PassphraseChanged).await;
                        ctx.spawn_backup_now(false, &internal_tx, &event_tx).await;
                    }
                    Ok(Err(err)) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::SecurityActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::SecurityActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::ExportRecoveryKey { passphrase } => {
                let db_path = ctx.db_path.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let db = VaultDb::open_existing(&db_path)?;
                    export_vault_recovery_key(&db, &passphrase)
                })
                .await;
                match res {
                    Ok(Ok(recovery_key)) => {
                        let _ = emit(&event_tx, EngineEvent::RecoveryKeyExported { recovery_key })
                            .await;
                    }
                    Ok(Err(err)) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::SecurityActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                    Err(err) => {
                        let _ = emit(
                            &event_tx,
                            EngineEvent::SecurityActionError {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
            EngineCommand::CheckForUpdates { force } => {
                let now = unix_now();
                if !force
                    && let Some(last) = ctx.vfs_settings.last_update_check_at
                    && now.saturating_sub(last) < AUTO_CHECK_COOLDOWN_SECS
                {
                    continue;
                }
                let _ = emit(
                    &event_tx,
                    EngineEvent::UpdateStateChanged(UpdateState::Checking),
                )
                .await;
                ctx.vfs_settings.last_update_check_at = Some(now);
                if let Some(db) = ctx.db.as_ref() {
                    let _ = save_vfs_settings(db, &ctx.vfs_settings);
                }
                let skipped = if force {
                    None
                } else {
                    ctx.vfs_settings.skipped_update_version.clone()
                };
                let tx = event_tx.clone();
                tokio::spawn(async move {
                    let mode = detect_install_mode();
                    match crate::updater::check_latest_release(mode).await {
                        Ok(Some(release)) => {
                            if skipped.as_deref() == Some(release.version.as_str()) {
                                let _ = tx
                                    .send(EngineEvent::UpdateStateChanged(UpdateState::UpToDate {
                                        checked_at: now,
                                    }))
                                    .await;
                            } else {
                                let _ = tx
                                    .send(EngineEvent::UpdateStateChanged(UpdateState::Available(
                                        release,
                                    )))
                                    .await;
                            }
                        }
                        Ok(None) => {
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::UpToDate {
                                    checked_at: now,
                                }))
                                .await;
                        }
                        Err(err) => {
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::Error {
                                    message: err.to_string(),
                                }))
                                .await;
                        }
                    }
                });
            }
            EngineCommand::DownloadAndVerifyUpdate { release } => {
                let version = release.version.clone();
                let mode = release.install_mode;
                let tx = event_tx.clone();
                let _ = emit(
                    &event_tx,
                    EngineEvent::UpdateStateChanged(UpdateState::Downloading {
                        version: version.clone(),
                        bytes_done: 0,
                        bytes_total: release.asset_size,
                    }),
                )
                .await;
                tokio::spawn(async move {
                    let pubkey = effective_signing_pubkey();
                    let progress_tx = tx.clone();
                    let progress_ver = version.clone();
                    let result = crate::updater::download_and_verify_update(
                        &release,
                        pubkey,
                        move |done, total| {
                            let _ = progress_tx.try_send(EngineEvent::UpdateStateChanged(
                                UpdateState::Downloading {
                                    version: progress_ver.clone(),
                                    bytes_done: done,
                                    bytes_total: total,
                                },
                            ));
                        },
                    )
                    .await;
                    match result {
                        Ok(verified_path) => {
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::Verifying {
                                    version: version.clone(),
                                }))
                                .await;
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(
                                    UpdateState::ReadyToInstall {
                                        version,
                                        mode,
                                        verified_path,
                                    },
                                ))
                                .await;
                        }
                        Err(err) => {
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::Error {
                                    message: err.to_string(),
                                }))
                                .await;
                        }
                    }
                });
            }
            EngineCommand::SkipUpdateVersion { version } => {
                ctx.vfs_settings.skipped_update_version = Some(version);
                if let Some(db) = ctx.db.as_ref() {
                    let _ = save_vfs_settings(db, &ctx.vfs_settings);
                }
                let _ = emit(
                    &event_tx,
                    EngineEvent::VfsSettingsLoaded(ctx.vfs_settings.clone()),
                )
                .await;
                let _ = emit(
                    &event_tx,
                    EngineEvent::UpdateStateChanged(UpdateState::Idle),
                )
                .await;
            }
            EngineCommand::Shutdown => {
                info!("nusadisk-core Tokio engine shutting down");
                ctx.cancel_transfer_worker();
                ctx.cancel_backup_debounce();
                ctx.cancel_pin_retry();
                ctx.cancel_delete_retry();
                ctx.cancel_reconnect();
                ctx.cancel_qr_poll();
                ctx.read_handle.set_session(None);
                ctx.shutdown_all_bots().await;
                ctx.worker_pool.set_fallback(None);
                if let Some(transport) = ctx.transport.take() {
                    transport.shutdown().await;
                }
                let _ = emit(&event_tx, EngineEvent::ShutdownComplete).await;
                break;
            }
        }
    }
}

#[derive(Debug, Clone)]
struct LiveJobMetrics {
    bytes_done: u64,
    speed_bps: u64,
    last_sample_bytes: u64,
    last_sample_at: Instant,
}

pub(crate) fn compute_ewma_speed_bps(prev_bps: u64, delta_bytes: u64, elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 {
        return prev_bps;
    }
    let inst = (delta_bytes as f64 / secs) as u64;
    if prev_bps == 0 {
        inst
    } else {
        (prev_bps
            .saturating_mul(7)
            .saturating_add(inst.saturating_mul(3)))
            / 10
    }
}

fn open_transfer_db(db_path: &std::path::Path) -> Result<VaultDb, crate::db::DbError> {
    VaultDb::open_existing(db_path).or_else(|_| VaultDb::open(db_path))
}

fn build_transfer_views(
    db: &VaultDb,
    live_metrics: &Arc<std::sync::Mutex<HashMap<String, LiveJobMetrics>>>,
) -> Option<Vec<TransferJobView>> {
    let records = db.list_transfer_jobs(100).ok()?;
    let metrics_guard = live_metrics.lock().ok();
    let jobs = records
        .iter()
        .map(|rec| {
            let mut view = TransferJobView::from(rec);
            if rec.status == TransferStatus::Running
                && let Some(ref map) = metrics_guard
                && let Some(m) = map.get(&rec.id)
            {
                view.bytes_done = view.bytes_done.max(m.bytes_done).min(view.bytes_total);
                view.speed_bps = m.speed_bps;
            }
            view
        })
        .collect();
    Some(jobs)
}

async fn emit_queue_snapshot_from_path_with_metrics(
    db_path: &std::path::Path,
    live_metrics: &Arc<std::sync::Mutex<HashMap<String, LiveJobMetrics>>>,
    event_tx: &Sender<EngineEvent>,
) {
    let event = open_transfer_db(db_path).ok().and_then(|db| {
        build_transfer_views(&db, live_metrics)
            .map(|jobs| EngineEvent::TransferQueueUpdated { jobs })
    });
    if let Some(ev) = event {
        let _ = emit(event_tx, ev).await;
    }
}

async fn emit_queue_snapshot_with_metrics(
    db: &VaultDb,
    live_metrics: &Arc<std::sync::Mutex<HashMap<String, LiveJobMetrics>>>,
    event_tx: &Sender<EngineEvent>,
) {
    if let Some(jobs) = build_transfer_views(db, live_metrics) {
        let _ = emit(event_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
    }
}

fn update_live_metric(
    live_metrics: &Arc<std::sync::Mutex<HashMap<String, LiveJobMetrics>>>,
    job_id: &str,
    bytes_done: u64,
    total_bytes: u64,
) {
    let clamped = bytes_done.min(total_bytes);
    if let Ok(mut map) = live_metrics.lock() {
        let now = Instant::now();
        let entry = map
            .entry(job_id.to_owned())
            .or_insert_with(|| LiveJobMetrics {
                bytes_done: clamped,
                speed_bps: 0,
                last_sample_bytes: clamped,
                last_sample_at: now,
            });
        entry.bytes_done = clamped;
        let elapsed = entry.last_sample_at.elapsed();
        if elapsed >= Duration::from_millis(250) {
            let delta = clamped.saturating_sub(entry.last_sample_bytes);
            entry.speed_bps = compute_ewma_speed_bps(entry.speed_bps, delta, elapsed);
            entry.last_sample_bytes = clamped;
            entry.last_sample_at = now;
        }
    }
}

const MAX_CONCURRENT_TRANSFERS: usize = 3;

#[allow(clippy::too_many_arguments)]
async fn run_transfer_worker(
    db_path: PathBuf,
    root_key: RootKey,
    channel: TelegramChannelInfo,
    transport: Arc<dyn BlobTransport>,
    worker_pool: Arc<BotWorkerPool>,
    staging: Arc<Staging>,
    control: TransferControl,
    wake: Arc<tokio::sync::Notify>,
    event_tx: Sender<EngineEvent>,
    internal_tx: Sender<InternalEvent>,
) -> bool {
    let root_key = Arc::new(root_key);
    let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_TRANSFERS));
    let mut tasks: tokio::task::JoinSet<(Vec<String>, bool)> = tokio::task::JoinSet::new();
    let mut active_ids = std::collections::HashSet::<String>::new();
    let live_metrics: Arc<std::sync::Mutex<HashMap<String, LiveJobMetrics>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let mut uploaded_any = false;

    loop {
        while let Some(joined) = tasks.try_join_next() {
            if let Ok((done_ids, up)) = joined {
                for id in done_ids {
                    active_ids.remove(&id);
                }
                if up {
                    uploaded_any = true;
                }
            }
        }

        // Dilepas lagi di akhir putaran bila tidak kebagian slot.
        let mut claims = HashMap::<String, UploadClaim>::new();
        let mut busy = false;
        let queued = {
            let Ok(db) = open_transfer_db(&db_path) else {
                break;
            };
            let Ok(records) = db.list_transfer_jobs(100) else {
                break;
            };
            let mut pending = Vec::new();
            for job in records {
                if job.status != TransferStatus::Queued || active_ids.contains(&job.id) {
                    continue;
                }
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
                        job.resume_state.as_deref(),
                        None,
                        unix_now(),
                    );
                    continue;
                }
                if job.is_staged_upload()
                    && let Some(node_id) = &job.node_id
                {
                    match staging.claim(&db, &root_key, node_id) {
                        Ok(ClaimOutcome::Ready(claim)) => {
                            claims.insert(job.id.clone(), claim);
                        }
                        Ok(ClaimOutcome::Gone) => {
                            let uploaded = matches!(
                                db.get_node(node_id),
                                Ok(Some(node)) if node.blake3_hash.is_some()
                            );
                            let (status, done) = if uploaded {
                                (TransferStatus::Completed, job.bytes_total)
                            } else {
                                (TransferStatus::Cancelled, job.bytes_done)
                            };
                            let _ = db.update_transfer_job(
                                &job.id,
                                status,
                                done,
                                job.bytes_total,
                                None,
                                None,
                                unix_now(),
                            );
                            continue;
                        }
                        Ok(ClaimOutcome::Busy) => {
                            busy = true;
                            continue;
                        }
                        Err(err) => {
                            warn!(job_id = %job.id, ?err, "staged file cannot be opened");
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Failed,
                                job.bytes_done,
                                job.bytes_total,
                                None,
                                Some(&err.to_string()),
                                unix_now(),
                            );
                            continue;
                        }
                    }
                }
                pending.push(job);
            }
            pending
        };

        let mut small_uploads = Vec::new();
        let mut other_jobs = Vec::new();
        for job in queued {
            if job.direction == TransferDirection::Upload
                && job.bytes_total <= PACKFILE_FILE_THRESHOLD_BYTES
            {
                small_uploads.push(job);
            } else {
                other_jobs.push(job);
            }
        }

        let mut scheduled_any = false;

        // Jika ada >= 2 file kecil, bungkus sebagai 1 batch packfile streaming di salah satu slot paralel.
        if small_uploads.len() >= 2
            && let Ok(permit) = semaphore.clone().try_acquire_owned()
        {
            scheduled_any = true;
            let batch = std::mem::take(&mut small_uploads);
            let batch_claims: Vec<_> = batch.iter().map(|job| claims.remove(&job.id)).collect();
            let batch_ids: Vec<String> = batch.iter().map(|j| j.id.clone()).collect();
            for id in &batch_ids {
                active_ids.insert(id.clone());
            }
            if let Ok(db) = open_transfer_db(&db_path) {
                for job in &batch {
                    let _ = db.update_transfer_job(
                        &job.id,
                        TransferStatus::Running,
                        0,
                        job.bytes_total,
                        None,
                        None,
                        unix_now(),
                    );
                    update_live_metric(&live_metrics, &job.id, 0, job.bytes_total);
                }
                emit_queue_snapshot_with_metrics(&db, &live_metrics, &event_tx).await;
            }

            let db_path_c = db_path.clone();
            let rk_c = Arc::clone(&root_key);
            let ch_c = channel.clone();
            let tp_c = Arc::clone(&transport);
            let ctrl_c = control.clone();
            let ev_tx = event_tx.clone();
            let int_tx = internal_tx.clone();
            let metrics_c = Arc::clone(&live_metrics);
            let staging_c = Arc::clone(&staging);

            tasks.spawn(async move {
                let _permit = permit;
                let mut inputs = Vec::with_capacity(batch.len());
                let mut batch_sizes: Vec<(String, u64)> = Vec::with_capacity(batch.len());
                for (job, claim) in batch.iter().zip(&batch_claims) {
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
                        staged: claim.as_ref().map(|claim| Arc::clone(claim.file())),
                        parent_id: job.target_parent.clone(),
                        file_name,
                        mime_type: Some(mime),
                    });
                    batch_sizes.push((job.id.clone(), job.bytes_total));
                }

                let batch_total: u64 = batch_sizes
                    .iter()
                    .map(|(_, s)| *s)
                    .fold(0u64, u64::saturating_add);
                let batch_speed_state =
                    Arc::new(std::sync::Mutex::new((0u64, 0u64, Instant::now())));
                let last_emit = Arc::new(std::sync::Mutex::new(Instant::now()));
                let metrics_prog = Arc::clone(&metrics_c);
                let db_path_prog = db_path_c.clone();
                let ev_tx_prog = ev_tx.clone();
                let sizes_prog = batch_sizes.clone();
                let on_batch_progress: Arc<dyn Fn(u64) + Send + Sync> =
                    Arc::new(move |done_total| {
                        let clamped_total = done_total.min(batch_total);
                        let speed_bps = batch_speed_state
                            .lock()
                            .map(|mut st| {
                                let elapsed = st.2.elapsed();
                                if elapsed >= Duration::from_millis(250) {
                                    let delta = clamped_total.saturating_sub(st.1);
                                    st.0 = compute_ewma_speed_bps(st.0, delta, elapsed);
                                    st.1 = clamped_total;
                                    st.2 = Instant::now();
                                }
                                st.0
                            })
                            .unwrap_or(0);

                        if let Ok(mut map) = metrics_prog.lock() {
                            let mut rem = clamped_total;
                            let now = Instant::now();
                            for (id, sz) in &sizes_prog {
                                let job_done = rem.min(*sz);
                                rem = rem.saturating_sub(job_done);
                                let active_speed = if job_done > 0 && job_done < *sz {
                                    speed_bps
                                } else {
                                    0
                                };
                                map.insert(
                                    id.clone(),
                                    LiveJobMetrics {
                                        bytes_done: job_done,
                                        speed_bps: active_speed,
                                        last_sample_bytes: job_done,
                                        last_sample_at: now,
                                    },
                                );
                            }
                        }

                        let should_emit = last_emit
                            .lock()
                            .map(|mut t| {
                                if t.elapsed() >= Duration::from_millis(300)
                                    || clamped_total >= batch_total
                                {
                                    *t = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if should_emit
                            && let Ok(db) = open_transfer_db(&db_path_prog)
                            && let Some(jobs) = build_transfer_views(&db, &metrics_prog)
                        {
                            let _ = ev_tx_prog.try_send(EngineEvent::TransferQueueUpdated { jobs });
                        }
                    });

                let ctrl_abort = ctrl_c.clone();
                let ids_abort = batch_ids.clone();
                let should_abort_batch: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                    ids_abort
                        .iter()
                        .all(|id| ctrl_abort.is_cancelled(id) || ctrl_abort.is_paused(id))
                });

                let res = upload_packfile_batch_streaming(
                    &db_path_c,
                    &staging_c,
                    tp_c.as_ref(),
                    &rk_c,
                    &ch_c,
                    &inputs,
                    DEFAULT_PACKFILE_TARGET_BYTES,
                    unix_now(),
                    on_batch_progress,
                    should_abort_batch,
                )
                .await;

                if let Ok(mut map) = metrics_c.lock() {
                    for id in &batch_ids {
                        map.remove(id);
                    }
                }

                let mut uploaded = false;
                let mut wait_flood: Option<u64> = None;
                let pending_snapshot = if let Ok(db) = open_transfer_db(&db_path_c) {
                    match res {
                        Ok(outcome) => {
                            for job in &batch {
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Completed,
                                    job.bytes_total,
                                    job.bytes_total,
                                    None,
                                    None,
                                    unix_now(),
                                );
                                ctrl_c.clear(&job.id);
                            }
                            if outcome.packed_file_count > 0 || outcome.deduplicated_count > 0 {
                                uploaded = true;
                                let _ = int_tx.try_send(InternalEvent::TransferJobUploaded);
                            }
                        }
                        Err(StorageError::Telegram(TelegramError::Cancelled)) => {
                            for job in &batch {
                                if ctrl_c.is_cancelled(&job.id) {
                                    let _ = db.update_transfer_job(
                                        &job.id,
                                        TransferStatus::Cancelled,
                                        0,
                                        job.bytes_total,
                                        None,
                                        None,
                                        unix_now(),
                                    );
                                    ctrl_c.clear(&job.id);
                                } else if ctrl_c.is_paused(&job.id) {
                                    let _ = db.update_transfer_job(
                                        &job.id,
                                        TransferStatus::Paused,
                                        0,
                                        job.bytes_total,
                                        None,
                                        None,
                                        unix_now(),
                                    );
                                } else {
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
                        Err(StorageError::Telegram(TelegramError::FloodWait { seconds })) => {
                            let wait = seconds.saturating_add(1).clamp(1, 3600);
                            wait_flood = Some(wait);
                            for job in &batch {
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
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            for job in &batch {
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Failed,
                                    0,
                                    job.bytes_total,
                                    None,
                                    Some(&msg),
                                    unix_now(),
                                );
                                ctrl_c.clear(&job.id);
                            }
                        }
                    }
                    build_transfer_views(&db, &metrics_c)
                } else {
                    None
                };
                if let Some(jobs) = pending_snapshot {
                    let _ = emit(&ev_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
                }
                if let Some(wait) = wait_flood {
                    for _ in 0..wait {
                        if batch
                            .iter()
                            .all(|j| ctrl_c.is_cancelled(&j.id) || ctrl_c.is_paused(&j.id))
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    let requeued_snapshot = if let Ok(db) = open_transfer_db(&db_path_c) {
                        for job in &batch {
                            if !ctrl_c.is_cancelled(&job.id) && !ctrl_c.is_paused(&job.id) {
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
                        build_transfer_views(&db, &metrics_c)
                    } else {
                        None
                    };
                    if let Some(jobs) = requeued_snapshot {
                        let _ = emit(&ev_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
                    }
                }
                drop(batch_claims);
                (batch_ids, uploaded)
            });
        }

        // Jadwalkan single upload & download secara paralel hingga MAX_CONCURRENT_TRANSFERS.
        let mut singles = small_uploads;
        singles.extend(other_jobs);
        for job in singles {
            let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                break;
            };
            scheduled_any = true;
            active_ids.insert(job.id.clone());
            if let Ok(db) = open_transfer_db(&db_path) {
                let _ = db.update_transfer_job(
                    &job.id,
                    TransferStatus::Running,
                    job.bytes_done,
                    job.bytes_total,
                    job.resume_state.as_deref(),
                    None,
                    unix_now(),
                );
                update_live_metric(&live_metrics, &job.id, job.bytes_done, job.bytes_total);
                emit_queue_snapshot_with_metrics(&db, &live_metrics, &event_tx).await;
            }

            let db_path_c = db_path.clone();
            let rk_c = Arc::clone(&root_key);
            let ch_c = channel.clone();
            let tp_up = Arc::clone(&transport);
            let tp_dl = Arc::clone(&worker_pool);
            let ctrl_c = control.clone();
            let ev_tx = event_tx.clone();
            let int_tx = internal_tx.clone();
            let metrics_c = Arc::clone(&live_metrics);
            let staging_c = Arc::clone(&staging);
            let claim = claims.remove(&job.id);

            tasks.spawn(async move {
                let _permit = permit;
                let latest_bytes_done = Arc::new(std::sync::atomic::AtomicU64::new(job.bytes_done));
                let latest_resume_state = Arc::new(std::sync::Mutex::new(job.resume_state.clone()));

                let cp_bytes = Arc::clone(&latest_bytes_done);
                let cp_resume = Arc::clone(&latest_resume_state);
                let total_bytes = job.bytes_total;
                let on_checkpoint: Arc<dyn Fn(u64, Vec<u8>) + Send + Sync> =
                    Arc::new(move |done, state_bytes| {
                        cp_bytes.store(done.min(total_bytes), std::sync::atomic::Ordering::Release);
                        if let Ok(mut guard) = cp_resume.lock() {
                            *guard = Some(state_bytes);
                        }
                    });

                let last_emit = Arc::new(std::sync::Mutex::new(Instant::now()));
                let last_db_write = Arc::new(std::sync::Mutex::new(Instant::now()));
                let job_id_prog = job.id.clone();
                let db_path_prog = db_path_c.clone();
                let ev_tx_prog = ev_tx.clone();
                let prog_bytes = Arc::clone(&latest_bytes_done);
                let prog_resume = Arc::clone(&latest_resume_state);
                let ctrl_prog = ctrl_c.clone();
                let metrics_prog = Arc::clone(&metrics_c);
                let on_progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |done| {
                    let clamped = done.min(total_bytes);
                    prog_bytes.store(clamped, std::sync::atomic::Ordering::Release);
                    update_live_metric(&metrics_prog, &job_id_prog, clamped, total_bytes);
                    if ctrl_prog.is_paused(&job_id_prog) || ctrl_prog.is_cancelled(&job_id_prog) {
                        return;
                    }
                    let should_write_db = last_db_write
                        .lock()
                        .map(|mut t| {
                            if t.elapsed() >= Duration::from_millis(1500) || clamped >= total_bytes
                            {
                                *t = Instant::now();
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    let should_emit = last_emit
                        .lock()
                        .map(|mut t| {
                            if t.elapsed() >= Duration::from_millis(300) || clamped >= total_bytes {
                                *t = Instant::now();
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if (should_write_db || should_emit)
                        && let Ok(db) = open_transfer_db(&db_path_prog)
                    {
                        if should_write_db {
                            let resume_snap = prog_resume.lock().ok().and_then(|g| g.clone());
                            let _ = db.update_transfer_job(
                                &job_id_prog,
                                TransferStatus::Running,
                                clamped,
                                total_bytes,
                                resume_snap.as_deref(),
                                None,
                                unix_now(),
                            );
                        }
                        if should_emit && let Some(jobs) = build_transfer_views(&db, &metrics_prog)
                        {
                            let _ = ev_tx_prog.try_send(EngineEvent::TransferQueueUpdated { jobs });
                        }
                    }
                });
                let ctrl_abort = ctrl_c.clone();
                let job_id_abort = job.id.clone();
                let should_abort: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                    ctrl_abort.is_cancelled(&job_id_abort) || ctrl_abort.is_paused(&job_id_abort)
                });

                let mut job_uploaded = false;
                let res: Result<(), StorageError> = match job.direction {
                    TransferDirection::Upload if let Some(claim) = &claim => {
                        match upload_staged_file(
                            &db_path_c,
                            &staging_c,
                            tp_up.as_ref(),
                            &rk_c,
                            &ch_c,
                            claim,
                            unix_now(),
                            on_progress,
                            should_abort,
                        )
                        .await
                        {
                            Ok(done) => {
                                job_uploaded = true;
                                let blake3_hex =
                                    blake3::Hash::from_bytes(done.hash).to_hex().to_string();
                                let _ = emit(
                                    &ev_tx,
                                    EngineEvent::TransferFinished {
                                        direction: TransferDirection::Upload,
                                        name: job.local_path.clone(),
                                        blake3_hex,
                                        deduplicated: done.deduplicated,
                                    },
                                )
                                .await;
                                let _ = int_tx.try_send(InternalEvent::TransferJobUploaded);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    TransferDirection::Upload => {
                        let path = PathBuf::from(&job.local_path);
                        match upload_file_encrypted_with_progress(
                            &db_path_c,
                            tp_up.as_ref(),
                            &rk_c,
                            &ch_c,
                            &path,
                            job.target_parent.as_deref(),
                            DEFAULT_MAX_BLOB_PLAIN_SIZE,
                            unix_now(),
                            job.resume_state.clone(),
                            on_progress,
                            on_checkpoint,
                            should_abort,
                        )
                        .await
                        {
                            Ok(outcome) => {
                                job_uploaded = true;
                                let blake3_hex = blake3::Hash::from_bytes(outcome.blake3_hash)
                                    .to_hex()
                                    .to_string();
                                let _ = emit(
                                    &ev_tx,
                                    EngineEvent::TransferFinished {
                                        direction: TransferDirection::Upload,
                                        name: outcome.node.name,
                                        blake3_hex,
                                        deduplicated: outcome.deduplicated,
                                    },
                                )
                                .await;
                                let _ = int_tx.try_send(InternalEvent::TransferJobUploaded);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    TransferDirection::Download => {
                        let Some(ref node_id) = job.node_id else {
                            if let Ok(mut map) = metrics_c.lock() {
                                map.remove(&job.id);
                            }
                            if let Ok(db) = open_transfer_db(&db_path_c) {
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Failed,
                                    0,
                                    job.bytes_total,
                                    None,
                                    Some("missing node_id"),
                                    unix_now(),
                                );
                            }
                            emit_queue_snapshot_from_path_with_metrics(
                                &db_path_c, &metrics_c, &ev_tx,
                            )
                            .await;
                            return (vec![job.id], false);
                        };
                        let dest = PathBuf::from(&job.local_path);
                        match download_file_decrypted_with_progress(
                            &db_path_c,
                            tp_dl.as_ref(),
                            &rk_c,
                            &ch_c,
                            node_id,
                            &dest,
                            on_progress,
                            should_abort,
                        )
                        .await
                        {
                            Ok(hash) => {
                                let blake3_hex =
                                    blake3::Hash::from_bytes(hash).to_hex().to_string();
                                let name = dest
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("file")
                                    .to_owned();
                                let _ = emit(
                                    &ev_tx,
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

                let latest_done = latest_bytes_done.load(std::sync::atomic::Ordering::Acquire);
                let latest_resume = latest_resume_state.lock().ok().and_then(|g| g.clone());
                if let Ok(mut map) = metrics_c.lock() {
                    map.remove(&job.id);
                }

                let flood_wait_secs = match res {
                    Ok(()) => {
                        if let Ok(db) = open_transfer_db(&db_path_c) {
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Completed,
                                job.bytes_total,
                                job.bytes_total,
                                None,
                                None,
                                unix_now(),
                            );
                        }
                        ctrl_c.clear(&job.id);
                        None
                    }
                    Err(StorageError::Telegram(TelegramError::Cancelled)) => {
                        if let Ok(db) = open_transfer_db(&db_path_c) {
                            if ctrl_c.is_cancelled(&job.id) {
                                ctrl_c.clear(&job.id);
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Cancelled,
                                    latest_done,
                                    job.bytes_total,
                                    None,
                                    None,
                                    unix_now(),
                                );
                            } else if ctrl_c.is_paused(&job.id) {
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Paused,
                                    latest_done,
                                    job.bytes_total,
                                    latest_resume.as_deref(),
                                    None,
                                    unix_now(),
                                );
                            } else {
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    TransferStatus::Queued,
                                    latest_done,
                                    job.bytes_total,
                                    latest_resume.as_deref(),
                                    None,
                                    unix_now(),
                                );
                            }
                        }
                        None
                    }
                    Err(StorageError::Telegram(TelegramError::FloodWait { seconds })) => {
                        let wait = seconds.saturating_add(1).clamp(1, 3600);
                        if let Ok(db) = open_transfer_db(&db_path_c) {
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::WaitingFlood,
                                latest_done,
                                job.bytes_total,
                                latest_resume.as_deref(),
                                Some(&format!("FLOOD_WAIT {wait}s")),
                                unix_now(),
                            );
                        }
                        Some(wait)
                    }
                    Err(err) => {
                        warn!(job_id = %job.id, ?err, "transfer job failed");
                        if let Ok(db) = open_transfer_db(&db_path_c) {
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Failed,
                                latest_done,
                                job.bytes_total,
                                latest_resume.as_deref(),
                                Some(&err.to_string()),
                                unix_now(),
                            );
                        }
                        ctrl_c.clear(&job.id);
                        None
                    }
                };
                emit_queue_snapshot_from_path_with_metrics(&db_path_c, &metrics_c, &ev_tx).await;
                if let Some(wait) = flood_wait_secs {
                    for _ in 0..wait {
                        if ctrl_c.is_cancelled(&job.id) || ctrl_c.is_paused(&job.id) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    if !ctrl_c.is_cancelled(&job.id) && !ctrl_c.is_paused(&job.id) {
                        if let Ok(db) = open_transfer_db(&db_path_c) {
                            let _ = db.update_transfer_job(
                                &job.id,
                                TransferStatus::Queued,
                                latest_done,
                                job.bytes_total,
                                latest_resume.as_deref(),
                                None,
                                unix_now(),
                            );
                        }
                        emit_queue_snapshot_from_path_with_metrics(&db_path_c, &metrics_c, &ev_tx)
                            .await;
                    }
                }
                drop(claim);
                (vec![job.id], job_uploaded)
            });
        }

        drop(claims);
        if tasks.is_empty() && !scheduled_any {
            if busy {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            break;
        }
        tokio::select! {
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok((done_ids, up)) = joined {
                    for id in done_ids {
                        active_ids.remove(&id);
                    }
                    if up {
                        uploaded_any = true;
                    }
                }
            }
            _ = wake.notified() => {}
        }
    }

    uploaded_any
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use uuid::Uuid;

    fn recv_matching<T>(
        events: &Receiver<EngineEvent>,
        mut f: impl FnMut(EngineEvent) -> Option<T>,
    ) -> T {
        for _ in 0..32 {
            let ev = events.recv_blocking().expect("event channel closed early");
            if let Some(v) = f(ev) {
                return v;
            }
        }
        panic!("did not receive expected EngineEvent within 32 events");
    }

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
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::TransferQueueUpdated { .. }).then_some(())
        });

        engine
            .send(EngineCommand::Ping { seq: 42 })
            .expect("ping command should send");
        let (seq, uptime_ms) = recv_matching(&events, |ev| match ev {
            EngineEvent::Pong { seq, uptime_ms } => Some((seq, uptime_ms)),
            _ => None,
        });
        assert_eq!(seq, 42);
        assert!(uptime_ms < Duration::from_secs(30).as_millis() as u64);

        engine
            .send(EngineCommand::QueryStatus)
            .expect("query status should send");
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::Status(s) if s.engine_ready).then_some(())
        });

        engine.shutdown();
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::ShutdownComplete).then_some(())
        });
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
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::TransferQueueUpdated { .. }).then_some(())
        });

        let qr_cmd = EngineCommand::TelegramStartQrLogin {
            api_id: 12345,
            api_hash: "super-secret-api-hash".to_owned(),
        };
        let qr_dbg = format!("{qr_cmd:?}");
        assert!(!qr_dbg.contains("super-secret-api-hash"));
        assert!(qr_dbg.contains("[REDACTED]"));

        let bot_cmd = EngineCommand::AddBotWorker {
            display_name: "Bot A".to_owned(),
            token: "999999:SUPER-SECRET-BOT-TOKEN".to_owned(),
            api_hash: "super-secret-api-hash".to_owned(),
        };
        let bot_dbg = format!("{bot_cmd:?}");
        assert!(!bot_dbg.contains("SUPER-SECRET-BOT-TOKEN"));
        assert!(!bot_dbg.contains("super-secret-api-hash"));

        let init_cmd = EngineCommand::InitializeVault {
            passphrase: "super-secret-passphrase".to_owned(),
            channel: None,
        };
        assert!(!format!("{init_cmd:?}").contains("super-secret-passphrase"));
        let change_pw_cmd = EngineCommand::ChangePassphrase {
            old_passphrase: Zeroizing::new("old-secret-pw".to_owned()),
            new_passphrase: Zeroizing::new("new-secret-pw".to_owned()),
        };
        let change_pw_dbg = format!("{change_pw_cmd:?}");
        assert!(!change_pw_dbg.contains("old-secret-pw"));
        assert!(!change_pw_dbg.contains("new-secret-pw"));
        assert!(change_pw_dbg.contains("[REDACTED]"));
        let export_rk_cmd = EngineCommand::ExportRecoveryKey {
            passphrase: Zeroizing::new("export-secret-pw".to_owned()),
        };
        assert!(!format!("{export_rk_cmd:?}").contains("export-secret-pw"));
        let exported_ev = EngineEvent::RecoveryKeyExported {
            recovery_key: Zeroizing::new("SECRET-RECOVERY-KEY".to_owned()),
        };
        assert!(!format!("{exported_ev:?}").contains("SECRET-RECOVERY-KEY"));
        engine.send(init_cmd).unwrap();

        let recovery_key = recv_matching(&events, |ev| match ev {
            EngineEvent::VaultInitialized { recovery_key } => Some(recovery_key),
            _ => None,
        });
        let redacted_dbg = format!(
            "{:?}",
            EngineEvent::VaultInitialized {
                recovery_key: recovery_key.clone()
            }
        );
        assert!(!redacted_dbg.contains(&recovery_key));
        recv_matching(&events, |ev| {
            matches!(
                ev,
                EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
            )
            .then_some(())
        });
        assert!(engine.read_handle().session().is_some());

        // Mutasi node memancarkan statistik vault terbaru.
        engine
            .send(EngineCommand::CreateFolder {
                parent_id: None,
                name: "Foto".to_owned(),
            })
            .unwrap();
        let stats = recv_matching(&events, |ev| match ev {
            EngineEvent::ExplorerSnapshot { vault_stats, .. } => Some(vault_stats),
            _ => None,
        });
        assert_eq!((stats.active_folder_count, stats.active_file_count), (1, 0));

        // Pindah node: hasil, snapshot segar, dan penolakan siklus.
        for name in ["Album", "foto"] {
            engine
                .send(EngineCommand::CreateFolder {
                    parent_id: None,
                    name: name.to_owned(),
                })
                .unwrap();
        }
        engine.send(EngineCommand::ListAllFolders).unwrap();
        let folders = recv_matching(&events, |ev| match ev {
            EngineEvent::AllFoldersListed { folders } => Some(folders),
            _ => None,
        });
        let folder_id = |name: &str| {
            let found = folders.iter().find(|f| f.name == name);
            found.expect(name).id.clone()
        };
        let (album, foto, foto_lower) = (folder_id("Album"), folder_id("Foto"), folder_id("foto"));
        let move_into_album = |node_id: &String| {
            engine
                .send(EngineCommand::MoveNodes {
                    node_ids: vec![node_id.clone()],
                    target_parent_id: Some(album.clone()),
                })
                .unwrap();
        };
        move_into_album(&foto);
        let left = recv_matching(&events, |ev| match ev {
            EngineEvent::ExplorerSnapshot { nodes, .. } if nodes.len() == 2 => Some(nodes),
            _ => None,
        });
        assert!(left.iter().all(|n| n.id != foto));
        move_into_album(&foto_lower);
        let renamed = recv_matching(&events, |ev| match ev {
            EngineEvent::NodesMoved { renamed } if !renamed.is_empty() => Some(renamed),
            _ => None,
        });
        assert_eq!(renamed, ["foto (2)"]);
        move_into_album(&album);
        let into_descendant = recv_matching(&events, |ev| match ev {
            EngineEvent::MoveNodesFailed {
                into_descendant, ..
            } => Some(into_descendant),
            _ => None,
        });
        assert!(into_descendant);
        engine
            .send(EngineCommand::ListNodesFiltered {
                parent_id: None,
                category: None,
                search: None,
            })
            .unwrap();
        let stats = recv_matching(&events, |ev| match ev {
            EngineEvent::ExplorerSnapshot { vault_stats, .. } => Some(vault_stats),
            _ => None,
        });
        assert_eq!(stats.active_folder_count, 3);

        // Lock vault.
        // Perubahan dari drive virtual sampai ke Explorer, yang kembali ke root
        // bila folder yang sedang dibuka dihapus.
        let drive_db = VaultDb::open_existing(engine.read_handle().db_path()).unwrap();
        let opened = drive_db.create_folder(None, "Dibuka", 1).unwrap().id;
        engine
            .send(EngineCommand::ListNodesFiltered {
                parent_id: Some(opened.clone()),
                category: None,
                search: None,
            })
            .unwrap();
        drive_db
            .create_folder(Some(&opened), "Dari Drive", 1)
            .unwrap();
        engine.read_handle().notify_drive_changed();
        recv_matching(&events, |ev| match ev {
            EngineEvent::ExplorerSnapshot { nodes, .. } => {
                nodes.iter().any(|n| n.name == "Dari Drive").then_some(())
            }
            _ => None,
        });
        drive_db.soft_delete_node(&opened, 5).unwrap();
        engine.read_handle().notify_drive_changed();
        recv_matching(&events, |ev| {
            matches!(
                ev,
                EngineEvent::ExplorerSnapshot {
                    parent_id: None,
                    ..
                }
            )
            .then_some(())
        });

        engine.send(EngineCommand::LockVault).unwrap();
        recv_matching(&events, |ev| {
            matches!(
                ev,
                EngineEvent::VaultStateChanged(VaultState::Locked { .. })
            )
            .then_some(())
        });
        assert!(engine.read_handle().session().is_none());

        // Wrong passphrase rejected.
        engine
            .send(EngineCommand::UnlockWithPassphrase {
                passphrase: "wrong-password".to_owned(),
            })
            .unwrap();
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::VaultError { .. }).then_some(())
        });

        // Correct passphrase unlocks.
        engine
            .send(EngineCommand::UnlockWithPassphrase {
                passphrase: "super-secret-passphrase".to_owned(),
            })
            .unwrap();
        let unlocked_stats = recv_matching(&events, |ev| match ev {
            EngineEvent::VaultStateChanged(VaultState::Unlocked { stats, .. }) => Some(stats),
            _ => None,
        });
        assert_eq!(unlocked_stats, stats);
        assert!(engine.read_handle().session().is_some());

        // Lock again, reject foreign Recovery Key, then unlock with real Recovery Key.
        engine.send(EngineCommand::LockVault).unwrap();
        recv_matching(&events, |ev| {
            matches!(
                ev,
                EngineEvent::VaultStateChanged(VaultState::Locked { .. })
            )
            .then_some(())
        });
        let foreign_rk = crate::crypto::format_recovery_key(&RootKey::generate()).to_string();
        engine
            .send(EngineCommand::UnlockWithRecoveryKey {
                recovery_key: foreign_rk,
            })
            .unwrap();
        recv_matching(&events, |ev| {
            matches!(ev, EngineEvent::VaultError { .. }).then_some(())
        });
        engine
            .send(EngineCommand::UnlockWithRecoveryKey { recovery_key })
            .unwrap();
        recv_matching(&events, |ev| {
            matches!(
                ev,
                EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
            )
            .then_some(())
        });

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

        let session_event = recv_matching(&events, |ev| match ev {
            EngineEvent::TelegramSessionChanged { state, api_id } => Some((state, api_id)),
            _ => None,
        });
        assert_eq!(session_event, (TelegramSessionState::SessionRevoked, None));

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ewma_speed_calculation_smooths_samples() {
        // Sampel pertama langsung memakai kecepatan instan.
        let first = compute_ewma_speed_bps(0, 10 * 1024 * 1024, Duration::from_secs(1));
        assert_eq!(first, 10 * 1024 * 1024);

        // Sampel kedua menghaluskan dengan bobot 70% lama + 30% baru.
        let second = compute_ewma_speed_bps(first, 20 * 1024 * 1024, Duration::from_secs(1));
        assert_eq!(second, 13 * 1024 * 1024);

        // Durasi nol tidak membagi dengan nol.
        assert_eq!(compute_ewma_speed_bps(second, 1024, Duration::ZERO), second);
    }
}
