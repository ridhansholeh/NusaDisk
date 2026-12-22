//! Antrean transfer persisten & *resumable* (`transfer_jobs`) dengan kontrol
//! jeda/lanjut/batal real-time serta backoff otomatis `FLOOD_WAIT`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::{DbError, TransferDirection, TransferJobRecord, TransferStatus, VaultDb};

/// Ringkasan satu job transfer yang dikirim ke UI `TransferPanel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferJobView {
    pub id: String,
    pub name: String,
    pub direction: TransferDirection,
    pub status: TransferStatus,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bps: u64,
    pub flood_wait_secs: Option<u64>,
    pub error_message: Option<String>,
    pub updated_at: i64,
}

impl From<&TransferJobRecord> for TransferJobView {
    fn from(rec: &TransferJobRecord) -> Self {
        let name = Path::new(&rec.local_path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&rec.local_path)
            .to_owned();
        Self {
            id: rec.id.clone(),
            name,
            direction: rec.direction,
            status: rec.status,
            bytes_done: rec.bytes_done,
            bytes_total: rec.bytes_total,
            speed_bps: 0,
            flood_wait_secs: None,
            error_message: rec.error_message.clone(),
            updated_at: rec.updated_at,
        }
    }
}

/// Kontrol kooperatif lintas-task untuk jeda / lanjut / batal job transfer.
#[derive(Clone, Default)]
pub struct TransferControl {
    paused: Arc<Mutex<HashSet<String>>>,
    cancelled: Arc<Mutex<HashSet<String>>>,
}

impl TransferControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pause(&self, job_id: &str) {
        self.paused.lock().unwrap().insert(job_id.to_owned());
    }

    pub fn resume(&self, job_id: &str) {
        self.paused.lock().unwrap().remove(job_id);
    }

    pub fn cancel(&self, job_id: &str) {
        self.paused.lock().unwrap().remove(job_id);
        self.cancelled.lock().unwrap().insert(job_id.to_owned());
    }

    pub fn is_paused(&self, job_id: &str) -> bool {
        self.paused.lock().unwrap().contains(job_id)
    }

    pub fn is_cancelled(&self, job_id: &str) -> bool {
        self.cancelled.lock().unwrap().contains(job_id)
    }

    pub fn clear(&self, job_id: &str) {
        self.paused.lock().unwrap().remove(job_id);
        self.cancelled.lock().unwrap().remove(job_id);
    }
}

/// Entri file hasil ekspansi path lokal (mendukung file tunggal dan folder rekursif).
#[derive(Debug, Clone)]
pub struct ExpandedUploadItem {
    pub local_path: PathBuf,
    pub parent_id: Option<String>,
    pub file_name: String,
    pub size_bytes: u64,
    pub mime_type: Option<String>,
}

/// Mengekspansi daftar path file/folder lokal menjadi daftar file terstruktur
/// sembari membuat folder virtual yang belum ada secara idempoten di `db`.
pub fn expand_upload_paths(
    db: &VaultDb,
    paths: &[PathBuf],
    root_parent: Option<&str>,
    now: i64,
) -> Result<Vec<ExpandedUploadItem>, DbError> {
    let mut items = Vec::new();
    for path in paths {
        if path.is_file() {
            items.push(build_upload_item(path, root_parent));
        } else if path.is_dir() {
            let folder_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Folder");
            let folder_id = ensure_folder_id(db, root_parent, folder_name, now)?;
            collect_dir_recursive(db, path, &folder_id, now, &mut items)?;
        }
    }
    Ok(items)
}

fn ensure_folder_id(
    db: &VaultDb,
    parent_id: Option<&str>,
    name: &str,
    now: i64,
) -> Result<String, DbError> {
    if let Some(existing) = db.find_child_by_name(parent_id, name)? {
        return Ok(existing.id);
    }
    Ok(db.create_folder(parent_id, name, now)?.id)
}

fn collect_dir_recursive(
    db: &VaultDb,
    dir: &Path,
    parent_id: &str,
    now: i64,
    out: &mut Vec<ExpandedUploadItem>,
) -> Result<(), DbError> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut sorted = Vec::new();
    for entry in entries.flatten() {
        sorted.push(entry.path());
    }
    sorted.sort();
    for path in sorted {
        if path.is_file() {
            out.push(build_upload_item(&path, Some(parent_id)));
        } else if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Folder");
            let child_folder_id = ensure_folder_id(db, Some(parent_id), name, now)?;
            collect_dir_recursive(db, &path, &child_folder_id, now, out)?;
        }
    }
    Ok(())
}

fn build_upload_item(path: &Path, parent_id: Option<&str>) -> ExpandedUploadItem {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed.bin")
        .to_owned();
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();
    ExpandedUploadItem {
        local_path: path.to_path_buf(),
        parent_id: parent_id.map(str::to_owned),
        file_name,
        size_bytes,
        mime_type: Some(mime),
    }
}

/// Membuat baris `TransferJobRecord` baru berstatus `Queued`.
pub fn new_upload_job(item: &ExpandedUploadItem, now: i64) -> TransferJobRecord {
    TransferJobRecord {
        id: Uuid::now_v7().to_string(),
        direction: TransferDirection::Upload,
        node_id: None,
        local_path: item.local_path.to_string_lossy().into_owned(),
        target_parent: item.parent_id.clone(),
        status: TransferStatus::Queued,
        bytes_total: item.size_bytes,
        bytes_done: 0,
        resume_state: None,
        error_message: None,
        updated_at: now,
    }
}

/// Membuat baris `TransferJobRecord` download baru berstatus `Queued`.
pub fn new_download_job(
    node_id: &str,
    dest_path: &Path,
    size_bytes: u64,
    now: i64,
) -> TransferJobRecord {
    TransferJobRecord {
        id: Uuid::now_v7().to_string(),
        direction: TransferDirection::Download,
        node_id: Some(node_id.to_owned()),
        local_path: dest_path.to_string_lossy().into_owned(),
        target_parent: None,
        status: TransferStatus::Queued,
        bytes_total: size_bytes,
        bytes_done: 0,
        resume_state: None,
        error_message: None,
        updated_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::RootKey;
    use crate::storage::{DEFAULT_MAX_BLOB_PLAIN_SIZE, upload_file_encrypted};
    use crate::telegram::{MockBlobTransport, TelegramChannelInfo, TelegramError};

    #[test]
    fn transfer_control_and_recursive_folder_expansion() {
        let ctrl = TransferControl::new();
        ctrl.pause("j1");
        assert!(ctrl.is_paused("j1"));
        ctrl.resume("j1");
        assert!(!ctrl.is_paused("j1"));
        ctrl.cancel("j1");
        assert!(ctrl.is_cancelled("j1"));
        ctrl.clear("j1");
        assert!(!ctrl.is_cancelled("j1"));

        let dir = std::env::temp_dir().join(format!("nusadisk-expand-test-{}", Uuid::now_v7()));
        let sub = dir.join("liburan");
        std::fs::create_dir_all(&sub).unwrap();
        let f1 = dir.join("cover.jpg");
        let f2 = sub.join("beach.png");
        std::fs::write(&f1, b"abc").unwrap();
        std::fs::write(&f2, b"defgh").unwrap();

        let db = VaultDb::open_in_memory().unwrap();
        let expanded = expand_upload_paths(&db, std::slice::from_ref(&dir), None, 100).unwrap();
        assert_eq!(expanded.len(), 2);
        let folders = db.list_all_folders().unwrap();
        assert_eq!(folders.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mock_flood_wait_retry_succeeds() {
        let dir = std::env::temp_dir().join(format!("nusadisk-flood-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hello.txt");
        std::fs::write(&file, b"hello flood wait").unwrap();

        let mut db = VaultDb::open_in_memory().unwrap();
        let transport = MockBlobTransport::new();
        transport.fail_next_upload_with_flood_wait(1);
        let root_key = RootKey::generate();
        let channel = TelegramChannelInfo {
            channel_id: 1,
            access_hash: 2,
            title: "Flood Test".to_owned(),
        };

        let first = upload_file_encrypted(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &file,
            None,
            DEFAULT_MAX_BLOB_PLAIN_SIZE,
            100,
        )
        .await;
        assert!(matches!(
            first,
            Err(crate::storage::StorageError::Telegram(
                TelegramError::FloodWait { seconds: 1 }
            ))
        ));

        let second = upload_file_encrypted(
            &mut db,
            &transport,
            &root_key,
            &channel,
            &file,
            None,
            DEFAULT_MAX_BLOB_PLAIN_SIZE,
            101,
        )
        .await
        .expect("retry after flood wait ok");
        assert_eq!(second.blobs_uploaded, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
