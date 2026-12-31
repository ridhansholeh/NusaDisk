//! Status engine yang berubah selama aplikasi berjalan, beserta pekerjaan latarnya.

use std::time::Duration;

use tracing::info;

use crate::db::{NodeRecord, TransferStatus};
use crate::recovery::{
    BACKUP_DEBOUNCE_SECS, META_PENDING_PIN_MSG_ID, RecoveryError,
    backup_index_snapshot_with_retention, load_last_snapshot_meta, snapshot_caption_prefix,
};
use crate::staging::UPLOAD_DELAY_SECS;
use crate::sync::PUSH_DELAY_SECS;
use crate::telegram::{
    BlobTransport, TELEGRAM_DELETE_BATCH_SIZE, TelegramError, clear_session_file,
};
use crate::transfer::TransferJobView;
use crate::vault::{VaultState, load_wrapped_root_key, save_telegram_api_id};
use crate::workers::BotWorkerView;

use super::sync::sync_active_in;
use super::*;

/// Kunci yang hilang tidak akan kembali, jadi hanya login ulang yang menolong. File
/// sesi dibiarkan: gangguan lain bisa pulih sendiri.
pub(super) fn state_after_connect_error(err: &TelegramError) -> TelegramSessionState {
    match err {
        TelegramError::Security(err) if err.needs_new_login() => {
            TelegramSessionState::SessionRevoked
        }
        _ => TelegramSessionState::Disconnected,
    }
}

impl EngineContext {
    pub(super) fn sync_read_handle(&self) {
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

    pub(super) fn bot_session_path(&self, worker_id: &str) -> PathBuf {
        self.data_dir
            .join("bots")
            .join(format!("bot_{worker_id}.session.dpapi"))
    }

    pub(super) fn build_bot_worker_views(&self) -> Vec<BotWorkerView> {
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

    pub(super) async fn emit_bot_workers(&mut self, event_tx: &Sender<EngineEvent>) {
        let views = self.build_bot_worker_views();
        self.status.active_bot_workers = self.worker_pool.active_worker_count();
        let _ = emit(event_tx, EngineEvent::BotWorkersUpdated(views)).await;
        let _ = emit(event_tx, EngineEvent::Status(self.status.clone())).await;
    }

    pub(super) async fn shutdown_all_bots(&mut self) {
        self.worker_pool.clear_workers();
        let bots: Vec<Arc<GrammersTransport>> =
            self.bot_transports.drain().map(|(_, t)| t).collect();
        for bot in bots {
            bot.shutdown().await;
        }
        self.status.active_bot_workers = 0;
    }

    pub(super) fn spawn_reconnect_bots(&self, internal_tx: &Sender<InternalEvent>) {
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
    pub(super) fn cancel_qr_poll(&mut self) {
        if let Some(handle) = self.qr_poll_task.take() {
            handle.abort();
        }
    }

    pub(super) fn cancel_reconnect(&mut self) {
        self.reconnect_gen = self.reconnect_gen.wrapping_add(1);
        if let Some(handle) = self.reconnect_task.take() {
            handle.abort();
        }
    }

    pub(super) fn cancel_transfer_worker(&mut self) {
        if let Some(handle) = self.transfer_task.take() {
            handle.abort();
        }
    }

    pub(super) fn cancel_backup_debounce(&mut self) {
        if let Some(handle) = self.backup_debounce_task.take() {
            handle.abort();
        }
    }

    pub(super) fn cancel_delete_retry(&mut self) {
        if let Some(handle) = self.delete_retry_task.take() {
            handle.abort();
        }
    }

    pub(super) fn cancel_pin_retry(&mut self) {
        if let Some(handle) = self.pin_retry_task.take() {
            handle.abort();
        }
    }

    pub(super) fn schedule_pin_retry(
        &mut self,
        delay_secs: u64,
        internal_tx: &Sender<InternalEvent>,
    ) {
        self.cancel_pin_retry();
        let tx = internal_tx.clone();
        self.pin_retry_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay_secs.max(2))).await;
            let _ = tx.send(InternalEvent::SnapshotPinRetryElapsed).await;
        }));
    }

    pub(super) fn spawn_pending_snapshot_pin_if_ready(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
    ) {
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
                        let mut prefix = None;
                        if let Ok(db) =
                            VaultDb::open_existing(&db_path).or_else(|_| VaultDb::open(&db_path))
                        {
                            let _ = db.delete_meta(META_PENDING_PIN_MSG_ID);
                            prefix = snapshot_caption_prefix(&db).ok();
                        }
                        if let Some(prefix) = prefix
                            && let Ok(list) =
                                transport.list_snapshot_messages(&channel, prefix).await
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

    /// Menjadwalkan pencadangan perubahan, atau pengirimannya bila sync aktif.
    pub(super) fn schedule_debounced_backup(&mut self, internal_tx: &Sender<InternalEvent>) {
        if self.sync_enabled() {
            self.schedule_sync(PUSH_DELAY_SECS, internal_tx);
            return;
        }
        self.cancel_backup_debounce();
        let tx = internal_tx.clone();
        self.backup_debounce_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(BACKUP_DEBOUNCE_SECS)).await;
            let _ = tx.send(InternalEvent::BackupDebounceElapsed).await;
        }));
    }

    /// Menyegarkan daftar setelah folder dibuat atau item diganti namanya, dan memberi
    /// tahu bila `node` mendapat nama lain karena `wanted` sudah terpakai.
    pub(super) async fn after_naming(
        &mut self,
        node: NodeRecord,
        wanted: &str,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if node.name != wanted {
            let renamed = vec![node.name];
            let _ = emit(event_tx, EngineEvent::NodesMoved { renamed }).await;
        }
        let (p, c, s) = self.last_filter.clone();
        self.emit_explorer_snapshot(p, c, s, event_tx).await;
        self.schedule_debounced_backup(internal_tx);
    }

    pub(super) async fn emit_explorer_snapshot(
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

    pub(super) async fn emit_transfer_queue(&self, event_tx: &Sender<EngineEvent>) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        if let Ok(records) = db.list_transfer_jobs(100) {
            let jobs = records.iter().map(TransferJobView::from).collect();
            let _ = emit(event_tx, EngineEvent::TransferQueueUpdated { jobs }).await;
        }
    }

    pub(super) async fn spawn_backup_now(
        &mut self,
        purge_old_snapshots: bool,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        self.cancel_backup_debounce();
        if self.sync_status.available || self.sync_status.working {
            return;
        }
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
        let found_tx = tx.clone();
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
                        .map_err(|err| {
                            if matches!(err, RecoveryError::SyncActiveElsewhere) {
                                let _ = found_tx.try_send(InternalEvent::SyncFound);
                            }
                            err.to_string()
                        }),
                        Err(err) => Err(err.to_string()),
                    }
                });
                let _ = tx.send_blocking(InternalEvent::BackupFinished { result });
            })
            .ok();
    }

    pub(super) fn spawn_telegram_delete_drain_if_ready(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
    ) {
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
        if self.sync_status.available || db.count_pending_telegram_deletes().unwrap_or(0) == 0 {
            return;
        }
        let synced = db.sync_enabled().unwrap_or(false);

        self.cancel_delete_retry();
        self.delete_drain_in_progress = true;
        self.delete_drain_pending = false;
        let db_path = self.db_path.clone();
        let tx = internal_tx.clone();
        tokio::spawn(async move {
            let mut deleted_total = 0usize;
            let mut retry_after_secs: Option<u64> = None;
            // Blob yang tidak dipakai di sini bisa masih dipakai perangkat yang memakai
            // sync.
            let allowed = synced
                || match sync_active_in(transport.as_ref(), &channel).await {
                    Ok(found) => {
                        if found {
                            let _ = tx.send(InternalEvent::SyncFound).await;
                        }
                        !found
                    }
                    Err(err) => {
                        warn!(?err, "failed to check for sync before deleting");
                        retry_after_secs = Some(30);
                        false
                    }
                };

            loop {
                if !allowed {
                    break;
                }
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
    pub(super) async fn queue_drive_uploads(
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

    pub(super) fn pause_transfer(&self, job_id: &str) {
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

    pub(super) async fn start_transfer_worker_if_idle(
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
        if self.sync_enabled() && !self.sync_ready {
            // Unggahan bisa memakai ulang blob yang sudah dihapus perangkat lain.
            self.schedule_sync(0, internal_tx);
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

    pub(super) async fn replace_transport(&mut self, next: Arc<GrammersTransport>) {
        next.set_upload_connections(self.vfs_settings.normalized_upload_connections());
        self.worker_pool
            .set_fallback(Some(Arc::clone(&next) as Arc<dyn BlobTransport>));
        if let Some(prev) = self.transport.replace(next) {
            prev.shutdown().await;
        }
        self.sync_ready = false;
        self.sync_read_handle();
    }

    pub(super) async fn mark_authorized(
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

    pub(super) async fn spawn_session_check(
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
            self.mark_sync_offline(event_tx).await;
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
                            state: state_after_connect_error(&err),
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

    pub(super) fn current_vault_state(&self) -> VaultState {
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
