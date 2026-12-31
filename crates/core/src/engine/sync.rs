//! Sync antarperangkat di engine: jadwal, putaran sync, dan statusnya.

use std::time::{Duration, Instant};

use tracing::info;

use crate::recovery::{CHECKPOINT_CAPTION_PREFIX, RecoveryError};
use crate::sync::{
    POLL_SECS, PUSH_DELAY_SECS, SyncActivation, SyncChannel, SyncError, SyncFailure, SyncOutcome,
};
use crate::telegram::{BlobTransport, TelegramError};

use super::*;

/// Hasil satu putaran sync di thread latar.
pub(crate) struct SyncRound {
    activation: Option<SyncActivation>,
    outcome: SyncOutcome,
    old_version_seen: bool,
}

/// Mengambil dan mengirim perubahan; `activate` mengaktifkan sync lebih dulu.
async fn sync_round(
    db_path: PathBuf,
    channel: SyncChannel<'_>,
    activate: bool,
) -> Result<SyncRound, SyncError> {
    let mut db = VaultDb::open_for_sync(&db_path)?;
    let mut activation = None;
    if activate {
        activation = Some(channel.activate(&mut db, unix_now()).await?);
    }
    let outcome = match channel.run(&mut db, unix_now()).await {
        // Sync sudah aktif; putaran berikutnya mengulang yang gagal.
        Err(err) if activation.is_some() => {
            warn!(?err, "first sync after activation failed");
            SyncOutcome::default()
        }
        other => other?,
    };
    Ok(SyncRound {
        activation,
        outcome,
        old_version_seen: db.sync_old_device_seen(unix_now())?,
    })
}

/// Lama tunggu yang diminta Telegram.
fn flood_wait(err: &SyncError) -> Option<u64> {
    match err {
        SyncError::Telegram(TelegramError::FloodWait { seconds })
        | SyncError::Checkpoint(RecoveryError::Telegram(TelegramError::FloodWait { seconds })) => {
            Some(*seconds)
        }
        _ => None,
    }
}

impl EngineContext {
    pub(super) fn sync_enabled(&self) -> bool {
        self.db
            .as_ref()
            .is_some_and(|db| db.sync_enabled().unwrap_or(false))
    }

    /// Pekerjaan yang menunggu Telegram tersambung dan vault terbuka.
    pub(super) fn resume_channel_work(&mut self, internal_tx: &Sender<InternalEvent>) {
        self.spawn_telegram_delete_drain_if_ready(internal_tx);
        self.spawn_pending_snapshot_pin_if_ready(internal_tx);
        let _ = internal_tx.try_send(InternalEvent::FolderScanDue);
        if self.sync_enabled() {
            self.schedule_sync(0, internal_tx);
        } else if let (Some(transport), Some(channel), Some(_)) = (
            self.transport.clone(),
            self.channel.clone(),
            self.root_key.as_ref(),
        ) {
            let tx = internal_tx.clone();
            tokio::spawn(async move {
                if let Ok(true) = sync_active_in(transport.as_ref(), &channel).await {
                    let _ = tx.send(InternalEvent::SyncFound).await;
                }
            });
        }
    }

    /// Menyebarkan penghapusan permanen: lewat catatan sync, atau cadangan baru yang
    /// menggantikan semua cadangan lama.
    pub(super) async fn publish_purge(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if self.sync_enabled() {
            self.schedule_sync(PUSH_DELAY_SECS, internal_tx);
        } else {
            self.spawn_telegram_delete_drain_if_ready(internal_tx);
            self.spawn_backup_now(true, internal_tx, event_tx).await;
        }
    }

    pub(super) fn cancel_sync_timer(&mut self) {
        if let Some((_, timer)) = self.sync_timer.take() {
            timer.abort();
        }
    }

    /// Menjadwalkan putaran sync. Jadwal yang lebih awal tidak diundur, supaya perubahan
    /// beruntun tidak menahan pengiriman terus-menerus.
    pub(super) fn schedule_sync(&mut self, delay_secs: u64, internal_tx: &Sender<InternalEvent>) {
        let delay = Duration::from_secs(delay_secs);
        let due = Instant::now() + delay;
        if self.sync_timer.as_ref().is_some_and(|(at, _)| *at <= due) {
            return;
        }
        self.cancel_sync_timer();
        let tx = internal_tx.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(InternalEvent::SyncTick).await;
        });
        self.sync_timer = Some((due, timer));
    }

    /// `false` bila vault terkunci atau Telegram belum tersambung.
    pub(super) fn spawn_sync(
        &mut self,
        activate: bool,
        internal_tx: &Sender<InternalEvent>,
    ) -> bool {
        if self.sync_running {
            // Perubahan yang datang di tengah putaran dikirim sesudahnya.
            self.schedule_sync(PUSH_DELAY_SECS, internal_tx);
            return true;
        }
        let (Some(root_key), Some(channel), Some(transport), Some(_), true) = (
            self.root_key.as_ref(),
            self.channel.clone(),
            self.transport.clone(),
            self.db.as_ref(),
            matches!(self.session_state, TelegramSessionState::Connected { .. }),
        ) else {
            return false;
        };
        let key = RootKey::from_bytes(*root_key.as_bytes());
        let db_path = self.db_path.clone();
        let tx = internal_tx.clone();
        let rt_handle = tokio::runtime::Handle::current();
        let spawned = std::thread::Builder::new()
            .name("nusadisk-sync".to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let channel = SyncChannel {
                    transport: transport.as_ref(),
                    channel: &channel,
                    key: &key,
                };
                let result = rt_handle.block_on(sync_round(db_path, channel, activate));
                let _ = tx.send_blocking(InternalEvent::SyncFinished { result });
            });
        self.sync_running = spawned.is_ok();
        self.sync_running
    }

    pub(super) async fn enable_sync(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if self.sync_running || self.sync_enabled() {
            return;
        }
        self.cancel_backup_debounce();
        if self.backup_in_progress {
            // Cadangan format lama yang menyusul checkpoint akan dikira milik perangkat
            // versi lama. Dilanjutkan setelah cadangan itu selesai.
            self.sync_status.working = true;
            self.emit_sync_status(event_tx).await;
            return;
        }
        let started = self.spawn_sync(true, internal_tx);
        self.sync_status.working = started;
        self.sync_status.error = (!started).then_some(SyncFailure::NotConnected);
        self.emit_sync_status(event_tx).await;
    }

    pub(super) async fn finish_sync(
        &mut self,
        result: Result<SyncRound, SyncError>,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        self.sync_running = false;
        self.sync_status.working = false;
        if self.root_key.is_none() {
            // Vault dikunci di tengah putaran; mulai lagi dari awal setelah dibuka.
            self.emit_sync_status(event_tx).await;
            return;
        }
        let mut next = POLL_SECS;
        match result {
            Ok(round) => {
                self.sync_status.error = None;
                self.sync_status.last_synced_at = Some(unix_now());
                self.sync_status.old_version_seen = round.old_version_seen;
                self.status.index_synced = true;
                if let Some(activation) = round.activation {
                    info!(?activation, "sync enabled");
                    self.sync_status.available = false;
                    let _ = emit(event_tx, EngineEvent::SyncActivated(activation)).await;
                }
                if !round.outcome.orphan_blob_ids.is_empty() {
                    let blob_ids = round.outcome.orphan_blob_ids;
                    let _ = emit(event_tx, EngineEvent::BlobsPurged { blob_ids }).await;
                }
                if round.outcome.changed || round.activation.is_some() {
                    self.emit_current_folder(event_tx).await;
                    let _ = emit(event_tx, EngineEvent::Status(self.status.clone())).await;
                }
                if let Some(purge_old) = round.outcome.checkpoint {
                    self.spawn_backup_now(purge_old, internal_tx, event_tx)
                        .await;
                }
                self.spawn_telegram_delete_drain_if_ready(internal_tx);
                if !std::mem::replace(&mut self.sync_ready, true) {
                    self.start_transfer_worker_if_idle(internal_tx, event_tx)
                        .await;
                    self.queue_folder_backup(internal_tx, event_tx).await;
                }
            }
            Err(err) => {
                warn!(?err, "sync failed");
                if let Some(seconds) = flood_wait(&err) {
                    next = seconds.saturating_add(1).max(POLL_SECS);
                }
                self.sync_status.error = Some(SyncFailure::from(&err));
            }
        }
        self.emit_sync_status(event_tx).await;
        if self.sync_enabled() && self.root_key.is_some() {
            self.schedule_sync(next, internal_tx);
        }
    }

    /// Channel sudah memakai sync, tetapi perangkat ini belum bergabung.
    pub(super) async fn mark_sync_available(&mut self, event_tx: &Sender<EngineEvent>) {
        if !self.sync_status.available && !self.sync_enabled() {
            self.sync_status.available = true;
            self.emit_sync_status(event_tx).await;
        }
    }

    /// Tanpa ini status tetap "Aktif" padahal tidak ada perubahan yang terkirim.
    pub(super) async fn mark_sync_offline(&mut self, event_tx: &Sender<EngineEvent>) {
        if self.sync_enabled() {
            self.sync_status.error = Some(SyncFailure::NotConnected);
            self.emit_sync_status(event_tx).await;
        }
    }

    pub(super) async fn emit_sync_status(&mut self, event_tx: &Sender<EngineEvent>) {
        self.sync_status.enabled = self.sync_enabled();
        let status = self.sync_status.clone();
        let _ = emit(event_tx, EngineEvent::SyncStatusChanged(status)).await;
    }

    /// Tampilan Explorer terkini. Folder yang sedang dibuka bisa saja ikut terhapus.
    pub(super) async fn emit_current_folder(&mut self, event_tx: &Sender<EngineEvent>) {
        let (parent, category, search) = self.last_filter.clone();
        let parent = parent.filter(|id| {
            self.db
                .as_ref()
                .is_some_and(|db| matches!(db.get_node(id), Ok(Some(_))))
        });
        self.last_filter.0 = parent.clone();
        self.emit_explorer_snapshot(parent, category, search, event_tx)
            .await;
    }
}

/// Ada perangkat yang sudah mengaktifkan sync di channel ini.
pub(super) async fn sync_active_in(
    transport: &dyn BlobTransport,
    channel: &TelegramChannelInfo,
) -> Result<bool, TelegramError> {
    let list = transport
        .list_snapshot_messages(channel, CHECKPOINT_CAPTION_PREFIX)
        .await?;
    Ok(!list.is_empty())
}
