//! Loop utama engine: menerima perintah UI dan hasil pekerjaan latar.

use std::time::{Duration, Instant};

use tracing::{debug, info};

use crate::db::{self, TransferDirection, TransferStatus};
use crate::recovery::{
    find_index_snapshot, load_last_snapshot_meta, restore_index_snapshot_to_path,
};
use crate::security::SecurityError;
use crate::storage::{DEFAULT_MAX_BLOB_PLAIN_SIZE, download_file_decrypted, upload_file_encrypted};
use crate::telegram::{
    AuthChallenge, BlobTransport, QrPollOutcome, TelegramError, clear_session_file,
};
use crate::thumbnail::decrypt_thumbnail;
use crate::transfer::{expand_upload_paths, new_download_job, new_upload_job, prepare_downloads};
use crate::updater::{
    AUTO_CHECK_COOLDOWN_SECS, UpdateState, detect_install_mode, effective_signing_pubkey,
};
use crate::vault::{
    VaultError, VaultState, change_vault_passphrase, export_vault_recovery_key,
    initialize_new_vault, load_channel_info, load_telegram_api_id, load_vfs_settings,
    save_channel_info, save_telegram_api_id, save_vfs_settings, unlock_vault_with_passphrase,
    unlock_vault_with_recovery_key,
};
use crate::workers::{MAX_BOT_WORKERS, decrypt_bot_token, encrypt_bot_token};

use super::*;

/// Jeda penggabungan perubahan beruntun dari drive virtual.
const DRIVE_CHANGE_DELAY: Duration = Duration::from_millis(250);

pub(super) async fn run_engine_loop(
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
    // Dua unduhan menulis ke berkas yang sama, jadi hanya boleh satu.
    let mut update_download: Option<tokio::task::JoinHandle<()>> = None;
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
        folder_scan_running: false,
        folder_scan_again: false,
        sync_timer: None,
        sync_running: false,
        sync_ready: false,
        sync_status: SyncStatus::default(),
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
    ctx.emit_sync_status(&event_tx).await;
    ctx.emit_transfer_queue(&event_tx).await;
    ctx.emit_backup_folders(&event_tx).await;
    folder_backup::spawn_scan_timer(internal_tx.clone());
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
                                ctx.resume_channel_work(&internal_tx);
                            } else {
                                ctx.mark_sync_offline(&event_tx).await;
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
                            ctx.resume_channel_work(&internal_tx);
                            ctx.start_transfer_worker_if_idle(&internal_tx, &event_tx)
                                .await;
                        }
                        InternalEvent::TransferJobUploaded => {
                            let (p, c, s) = ctx.last_filter.clone();
                            ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
                        }
                        InternalEvent::DriveChanged => {
                            ctx.emit_current_folder(&event_tx).await;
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
                            ctx.queue_folder_backup(&internal_tx, &event_tx).await;
                            ctx.emit_backup_folders(&event_tx).await;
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
                                    // Bila sync aktif di perangkat lain, statusnya sudah
                                    // menjelaskan.
                                    if !ctx.sync_status.available {
                                        let _ = emit(&event_tx, EngineEvent::VaultError { message })
                                            .await;
                                    }
                                }
                            }
                            if ctx.sync_status.working {
                                ctx.enable_sync(&internal_tx, &event_tx).await;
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
                        InternalEvent::FolderScanDue => {
                            ctx.start_folder_scan(&internal_tx, &event_tx).await;
                        }
                        InternalEvent::FolderScanFinished => {
                            ctx.finish_folder_scan(&internal_tx, &event_tx).await;
                        }
                        InternalEvent::SyncTick => {
                            ctx.sync_timer = None;
                            if ctx.sync_enabled() {
                                ctx.spawn_sync(false, &internal_tx);
                            }
                        }
                        InternalEvent::SyncFinished { result } => {
                            ctx.finish_sync(result, &internal_tx, &event_tx).await;
                        }
                        InternalEvent::SyncFound => ctx.mark_sync_available(&event_tx).await,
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
                                ctx.sync_ready = false;
                                ctx.sync_status = SyncStatus::default();
                                ctx.emit_backup_folders(&event_tx).await;
                                ctx.emit_sync_status(&event_tx).await;
                                ctx.resume_channel_work(&internal_tx);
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
                            ctx.resume_channel_work(&internal_tx);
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
                            ctx.resume_channel_work(&internal_tx);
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
                let moved = ctx.channel.as_ref().map(|c| c.channel_id) != Some(channel.channel_id);
                if moved
                    && ctx.sync_enabled()
                    && let Some(db) = ctx.db.as_mut()
                    && let Err(err) = db.disable_sync()
                {
                    // Catatan sync hanya berlaku untuk channel lamanya.
                    warn!(?err, "failed to turn off sync for the previous channel");
                }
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
                            ctx.resume_channel_work(&internal_tx);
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
                            ctx.resume_channel_work(&internal_tx);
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
                ctx.cancel_sync_timer();
                ctx.shutdown_all_bots().await;
                ctx.root_key = None;
                ctx.sync_ready = false;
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
                    Ok(node) => {
                        ctx.after_naming(node, trimmed, &internal_tx, &event_tx)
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
            EngineCommand::RenameNode { node_id, new_name } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                match db.rename_node(&node_id, &new_name) {
                    Ok(node) => {
                        ctx.after_naming(node, new_name.trim(), &internal_tx, &event_tx)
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
            EngineCommand::MoveNodes {
                node_ids,
                target_parent_id,
            } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                let event = match db.move_nodes(&node_ids, target_parent_id.as_deref()) {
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
            EngineCommand::DeleteNodes { node_ids } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.soft_delete_nodes(&node_ids, unix_now()) {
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
            EngineCommand::ListVersions { node_id } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                let event = match db.list_versions(&node_id) {
                    Ok(versions) => EngineEvent::VersionsListed { node_id, versions },
                    Err(err) => EngineEvent::VaultError {
                        message: err.to_string(),
                    },
                };
                let _ = emit(&event_tx, event).await;
            }
            EngineCommand::RestoreVersion {
                node_id,
                version_id,
            } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.restore_version(&node_id, &version_id, unix_now()) {
                    Ok(()) => ctx.schedule_debounced_backup(&internal_tx),
                    Err(err) => {
                        let message = err.to_string();
                        let _ = emit(&event_tx, EngineEvent::VaultError { message }).await;
                    }
                }
                let (p, c, s) = ctx.last_filter.clone();
                ctx.emit_explorer_snapshot(p, c, s, &event_tx).await;
            }
            EngineCommand::RestoreNode { node_id } => {
                let Some(db) = ctx.db.as_mut() else {
                    continue;
                };
                match db.restore_node(&node_id) {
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
                        ctx.publish_purge(&internal_tx, &event_tx).await;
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
                        ctx.publish_purge(&internal_tx, &event_tx).await;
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
                    .get_node_any(&node_id)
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
            EngineCommand::EnqueueDownloads { node_ids, dest_dir } => {
                let Some(db) = ctx.db.as_ref() else {
                    continue;
                };
                let queued =
                    if ctx.root_key.is_none() || ctx.channel.is_none() || ctx.transport.is_none() {
                        Err("vault must be unlocked and connected to Telegram".to_owned())
                    } else {
                        prepare_downloads(db, &node_ids, &dest_dir, unix_now())
                            .map_err(|err| err.to_string())
                            .and_then(|jobs| {
                                jobs.iter()
                                    .try_for_each(|job| db.insert_transfer_job(job))
                                    .map_err(|err| err.to_string())
                            })
                    };
                if let Err(message) = queued {
                    let _ = emit(&event_tx, EngineEvent::VaultError { message }).await;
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
                ctx.cancel_transfer(&job_id);
                ctx.emit_transfer_queue(&event_tx).await;
                ctx.emit_backup_folders(&event_tx).await;
            }
            EngineCommand::ClearFinishedTransfers => {
                if let Some(db) = ctx.db.as_ref() {
                    let _ = db.clear_finished_transfer_jobs();
                }
                ctx.emit_transfer_queue(&event_tx).await;
            }
            EngineCommand::AddBackupFolder { path } => {
                ctx.add_backup_folder(&path, &internal_tx, &event_tx).await;
            }
            EngineCommand::RemoveBackupFolder { folder_id } => {
                ctx.remove_backup_folder(&folder_id, &event_tx).await;
            }
            EngineCommand::ScanBackupFolders => {
                ctx.start_folder_scan(&internal_tx, &event_tx).await;
            }
            EngineCommand::BackupIndexNow => {
                ctx.spawn_backup_now(false, &internal_tx, &event_tx).await;
            }
            EngineCommand::EnableSync => ctx.enable_sync(&internal_tx, &event_tx).await,
            EngineCommand::CheckChannelSnapshot { channel } => {
                let Some(transport) = ctx.transport.clone() else {
                    continue;
                };
                let tx = event_tx.clone();
                tokio::spawn(async move {
                    if let Ok(Some(snap)) = find_index_snapshot(transport.as_ref(), &channel).await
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
                ctx.cancel_sync_timer();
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
                    if let Err(err) = decrypt_bot_token(&rec.token_dpapi) {
                        let msg = match err {
                            SecurityError::SecretStoreUnavailable(_) => err.to_string(),
                            _ => "Bot token unreadable; remove and re-add the bot".to_owned(),
                        };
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
                    && let Ok(records) = db.list_transfer_jobs(i64::MAX as usize)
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
                    && let Ok(records) = db.list_transfer_jobs(i64::MAX as usize)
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
                    change_vault_passphrase(&db, &old_passphrase, &new_passphrase, params)?;
                    db.mark_passphrase_changed()?;
                    Ok::<_, VaultError>(())
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        let _ = emit(&event_tx, EngineEvent::PassphraseChanged).await;
                        if ctx.sync_enabled() {
                            ctx.schedule_debounced_backup(&internal_tx);
                        }
                        // Cadangan lama masih bisa dibuka dengan passphrase lama.
                        ctx.spawn_backup_now(true, &internal_tx, &event_tx).await;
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
            EngineCommand::CheckForUpdates { .. }
            | EngineCommand::DownloadAndVerifyUpdate { .. }
                if update_download.as_ref().is_some_and(|d| !d.is_finished()) =>
            {
                debug!("an update is already being downloaded");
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
                            warn!(?err, "update check failed");
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::Error {
                                    failure: err.failure(),
                                    release: None,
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
                update_download = Some(tokio::spawn(async move {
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
                            warn!(?err, "update download failed");
                            let _ = tx
                                .send(EngineEvent::UpdateStateChanged(UpdateState::Error {
                                    failure: err.failure(),
                                    release: Some(release),
                                }))
                                .await;
                        }
                    }
                }));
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
                ctx.cancel_sync_timer();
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
