//! Worker antrean unggah dan unduh, serta laporan kemajuannya.

use std::time::{Duration, Instant};

use crate::db::{TransferDirection, TransferStatus};
use crate::packfile::{
    DEFAULT_PACKFILE_TARGET_BYTES, PACKFILE_FILE_THRESHOLD_BYTES, PackfileInput,
    upload_packfile_batch_streaming,
};
use crate::staging::{ClaimOutcome, UploadClaim, upload_staged_file};
use crate::storage::{
    DEFAULT_MAX_BLOB_PLAIN_SIZE, StorageError, download_file_decrypted_with_progress,
    upload_file_encrypted_with_progress,
};
use crate::telegram::{BlobTransport, TelegramError};
use crate::transfer::TransferJobView;

use super::*;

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
pub(crate) async fn run_transfer_worker(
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
                        job_id: Some(job.id.clone()),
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
                            let failed: HashMap<usize, &str> = outcome
                                .failed
                                .iter()
                                .map(|(index, message)| (*index, message.as_str()))
                                .collect();
                            for (index, job) in batch.iter().enumerate() {
                                let error = failed.get(&index).copied();
                                let (status, done) = match error {
                                    Some(_) => (TransferStatus::Failed, 0),
                                    None => (TransferStatus::Completed, job.bytes_total),
                                };
                                let _ = db.update_transfer_job(
                                    &job.id,
                                    status,
                                    done,
                                    job.bytes_total,
                                    None,
                                    error,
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
                            Some(&job.id),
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
