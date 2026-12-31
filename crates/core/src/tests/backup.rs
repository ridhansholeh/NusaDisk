use super::*;
use crate::crypto::RootKey;
use crate::db::{NodeRecord, TransferStatus};
use crate::packfile::{PackfileInput, upload_packfile_batch_streaming};
use crate::staging::Staging;
use crate::storage::{StorageError, download_file_decrypted, upload_file_encrypted_with_progress};
use crate::telegram::{MockBlobTransport, TelegramChannelInfo};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

struct Pc {
    dir: PathBuf,
    docs: PathBuf,
    db: VaultDb,
    key: RootKey,
    channel: TelegramChannelInfo,
    transport: Arc<MockBlobTransport>,
    staging: Arc<Staging>,
    now: i64,
}

impl Pc {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("nusadisk-backup-test-{}", uuid::Uuid::now_v7()));
        let docs = dir.join("Dokumen");
        fs::create_dir_all(&docs).unwrap();
        let pc = Self {
            db: VaultDb::open(&dir.join("vault.db")).unwrap(),
            key: RootKey::generate(),
            channel: TelegramChannelInfo {
                channel_id: 7,
                access_hash: 1,
                title: "Backup".to_owned(),
            },
            transport: Arc::new(MockBlobTransport::new()),
            staging: Arc::new(Staging::new(dir.join("staging"))),
            now: 1_700_000_000,
            dir,
            docs,
        };
        pc.db.add_backup_folder(pc.docs.to_str().unwrap()).unwrap();
        pc
    }

    /// Setiap tulisan mendapat waktu ubah yang berbeda.
    fn write(&mut self, name: &str, text: &str) {
        let path = self.docs.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        self.touch(name);
    }

    fn touch(&mut self, name: &str) {
        self.now += 10;
        let time = UNIX_EPOCH + Duration::from_secs(self.now as u64);
        let file = fs::File::options().write(true).open(self.docs.join(name));
        file.unwrap().set_modified(time).unwrap();
    }

    fn folder(&self) -> BackupFolder {
        self.db.list_backup_folders().unwrap().remove(0)
    }

    fn scan(&mut self) -> usize {
        self.now += 10;
        scan_folder(&self.db, &self.folder(), &self.dir.join("data"), self.now).unwrap();
        self.db.queue_backup_uploads("PC", 100, self.now).unwrap()
    }

    async fn upload(&self) {
        let (events, _events) = async_channel::unbounded();
        let (internal, _internal) = async_channel::unbounded();
        crate::engine::run_transfer_worker(
            self.dir.join("vault.db"),
            RootKey::from_bytes(*self.key.as_bytes()),
            self.channel.clone(),
            self.transport.clone(),
            Arc::new(crate::workers::BotWorkerPool::new()),
            Arc::clone(&self.staging),
            crate::transfer::TransferControl::new(),
            Arc::default(),
            events,
            internal,
        )
        .await;
    }

    async fn back_up(&mut self) -> usize {
        let queued = self.scan();
        self.upload().await;
        queued
    }

    fn node(&self, path: &str) -> Option<NodeRecord> {
        let mut node: Option<NodeRecord> = None;
        for part in path.split('/') {
            let parent = node.as_ref().map(|node| node.id.as_str());
            node = Some(self.db.find_child_by_name(parent, part).unwrap()?);
        }
        node
    }

    async fn text(&self, id: &str) -> String {
        let out = self.dir.join("unduhan");
        download_file_decrypted(
            &self.db,
            self.transport.as_ref(),
            &self.key,
            &self.channel,
            id,
            &out,
        )
        .await
        .unwrap();
        fs::read_to_string(out).unwrap()
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        // Windows menolak menghapus database yang masih terbuka.
        self.db = VaultDb::open_in_memory().unwrap();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn a_changed_file_replaces_the_backup_and_keeps_the_old_version() {
    let mut pc = Pc::new();
    pc.write("a.txt", "satu");
    pc.write("kerja/2026/b.txt", "dua");
    pc.write("~$a.docx", "sementara");
    pc.write("desktop.ini", "sistem");
    assert_eq!(pc.back_up().await, 2);
    let a = pc.node("Backup/PC/Dokumen/a.txt").unwrap();
    let b = pc.node("Backup/PC/Dokumen/kerja/2026/b.txt").unwrap();
    assert_eq!(pc.text(&a.id).await, "satu");
    assert_eq!(pc.text(&b.id).await, "dua");
    assert!(pc.node("Backup/PC/Dokumen/desktop.ini").is_none());
    assert_eq!(pc.back_up().await, 0, "tidak ada yang berubah");

    pc.write("a.txt", "satu lagi");
    fs::remove_file(pc.docs.join("kerja/2026/b.txt")).unwrap();
    assert_eq!(pc.back_up().await, 1);
    let changed = pc.node("Backup/PC/Dokumen/a.txt").unwrap();
    assert_eq!(changed.id, a.id);
    assert_eq!(changed.size_bytes, 9);
    assert_eq!(changed.modified_at, a.modified_at + 60);
    assert_eq!(pc.text(&a.id).await, "satu lagi");
    let versions = pc.db.list_versions(&a.id).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].modified_at, a.modified_at);
    assert_eq!(pc.text(&versions[0].id).await, "satu");
    // Yang dihapus di komputer tetap ada di vault.
    assert_eq!(pc.text(&b.id).await, "dua");
    assert!(pc.node("Backup/PC/Dokumen/a (2).txt").is_none());

    // Hanya waktunya yang berubah: tidak ada versi baru.
    pc.touch("a.txt");
    assert_eq!(pc.back_up().await, 1);
    assert_eq!(pc.db.list_versions(&a.id).unwrap().len(), 1);
    let folder = pc.folder();
    assert_eq!((folder.files, folder.waiting, folder.failed), (2, 0, 0));
    assert_eq!(folder.last_scan_at, Some(pc.now));
}

#[tokio::test]
async fn moved_and_deleted_backups_in_the_vault_are_respected() {
    let mut pc = Pc::new();
    pc.write("a.txt", "a1");
    pc.write("b.txt", "b1");
    pc.back_up().await;
    let a = pc.node("Backup/PC/Dokumen/a.txt").unwrap();
    let b = pc.node("Backup/PC/Dokumen/b.txt").unwrap();
    pc.db.move_nodes(std::slice::from_ref(&a.id), None).unwrap();
    pc.db.rename_node(&a.id, "pindah.txt").unwrap();
    pc.db.soft_delete_node(&b.id, pc.now).unwrap();
    assert_eq!(pc.back_up().await, 0);

    pc.write("a.txt", "a2");
    pc.write("b.txt", "b2");
    assert_eq!(pc.back_up().await, 2);
    assert_eq!(pc.node("pindah.txt").unwrap().id, a.id);
    assert_eq!(pc.text(&a.id).await, "a2");
    let new_b = pc.node("Backup/PC/Dokumen/b.txt").unwrap();
    assert_ne!(new_b.id, b.id);
    assert_eq!(pc.text(&new_b.id).await, "b2");

    // Folder tujuannya dihapus: dibuat lagi untuk file berikutnya.
    let folder = pc.node("Backup").unwrap();
    pc.db.soft_delete_node(&folder.id, pc.now).unwrap();
    pc.write("sub/c.txt", "c1");
    pc.back_up().await;
    let c = pc.node("Backup/PC/Dokumen/sub/c.txt").unwrap();
    assert_eq!(pc.text(&c.id).await, "c1");
}

#[tokio::test]
async fn adding_a_folder_again_reuses_what_is_already_in_the_vault() {
    let mut pc = Pc::new();
    pc.write("a.txt", "a1");
    pc.write("b.txt", "b1");
    pc.back_up().await;
    let ids = ["a", "b"].map(|n| pc.node(&format!("Backup/PC/Dokumen/{n}.txt")).unwrap().id);
    let folder = pc.folder();
    assert!(pc.db.remove_backup_folder(&folder.id).unwrap().is_empty());
    assert_eq!(pc.text(&ids[0]).await, "a1");

    pc.db.add_backup_folder(&folder.path).unwrap();
    pc.write("b.txt", "b2");
    assert_eq!(pc.back_up().await, 2);
    let dokumen = pc.node("Backup/PC/Dokumen").unwrap();
    let names: Vec<_> = pc.db.list_children(Some(&dokumen.id)).unwrap();
    let found: Vec<_> = names.iter().map(|node| node.id.clone()).collect();
    assert_eq!(found, ids);
    assert_eq!(pc.db.list_versions(&ids[0]).unwrap().len(), 0);
    assert_eq!(pc.db.list_versions(&ids[1]).unwrap().len(), 1);

    // Folder lain yang namanya sama tidak ikut bercampur.
    let other = pc.dir.join("lain/Dokumen");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("a.txt"), "beda").unwrap();
    pc.db.add_backup_folder(other.to_str().unwrap()).unwrap();
    let second = pc.db.list_backup_folders().unwrap().remove(1);
    scan_folder(&pc.db, &second, Path::new(""), pc.now).unwrap();
    pc.db.queue_backup_uploads("PC", 100, pc.now).unwrap();
    pc.upload().await;
    let other_a = pc.node("Backup/PC/Dokumen (2)/a.txt").unwrap();
    assert_eq!(pc.text(&other_a.id).await, "beda");
    assert_eq!(pc.text(&ids[0]).await, "a1");
}

#[tokio::test]
async fn one_failing_file_does_not_hold_back_the_others() {
    let mut pc = Pc::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        pc.write(name, name);
    }
    assert_eq!(pc.scan(), 3);
    fs::remove_file(pc.docs.join("b.txt")).unwrap();
    pc.upload().await;
    for name in ["a.txt", "c.txt"] {
        let node = pc.node(&format!("Backup/PC/Dokumen/{name}")).unwrap();
        assert_eq!(pc.text(&node.id).await, name);
    }
    let folder = pc.folder();
    assert_eq!((folder.files, folder.waiting, folder.failed), (2, 0, 1));

    // Muncul lagi: dicoba lagi. Hilang selamanya: tidak dianggap gagal lagi.
    pc.write("b.txt", "kembali");
    assert_eq!(pc.scan(), 1);
    fs::remove_file(pc.docs.join("b.txt")).unwrap();
    pc.upload().await;
    assert_eq!(pc.folder().failed, 1);
    assert_eq!(pc.scan(), 0);
    let folder = pc.folder();
    assert_eq!((folder.files, folder.waiting, folder.failed), (2, 0, 0));
    pc.write("b.txt", "akhirnya");
    assert_eq!(pc.back_up().await, 1);
    let b = pc.node("Backup/PC/Dokumen/b.txt").unwrap();
    assert_eq!(pc.text(&b.id).await, "akhirnya");
}

#[tokio::test]
async fn cancelled_paused_and_missing_backups_wait_as_expected() {
    let mut pc = Pc::new();
    pc.write("a.txt", "a");
    assert_eq!(pc.scan(), 1);
    let job = pc.db.list_transfer_jobs(10).unwrap().remove(0);
    let set = |pc: &Pc, status| {
        let total = job.bytes_total;
        pc.db
            .update_transfer_job(&job.id, status, 0, total, None, None, pc.now)
            .unwrap();
    };
    set(&pc, TransferStatus::Paused);
    pc.write("b.txt", "b");
    assert_eq!(pc.scan(), 0, "cadangan dijeda");
    let folder = pc.folder();
    assert_eq!((folder.waiting, folder.paused), (2, 1));

    set(&pc, TransferStatus::Cancelled);
    pc.db.skip_backup_upload(&job.id).unwrap();
    assert_eq!(pc.back_up().await, 1);
    assert!(pc.node("Backup/PC/Dokumen/a.txt").is_none());
    assert!(pc.node("Backup/PC/Dokumen/b.txt").is_some());
    pc.write("a.txt", "a lagi");
    assert_eq!(pc.back_up().await, 1);

    // Diska dicabut: tidak ada yang hilang dari vault maupun dari catatan.
    let away = pc.dir.join("dicabut");
    fs::rename(&pc.docs, &away).unwrap();
    assert_eq!(pc.back_up().await, 0);
    assert!(pc.folder().missing);
    fs::rename(&away, &pc.docs).unwrap();
    assert_eq!(pc.back_up().await, 0);
    let folder = pc.folder();
    assert_eq!((folder.missing, folder.files), (false, 2));
}

#[tokio::test]
async fn a_file_that_changes_while_uploading_is_not_stored() {
    let mut pc = Pc::new();
    let db_path = pc.dir.join("vault.db");
    for (name, packed) in [("besar.bin", false), ("kecil.bin", true)] {
        pc.write(name, "sebelum");
        let path = pc.docs.join(name);
        let changing = path.clone();
        let on_progress: Arc<dyn Fn(u64) + Send + Sync> =
            Arc::new(move |_| fs::write(&changing, "sesudah").unwrap());
        let never = || Arc::new(|| false) as Arc<dyn Fn() -> bool + Send + Sync>;
        if packed {
            let input = PackfileInput {
                local_path: path,
                staged: None,
                parent_id: None,
                file_name: name.to_owned(),
                mime_type: None,
                job_id: None,
            };
            let outcome = upload_packfile_batch_streaming(
                &db_path,
                &pc.staging,
                pc.transport.as_ref(),
                &pc.key,
                &pc.channel,
                &[input],
                1 << 20,
                pc.now,
                on_progress,
                never(),
            )
            .await
            .unwrap();
            assert_eq!((outcome.nodes.len(), outcome.failed.len()), (0, 1));
        } else {
            let outcome = upload_file_encrypted_with_progress(
                &db_path,
                pc.transport.as_ref(),
                &pc.key,
                &pc.channel,
                &path,
                None,
                None,
                1 << 20,
                pc.now,
                None,
                on_progress,
                Arc::new(|_, _| {}),
                never(),
            )
            .await;
            assert!(matches!(outcome, Err(StorageError::ChangedDuringUpload)));
        }
        assert!(pc.node(name).is_none());
    }
    assert_eq!(pc.db.vault_stats().unwrap().telegram_blob_count, 0);
    assert_eq!(pc.db.count_pending_telegram_deletes().unwrap(), 2);
}

#[test]
fn uploads_started_by_the_user_go_first() {
    let mut pc = Pc::new();
    pc.write("cadangan.txt", "a");
    assert_eq!(pc.scan(), 1);
    let own = pc.dir.join("sendiri.txt");
    fs::write(&own, "b").unwrap();
    let item = crate::transfer::upload_item(&own, None);
    let job = crate::transfer::new_upload_job(&item, pc.now);
    pc.db.insert_transfer_job(&job).unwrap();
    assert_eq!(pc.db.list_transfer_jobs(10).unwrap()[0].id, job.id);

    // Catatan cadangan berisi path komputer ini, jadi tidak ikut ke Telegram.
    pc.db.sanitize_for_snapshot().unwrap();
    assert!(pc.db.list_backup_folders().unwrap().is_empty());
}

#[test]
fn a_large_file_that_keeps_changing_is_not_uploaded_every_time() {
    let mut pc = Pc::new();
    pc.write("mesin.vhdx", "");
    let file = fs::File::options()
        .write(true)
        .open(pc.docs.join("mesin.vhdx"));
    file.unwrap().set_len(256 << 20).unwrap();
    pc.touch("mesin.vhdx");
    // Unggahannya gagal karena filenya berubah lagi.
    let fail = |pc: &Pc| {
        let job = pc.db.list_transfer_jobs(10).unwrap().remove(0);
        let failed = TransferStatus::Failed;
        pc.db
            .update_transfer_job(&job.id, failed, 0, job.bytes_total, None, None, pc.now)
            .unwrap();
    };
    assert_eq!(pc.scan(), 1, "file baru langsung diunggah");
    fail(&pc);
    assert_eq!(pc.scan(), 1, "gagal tanpa berubah: langsung dicoba lagi");
    fail(&pc);

    for _ in 0..8 {
        pc.now += 15 * 60;
        pc.touch("mesin.vhdx");
        assert_eq!(pc.scan(), 0);
    }
    pc.now += 15 * 60;
    pc.touch("mesin.vhdx");
    assert_eq!(pc.scan(), 1, "terus berubah, tetapi jedanya sudah lewat");
    fail(&pc);

    pc.touch("mesin.vhdx");
    assert_eq!(pc.scan(), 0);
    pc.now += QUIET_SECS;
    assert_eq!(pc.scan(), 1, "sudah tidak berubah lagi");
}

#[test]
fn overlapping_folders_are_refused() {
    let pc = Pc::new();
    let existing = pc.db.list_backup_folders().unwrap();
    let (inside, beside) = (pc.docs.join("sub"), pc.dir.join("Dokumen 2"));
    fs::create_dir_all(&inside).unwrap();
    fs::create_dir_all(&beside).unwrap();
    let check = |path: &Path| check_new_folder(path, &existing, &pc.dir.join("data"));
    assert_eq!(check(&inside), Err(BackupRejection::Overlaps));
    assert_eq!(check(&pc.dir), Err(BackupRejection::Overlaps));
    assert_eq!(check(&pc.docs), Err(BackupRejection::Overlaps));
    assert_eq!(
        check(&pc.dir.join("hilang")),
        Err(BackupRejection::NotAFolder)
    );
    assert_eq!(check(&beside), Ok(()));
    let own = pc.dir.join("data/staging");
    fs::create_dir_all(&own).unwrap();
    assert_eq!(check(&own), Err(BackupRejection::OwnData));
    assert_eq!(check(own.parent().unwrap()), Err(BackupRejection::OwnData));
}
