//! Handle engine, status bersama, dan jalannya runtime Tokio di belakang layar.

mod context;
mod folder_backup;
mod messages;
mod run;
mod sync;
mod transfer;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender, bounded, unbounded};
use thiserror::Error;
use tracing::warn;

use crate::crypto::{KdfParams, RootKey};
use crate::db::{BotWorkerRecord, TransferStatus, VaultDb, VaultStats};
use crate::staging::Staging;
use crate::sync::{SyncError, SyncStatus};
use crate::telegram::{GrammersTransport, TelegramChannelInfo, TelegramSessionState};
use crate::transfer::TransferControl;
use crate::vault::{VfsSettings, default_data_dir};
use crate::workers::BotWorkerPool;

pub use messages::{EngineCommand, EngineError, EngineEvent, EngineStatus};
use run::run_engine_loop;
pub(crate) use transfer::run_transfer_worker;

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

/// Kapasitas default channel perintah dari UI ke engine.
const COMMAND_CHANNEL_CAPACITY: usize = 64;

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

/// Nama file di `vault.db` tidak terenkripsi, jadi foldernya hanya untuk pemiliknya.
#[cfg(target_os = "linux")]
fn make_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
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
        #[cfg(target_os = "linux")]
        make_private_dir(&data_dir).map_err(EngineError::RuntimeInit)?;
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

pub(crate) enum InternalEvent {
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
    /// Waktunya memeriksa folder yang dicadangkan.
    FolderScanDue,
    FolderScanFinished,
    SyncTick,
    SyncFinished {
        result: Result<sync::SyncRound, SyncError>,
    },
    /// Channel sudah memakai sync, tetapi vault ini belum bergabung.
    SyncFound,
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
pub(crate) enum BotConnectSource {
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
    folder_scan_running: bool,
    /// Diminta lagi selagi pemeriksaan berjalan, misalnya karena ada folder baru.
    folder_scan_again: bool,
    sync_timer: Option<(Instant, tokio::task::JoinHandle<()>)>,
    sync_running: bool,
    /// Catatan perangkat lain sudah diambil sejak Telegram tersambung.
    sync_ready: bool,
    sync_status: SyncStatus,
    last_filter: (Option<String>, Option<String>, Option<String>),
    vfs_settings: VfsSettings,
    status: EngineStatus,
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

#[cfg(test)]
#[path = "tests/engine.rs"]
mod tests;
