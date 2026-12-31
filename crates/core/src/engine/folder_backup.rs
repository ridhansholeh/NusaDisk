//! Cadangan folder otomatis di engine: jadwal pemeriksaan dan antrean unggahnya.

use std::path::Path;
use std::time::Duration;

use crate::backup::{SCAN_INTERVAL_SECS, check_new_folder, device_name, scan_folder};

use super::*;

/// Banyaknya file yang masuk antrean sekaligus; sisanya menyusul setelah selesai.
const QUEUE_BATCH: usize = 200;

/// Memicu pemeriksaan berkala selama engine berjalan.
pub(super) fn spawn_scan_timer(internal_tx: Sender<InternalEvent>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(SCAN_INTERVAL_SECS)).await;
            if internal_tx
                .send(InternalEvent::FolderScanDue)
                .await
                .is_err()
            {
                break;
            }
        }
    });
}

impl EngineContext {
    pub(super) async fn emit_backup_folders(&self, event_tx: &Sender<EngineEvent>) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        match db.list_backup_folders() {
            Ok(folders) => {
                let scanning = self.folder_scan_running;
                let event = EngineEvent::BackupFoldersUpdated { folders, scanning };
                let _ = emit(event_tx, event).await;
            }
            Err(err) => warn!(?err, "failed to list backup folders"),
        }
    }

    pub(super) async fn add_backup_folder(
        &mut self,
        path: &Path,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let existing = db.list_backup_folders().unwrap_or_default();
        if let Err(reason) = check_new_folder(path, &existing, &self.data_dir) {
            let _ = emit(event_tx, EngineEvent::BackupFolderRejected(reason)).await;
            return;
        }
        if let Err(err) = db.add_backup_folder(&path.to_string_lossy()) {
            let message = err.to_string();
            let _ = emit(event_tx, EngineEvent::VaultError { message }).await;
            return;
        }
        self.start_folder_scan(internal_tx, event_tx).await;
        self.emit_backup_folders(event_tx).await;
    }

    pub(super) async fn remove_backup_folder(
        &mut self,
        folder_id: &str,
        event_tx: &Sender<EngineEvent>,
    ) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        match db.remove_backup_folder(folder_id) {
            Ok(jobs) => jobs.iter().for_each(|job_id| self.cancel_transfer(job_id)),
            Err(err) => warn!(?err, "failed to remove backup folder"),
        }
        self.emit_transfer_queue(event_tx).await;
        self.emit_backup_folders(event_tx).await;
    }

    /// Memeriksa semua folder di thread sendiri: folder besar bisa lama dibaca, dan
    /// aplikasi tidak boleh menunggunya saat ditutup.
    pub(super) async fn start_folder_scan(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        if self.root_key.is_none() || self.transport.is_none() {
            return;
        }
        if self.folder_scan_running {
            self.folder_scan_again = true;
            return;
        }
        let folders = self
            .db
            .as_ref()
            .and_then(|db| db.list_backup_folders().ok())
            .unwrap_or_default();
        if folders.is_empty() {
            return;
        }
        let (db_path, data_dir) = (self.db_path.clone(), self.data_dir.clone());
        let tx = internal_tx.clone();
        let spawned = thread::Builder::new()
            .name("nusadisk-folder-scan".to_owned())
            .spawn(move || {
                let scanned = VaultDb::open_existing(&db_path).and_then(|db| {
                    folders
                        .iter()
                        .try_for_each(|folder| scan_folder(&db, folder, &data_dir, unix_now()))
                });
                if let Err(err) = scanned {
                    warn!(?err, "folder backup scan failed");
                }
                let _ = tx.send_blocking(InternalEvent::FolderScanFinished);
            });
        self.folder_scan_running = spawned.is_ok();
        self.emit_backup_folders(event_tx).await;
    }

    pub(super) async fn finish_folder_scan(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        self.folder_scan_running = false;
        if std::mem::take(&mut self.folder_scan_again) {
            self.start_folder_scan(internal_tx, event_tx).await;
        }
        self.queue_folder_backup(internal_tx, event_tx).await;
        self.emit_backup_folders(event_tx).await;
    }

    /// Mengantrekan file cadangan berikutnya bila yang sebelumnya sudah selesai.
    pub(super) async fn queue_folder_backup(
        &mut self,
        internal_tx: &Sender<InternalEvent>,
        event_tx: &Sender<EngineEvent>,
    ) {
        // Sebelum sync pertama, foldernya mungkin sudah dibuat dari perangkat ini.
        if self.root_key.is_none() || (self.sync_enabled() && !self.sync_ready) {
            return;
        }
        let Some(db) = self.db.as_ref() else {
            return;
        };
        match db.queue_backup_uploads(&device_name(), QUEUE_BATCH, unix_now()) {
            Ok(0) => {}
            Ok(_) => {
                self.emit_transfer_queue(event_tx).await;
                self.start_transfer_worker_if_idle(internal_tx, event_tx)
                    .await;
            }
            Err(err) => warn!(?err, "failed to queue folder backup"),
        }
    }

    pub(super) fn cancel_transfer(&self, job_id: &str) {
        self.transfer_control.cancel(job_id);
        let Some(db) = self.db.as_ref() else {
            return;
        };
        if let Ok(Some(job)) = db.get_transfer_job(job_id)
            && !matches!(job.status, TransferStatus::Completed)
        {
            let _ = db.update_transfer_job(
                job_id,
                TransferStatus::Cancelled,
                job.bytes_done,
                job.bytes_total,
                None,
                None,
                unix_now(),
            );
        }
        let _ = db.skip_backup_upload(job_id);
    }
}
