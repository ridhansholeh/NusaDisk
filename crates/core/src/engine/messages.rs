//! Perintah, event, status, dan galat yang melintas antara UI dan engine.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::backup::BackupRejection;
use crate::crypto::BLOB_ID_LEN;
use crate::db::{BackupFolder, NodeRecord, TransferDirection, TrashedNodeRecord};
use crate::sync::{SyncActivation, SyncStatus};
use crate::telegram::AuthChallenge;
use crate::transfer::TransferJobView;
use crate::updater::{UpdateReleaseInfo, UpdateState};
use crate::vault::VaultState;
use crate::workers::BotWorkerView;

use super::*;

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
    /// Soft-delete beberapa node ke sampah (beserta seluruh subtree aktif).
    DeleteNodes { node_ids: Vec<String> },
    /// Minta versi lama sebuah file untuk dialog "Riwayat Versi".
    ListVersions { node_id: String },
    /// Kembalikan isi file ke salah satu versi lamanya.
    RestoreVersion { node_id: String, version_id: String },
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
    /// Mengunduh beberapa item, termasuk folder beserta isinya, ke dalam `dest_dir`.
    EnqueueDownloads {
        node_ids: Vec<String>,
        dest_dir: PathBuf,
    },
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
    /// Cadangkan folder komputer ini ke vault secara otomatis.
    AddBackupFolder { path: PathBuf },
    /// Berhenti mencadangkan folder; file di vault tetap ada.
    RemoveBackupFolder { folder_id: String },
    /// Periksa semua folder yang dicadangkan sekarang.
    ScanBackupFolders,
    /// Aktifkan sync beberapa perangkat, atau bergabung bila sudah aktif di channel.
    EnableSync,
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
            Self::DeleteNodes { node_ids } => f
                .debug_struct("DeleteNodes")
                .field("count", &node_ids.len())
                .finish(),
            Self::ListVersions { node_id } => f
                .debug_struct("ListVersions")
                .field("node_id", node_id)
                .finish(),
            Self::RestoreVersion {
                node_id,
                version_id,
            } => f
                .debug_struct("RestoreVersion")
                .field("node_id", node_id)
                .field("version_id", version_id)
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
            Self::EnqueueDownloads { node_ids, dest_dir } => f
                .debug_struct("EnqueueDownloads")
                .field("count", &node_ids.len())
                .field("dest_dir", dest_dir)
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
            Self::AddBackupFolder { path } => f
                .debug_struct("AddBackupFolder")
                .field("path", path)
                .finish(),
            Self::RemoveBackupFolder { folder_id } => f
                .debug_struct("RemoveBackupFolder")
                .field("folder_id", folder_id)
                .finish(),
            Self::ScanBackupFolders => f.write_str("ScanBackupFolders"),
            Self::EnableSync => f.write_str("EnableSync"),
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
    Pong {
        seq: u64,
        uptime_ms: u64,
    },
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
    VaultInitialized {
        recovery_key: String,
    },
    /// Pesan error ramah-pengguna untuk operasi vault/Telegram.
    VaultError {
        message: String,
    },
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
    NodesMoved {
        renamed: Vec<String>,
    },
    /// Pemindahan node ditolak; tidak ada node yang berpindah.
    MoveNodesFailed {
        /// Folder dipindahkan ke dirinya sendiri atau ke subfoldernya.
        into_descendant: bool,
        message: String,
    },
    /// Seluruh folder aktif di vault, terurut menurut nama.
    AllFoldersListed {
        folders: Vec<NodeRecord>,
    },
    /// Versi lama milik `node_id`, terbaru lebih dulu.
    VersionsListed {
        node_id: String,
        versions: Vec<NodeRecord>,
    },
    /// Blob orphan yang telah dihapus permanen dari indeks (untuk eviction cache VFS).
    BlobsPurged {
        blob_ids: Vec<[u8; BLOB_ID_LEN]>,
    },
    /// Thumbnail WebP terdekripsi yang siap ditampilkan di Galeri.
    ThumbnailsLoaded {
        items: Vec<(String, u32, u32, Vec<u8>)>,
    },
    /// Pembaruan daftar job antrean transfer.
    TransferQueueUpdated {
        jobs: Vec<TransferJobView>,
    },
    /// Pembaruan status backup snapshot indeks (`NUSADISK_INDEX_v1`).
    IndexBackupUpdated {
        last_snapshot_at: Option<i64>,
        message_id: Option<i64>,
        in_progress: bool,
    },
    /// Keadaan folder yang dicadangkan otomatis.
    BackupFoldersUpdated {
        folders: Vec<BackupFolder>,
        scanning: bool,
    },
    /// Folder yang dipilih tidak bisa dicadangkan.
    BackupFolderRejected(BackupRejection),
    SyncStatusChanged(SyncStatus),
    /// Sync baru saja aktif di perangkat ini.
    SyncActivated(SyncActivation),
    /// Ditemukan snapshot indeks ter-pin di channel saat onboarding/pemulihan.
    ChannelSnapshotFound {
        channel_id: i64,
        message_id: i64,
        caption: String,
    },
    /// Pemulihan vault dari snapshot indeks berhasil.
    SnapshotRestored {
        node_count: usize,
    },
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
    BotActionError {
        message: String,
    },
    /// Pengaturan virtual drive & cache dimuat atau disimpan.
    VfsSettingsLoaded(VfsSettings),
    /// Master Passphrase berhasil diperbarui.
    PassphraseChanged,
    /// Recovery Key berhasil diverifikasi & dibuka untuk ditampilkan.
    RecoveryKeyExported {
        recovery_key: Zeroizing<String>,
    },
    /// Kesalahan pada operasi keamanan (ganti passphrase / ekspor Recovery Key).
    SecurityActionError {
        message: String,
    },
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
            Self::VersionsListed { node_id, versions } => f
                .debug_struct("VersionsListed")
                .field("node_id", node_id)
                .field("count", &versions.len())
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
            Self::BackupFoldersUpdated { folders, scanning } => f
                .debug_struct("BackupFoldersUpdated")
                .field("count", &folders.len())
                .field("scanning", scanning)
                .finish(),
            Self::BackupFolderRejected(reason) => {
                f.debug_tuple("BackupFolderRejected").field(reason).finish()
            }
            Self::SyncStatusChanged(status) => {
                f.debug_tuple("SyncStatusChanged").field(status).finish()
            }
            Self::SyncActivated(activation) => {
                f.debug_tuple("SyncActivated").field(activation).finish()
            }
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
