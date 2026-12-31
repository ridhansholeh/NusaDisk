use super::*;
use crate::db::DriveBacklog;
use crate::packfile::{
    DEFAULT_PACKFILE_TARGET_BYTES, PackfileInput, upload_packfile_batch_streaming,
};
use crate::storage::download_file_decrypted_with_progress;
use crate::storage::{StorageError, load_file_map, read_map_range};
use crate::telegram::MockBlobTransport;
use crate::telegram::TelegramChannelInfo;
use std::io::Read as _;
use std::time::Duration;

const SEG: usize = SEGMENT_SIZE as usize;

struct Vault {
    dir: PathBuf,
    db: VaultDb,
    staging: Arc<Staging>,
    key: RootKey,
    transport: Arc<MockBlobTransport>,
    channel: TelegramChannelInfo,
}

impl Vault {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nusadisk-staging-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self {
            db: VaultDb::open(&dir.join("vault.db")).unwrap(),
            staging: Arc::new(Staging::new(dir.join("staging"))),
            key: RootKey::generate(),
            transport: Arc::new(MockBlobTransport::new()),
            channel: TelegramChannelInfo {
                channel_id: 7,
                access_hash: 1,
                title: "Uji".to_owned(),
            },
            dir,
        }
    }

    fn db_path(&self) -> PathBuf {
        self.dir.join("vault.db")
    }

    fn create(&mut self, name: &str) -> Arc<StagedFile> {
        let node = self.db.create_staged_file(None, name, 100).unwrap();
        let file = self.get(&node.id);
        assert!(file.begin_write());
        file
    }

    fn get(&self, id: &str) -> Arc<StagedFile> {
        self.staging.get(&self.db, &self.key, id).unwrap().unwrap()
    }

    fn close(&mut self, file: &Arc<StagedFile>) {
        assert!(self.staging.end_write(file, &mut self.db, 100).unwrap());
    }

    /// Membuka file yang sudah ada untuk ditulis, seperti yang dilakukan drive.
    fn open(&mut self, id: &str) -> Arc<StagedFile> {
        let node = self.db.get_node(id).unwrap().unwrap();
        let file = self.staging.edit(&self.db, &self.key, &node).unwrap();
        let file = file.unwrap();
        assert!(file.begin_write());
        file
    }

    async fn write(&mut self, file: &StagedFile, bytes: &[u8], offset: u64) {
        file.begin_change(&mut self.db, 200).unwrap();
        let end = offset + bytes.len() as u64;
        while let Some((from, len)) = file.missing_base(offset, end).unwrap() {
            file.fill_base(from, &self.old(file, from, len).await)
                .unwrap();
        }
        file.write_at(bytes, offset).unwrap();
    }

    async fn old(&self, file: &StagedFile, offset: u64, len: usize) -> Vec<u8> {
        let map = load_file_map(&self.db, file.node_id()).unwrap();
        let telegram = self.transport.as_ref();
        read_map_range(&map, telegram, &self.key, &self.channel, offset, len)
            .await
            .unwrap()
    }

    /// Isi file seperti yang terlihat di drive.
    async fn view(&self, file: &StagedFile) -> Vec<u8> {
        let mut out = vec![0; file.size() as usize];
        let mut done = 0;
        while done < out.len() {
            done += match file.read_at(&mut out[done..], done as u64).unwrap() {
                StagedRead::Local(len) => len,
                StagedRead::Base(len) => {
                    let old = self.old(file, done as u64, len).await;
                    out[done..done + len].copy_from_slice(&old);
                    len
                }
                StagedRead::Uploaded => panic!("belum diunggah"),
            };
        }
        out
    }

    async fn save(&mut self, id: &str, bytes: &[u8]) {
        let file = self.open(id);
        file.begin_change(&mut self.db, 200).unwrap();
        file.set_len(0).unwrap();
        self.write(&file, bytes, 0).await;
        self.close(&file);
        let claim = self.claim(id);
        self.upload(&claim, || false).await.unwrap();
    }

    async fn uploaded(&mut self, name: &str, bytes: &[u8]) -> String {
        let id = self.add(name, bytes);
        let claim = self.claim(&id);
        self.upload(&claim, || false).await.unwrap();
        id
    }

    fn versions(&self) -> Vec<NodeRecord> {
        let trash = self.db.list_trashed_nodes(None).unwrap();
        trash.into_iter().map(|item| item.node).collect()
    }

    fn deletes(&self) -> usize {
        self.db.count_pending_telegram_deletes().unwrap()
    }

    fn add(&mut self, name: &str, content: &[u8]) -> String {
        let file = self.create(name);
        file.write_at(content, 0).unwrap();
        self.close(&file);
        file.node_id().to_owned()
    }

    fn claim(&self, id: &str) -> UploadClaim {
        match self.staging.claim(&self.db, &self.key, id).unwrap() {
            ClaimOutcome::Ready(claim) => claim,
            _ => panic!("file cannot be claimed"),
        }
    }

    async fn upload(
        &self,
        claim: &UploadClaim,
        abort: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<StagedUpload, StorageError> {
        upload_staged_file(
            &self.db_path(),
            &self.staging,
            self.transport.as_ref(),
            &self.key,
            &self.channel,
            claim,
            200,
            Arc::new(|_| {}),
            Arc::new(abort),
        )
        .await
    }

    async fn download(&self, id: &str) -> Vec<u8> {
        let dest = self.dir.join("hasil");
        download_file_decrypted_with_progress(
            &self.db_path(),
            self.transport.as_ref(),
            &self.key,
            &self.channel,
            id,
            &dest,
            Arc::new(|_| {}),
            Arc::new(|| false),
        )
        .await
        .unwrap();
        fs::read(dest).unwrap()
    }

    fn disk_bytes(&self) -> u64 {
        subdirs(self.staging.dir())
            .iter()
            .map(|d| dir_size(d))
            .sum()
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        // Windows menolak menghapus database yang masih terbuka.
        self.db = VaultDb::open_in_memory().unwrap();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    rand::fill(&mut bytes[..]);
    bytes
}

fn content(file: &Arc<StagedFile>) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.reader().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn scattered_writes_and_resizes_behave_like_a_normal_file() {
    let mut vault = Vault::new();
    let file = vault.create("acak.bin");
    let mut model = Vec::new();
    for step in 0..150 {
        let offset = rand::random_range(0..3 * SEG);
        if step % 10 == 9 {
            file.set_len(offset as u64).unwrap();
            model.resize(offset, 0);
        } else {
            let len = [1, 700, 65_536, SLOT_SIZE][step % 4];
            let offset = if step % 3 == 0 {
                offset - offset % SLOT_SIZE
            } else {
                offset
            };
            let bytes = random(len);
            file.write_at(&bytes, offset as u64).unwrap();
            model.resize(model.len().max(offset + len), 0);
            model[offset..offset + len].copy_from_slice(&bytes);
        }
    }
    assert!(content(&file) == model);
    assert_eq!(file.size(), model.len() as u64);
    let id = file.node_id().to_owned();
    vault.close(&file);
    assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());

    // Dibuka lagi setelah aplikasi dimulai ulang.
    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());
    assert!(content(&vault.get(&id)) == model);
}

#[test]
fn staged_data_is_encrypted_and_tampering_is_detected() {
    let mut vault = Vault::new();
    let secret = b"rahasia sekali ".repeat(200_000);
    let id = vault.add("rahasia.txt", &secret);
    let path = vault.dir.join("staging").join(&id).join("0.seg");
    let mut raw = fs::read(&path).unwrap();
    assert!(!raw.windows(15).any(|w| w == b"rahasia sekali "));

    // Menukar dua blok yang masing-masing sah tetap ketahuan.
    let (first, rest) = raw.split_at_mut(SLOT_ON_DISK as usize);
    first.swap_with_slice(&mut rest[..SLOT_ON_DISK as usize]);
    fs::write(&path, &raw).unwrap();
    vault.staging.lock();
    let mut out = [0u8; 8];
    let err = vault.get(&id).read_at(&mut out, 0).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn small_files_stay_small_on_disk() {
    let mut vault = Vault::new();
    vault.add("kecil.txt", b"halo");
    assert!(vault.staging.used_bytes() < 100);
}

#[tokio::test]
async fn uploaded_files_download_with_the_right_hash_at_every_size() {
    let mut vault = Vault::new();
    for size in [
        1,
        SLOT_SIZE,
        SEG,
        SEG + 1,
        2 * SEG,
        3 * SEG + 5,
        7 * SEG - 1,
    ] {
        let bytes = random(size);
        let id = vault.add(&format!("{size}.bin"), &bytes);
        let done = vault.upload(&vault.claim(&id), || false).await.unwrap();
        assert_eq!(done.hash, *blake3::hash(&bytes).as_bytes(), "{size}");
        assert!(!done.deduplicated);
        assert!(vault.download(&id).await == bytes, "{size}");
    }
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
}

#[tokio::test]
async fn a_file_larger_than_the_free_space_leaves_while_it_is_being_written() {
    let mut vault = Vault::new();
    let bytes = random(6 * SEG + 1000);
    let file = vault.create("besar.iso");
    let id = file.node_id().to_owned();
    assert!(matches!(
        vault.staging.claim(&vault.db, &vault.key, &id).unwrap(),
        ClaimOutcome::Busy
    ));
    file.start_rolling();
    let claim = vault.claim(&id);
    let db_path = vault.db_path();
    let write = async {
        let mut most = 0;
        for (index, chunk) in bytes.chunks(SLOT_SIZE).enumerate() {
            file.write_at(chunk, (index * SLOT_SIZE) as u64).unwrap();
            while file.can_free_space() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            most = most.max(vault.staging.used_bytes());
        }
        // Header di awal file masih bisa ditulis ulang, tetapi segmen yang
        // sudah berangkat tidak.
        file.write_at(b"HEADER", 0).unwrap();
        assert!(file.write_at(b"x", SEGMENT_SIZE).is_err());
        assert!(file.set_len(SEGMENT_SIZE).is_err());
        let mut out = [0u8; 4];
        assert_eq!(
            file.read_at(&mut out, SEGMENT_SIZE).unwrap(),
            StagedRead::Uploaded
        );
        let mut db = VaultDb::open(&db_path).unwrap();
        assert!(vault.staging.end_write(&file, &mut db, 100).unwrap());
        most
    };
    let (most, done) = tokio::join!(write, vault.upload(&claim, || false));
    assert!(most <= 3 * SEGMENT_SIZE, "{most}");

    let mut expected = bytes.clone();
    expected[..6].copy_from_slice(b"HEADER");
    assert_eq!(done.unwrap().hash, *blake3::hash(&expected).as_bytes());
    assert!(vault.download(&id).await == expected);
    assert!(!file.begin_write());
}

#[tokio::test]
async fn an_interrupted_upload_continues_after_a_restart() {
    let mut vault = Vault::new();
    let bytes = random(3 * SEG + 10);
    let id = vault.add("lanjut.bin", &bytes);
    let claim = vault.claim(&id);
    let file = Arc::clone(claim.file());
    let stop = move || !file.state().uploaded.is_empty();
    assert!(vault.upload(&claim, stop).await.is_err());
    drop(claim);

    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    vault.staging.recover(&mut vault.db, 300).unwrap();
    let done = vault.upload(&vault.claim(&id), || false).await.unwrap();
    assert_eq!(done.hash, *blake3::hash(&bytes).as_bytes());
    assert!(vault.download(&id).await == bytes);
    assert_eq!(vault.db.get_file_extents(&id).unwrap().len(), 4);
}

#[tokio::test]
async fn small_files_share_one_blob_and_photos_get_a_thumbnail() {
    let mut vault = Vault::new();
    let mut photo = Vec::new();
    image::RgbImage::new(40, 30)
        .write_to(&mut io::Cursor::new(&mut photo), image::ImageFormat::Png)
        .unwrap();
    let known = random(5000);
    let old = vault.add("lama.bin", &known);
    vault.upload(&vault.claim(&old), || false).await.unwrap();

    let contents = [photo, random(SLOT_SIZE + 9), b"teks".to_vec(), known];
    let names = ["foto.png", "b.bin", "c.txt", "salinan.bin"];
    let ids: Vec<_> = names
        .iter()
        .zip(&contents)
        .map(|(name, bytes)| vault.add(name, bytes))
        .collect();
    let claims: Vec<_> = ids.iter().map(|id| vault.claim(id)).collect();
    let inputs: Vec<_> = claims
        .iter()
        .map(|claim| PackfileInput {
            local_path: PathBuf::new(),
            staged: Some(Arc::clone(claim.file())),
            parent_id: None,
            file_name: String::new(),
            mime_type: None,
            job_id: None,
        })
        .collect();
    let done = upload_packfile_batch_streaming(
        &vault.db_path(),
        &vault.staging,
        vault.transport.as_ref(),
        &vault.key,
        &vault.channel,
        &inputs,
        DEFAULT_PACKFILE_TARGET_BYTES,
        300,
        Arc::new(|_| {}),
        Arc::new(|| false),
    )
    .await
    .unwrap();
    assert_eq!((done.blobs_uploaded, done.deduplicated_count), (1, 1));
    for (id, bytes) in ids.iter().zip(&contents) {
        assert!(vault.download(id).await == *bytes);
    }
    let node = vault.db.get_node(&ids[0]).unwrap().unwrap();
    assert_eq!(node.mime_type.as_deref(), Some("image/png"));
    assert!(vault.db.get_thumbnail(&ids[0]).unwrap().is_some());
    assert_eq!(vault.db.list_children(None).unwrap().len(), 5);
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
}

#[test]
fn a_failed_upload_waits_before_it_is_tried_again() {
    let mut vault = Vault::new();
    let id = vault.create("a.bin").node_id().to_owned();
    let ensure = |now, retry_before| {
        let job = new_staged_job(&id, "a.bin", 9, now);
        let active = vault.db.ensure_staged_upload(&job, retry_before).unwrap();
        (active, vault.db.list_transfer_jobs(10).unwrap())
    };
    let finish = |status, now| {
        let job = &vault.db.list_transfer_jobs(10).unwrap()[0].id;
        vault
            .db
            .update_transfer_job(job, status, 0, 9, None, None, now)
            .unwrap();
    };
    let (_, first) = ensure(100, 85);
    assert_eq!(ensure(101, 86), (true, first.clone()));
    finish(TransferStatus::Failed, 110);
    let (active, jobs) = ensure(112, 97);
    assert!(active && jobs.len() == 1 && jobs[0].status == TransferStatus::Failed);
    let (active, jobs) = ensure(130, 115);
    assert!(active && jobs.len() == 1 && jobs[0].status == TransferStatus::Queued);
    assert_ne!(jobs[0].id, first[0].id);
    finish(TransferStatus::Paused, 131);
    assert!(!ensure(200, 185).0);
}

#[tokio::test]
async fn the_transfer_worker_uploads_what_the_drive_received() {
    let mut vault = Vault::new();
    // Di atas batas packfile, jadi berjalan sebagai unggahan tersendiri.
    let large = random(crate::packfile::PACKFILE_FILE_THRESHOLD_BYTES as usize + 1);
    let contents = [
        b"satu".to_vec(),
        large,
        b"tiga".to_vec(),
        b"dihapus".to_vec(),
    ];
    let ids: Vec<_> = ["a.txt", "b.bin", "c.txt", "d.txt"]
        .iter()
        .zip(&contents)
        .map(|(name, bytes)| vault.add(name, bytes))
        .collect();
    vault
        .staging
        .queue_uploads(&mut vault.db, 200, 200)
        .unwrap();
    vault.staging.discard(&mut vault.db, &ids[3], 200).unwrap();
    // Sedang dipegang unggahan lain: ditunggu, bukan dilewatkan.
    let claim = vault.claim(&ids[0]);
    let free_later = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(claim);
    });

    let (events, _events) = async_channel::unbounded();
    let (internal, _internal) = async_channel::unbounded();
    let uploaded = tokio::time::timeout(
        Duration::from_secs(60),
        crate::engine::run_transfer_worker(
            vault.db_path(),
            RootKey::from_bytes(*vault.key.as_bytes()),
            vault.channel.clone(),
            vault.transport.clone(),
            Arc::new(crate::workers::BotWorkerPool::new()),
            Arc::clone(&vault.staging),
            crate::transfer::TransferControl::new(),
            Arc::default(),
            events,
            internal,
        ),
    )
    .await
    .unwrap();
    assert!(uploaded);
    free_later.await.unwrap();
    for (id, bytes) in ids.iter().zip(&contents).take(3) {
        assert!(vault.download(id).await == *bytes);
    }
    assert!(vault.db.get_node(&ids[3]).unwrap().is_none());
    let jobs = vault.db.list_transfer_jobs(10).unwrap();
    assert_eq!(jobs.len(), 4);
    for job in jobs {
        let expected = match job.node_id == Some(ids[3].clone()) {
            true => TransferStatus::Cancelled,
            false => TransferStatus::Completed,
        };
        assert_eq!(job.status, expected);
    }
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
}

#[tokio::test]
async fn an_identical_file_is_not_uploaded_twice() {
    let mut vault = Vault::new();
    let bytes = random(SEG + 1);
    let first = vault.add("a.bin", &bytes);
    vault.upload(&vault.claim(&first), || false).await.unwrap();
    let second = vault.add("b.bin", &bytes);
    let done = vault.upload(&vault.claim(&second), || false).await.unwrap();
    assert!(done.deduplicated);
    let blobs = |id: &str| -> Vec<_> {
        let extents = vault.db.get_file_extents(id).unwrap();
        extents.iter().map(|extent| extent.blob_id).collect()
    };
    assert_eq!(blobs(&first), blobs(&second));
    assert!(vault.download(&second).await == bytes);
}

#[tokio::test]
async fn interrupted_copies_are_discarded_but_finished_files_are_kept() {
    let mut vault = Vault::new();
    let kept = vault.add("selesai.bin", b"penting");
    let file = vault.create("putus.bin");
    let cut = file.node_id().to_owned();
    file.write_at(&random(3 * SEG), 0).unwrap();
    file.start_rolling();
    let claim = vault.claim(&cut);
    let sent = Arc::clone(claim.file());
    let stop = move || !sent.state().uploaded.is_empty();
    assert!(vault.upload(&claim, stop).await.is_err());
    drop((claim, file));

    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    vault.staging.recover(&mut vault.db, 300).unwrap();
    assert!(vault.db.get_node(&cut).unwrap().is_none());
    // Segmen yang telanjur terkirim ikut dibersihkan dari Telegram.
    assert_eq!(vault.db.count_pending_telegram_deletes().unwrap(), 1);
    assert_eq!(content(&vault.get(&kept)), b"penting");
    assert_eq!(vault.staging.used_bytes(), vault.disk_bytes());
}

#[tokio::test]
async fn purging_a_file_during_its_upload_stops_it_cleanly() {
    let mut vault = Vault::new();
    let id = vault.add("hapus.bin", &random(2 * SEG));
    let claim = vault.claim(&id);
    vault
        .db
        .purge_nodes(std::slice::from_ref(&id), 300)
        .unwrap();
    assert!(vault.upload(&claim, || false).await.is_err());
    assert_eq!(vault.db.count_pending_telegram_deletes().unwrap(), 1);
    drop(claim);
    vault
        .staging
        .queue_uploads(&mut vault.db, 300, 300)
        .unwrap();
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));
}

#[test]
fn only_finished_files_with_real_names_are_queued() {
    let mut vault = Vault::new();
    let id = vault.add("laporan.docx", b"isi");
    let temp = vault.add("~$laporan.docx", b"kunci");
    let empty = vault.add("kosong.txt", b"");
    let _open = vault.create("masih-ditulis.bin");
    let queue = |vault: &mut Vault, before| {
        let queued = vault.staging.queue_uploads(&mut vault.db, before, 300);
        queued.unwrap()
    };
    assert_eq!(queue(&mut vault, 99), 0);
    assert_eq!(queue(&mut vault, 100), 1);
    assert_eq!(queue(&mut vault, 100), 0);
    let jobs = vault.db.list_transfer_jobs(10).unwrap();
    assert_eq!(jobs[0].node_id.as_deref(), Some(id.as_str()));
    assert!(!vault.db.is_staged(&empty).unwrap());

    // Aplikasi mengganti nama file sementaranya menjadi nama akhir.
    vault
        .db
        .relocate_node(&temp, None, "final.docx", None, 300)
        .unwrap();
    assert_eq!(queue(&mut vault, 100), 1);

    // Dibuka untuk ditulis lagi: job lamanya ditarik.
    vault.open(&id).begin_change(&mut vault.db, 200).unwrap();
    assert_eq!(vault.db.list_transfer_jobs(10).unwrap().len(), 1);
    assert_eq!(queue(&mut vault, 100), 0);
}

#[tokio::test]
async fn edits_keep_the_old_version_and_upload_only_what_changed() {
    let mut vault = Vault::new();
    let mut model = random(4 * SEG + 1000);
    let old = model.clone();
    let id = vault.uploaded("besar.bin", &old).await;
    let before = vault.db.get_node(&id).unwrap().unwrap();
    assert_eq!(vault.db.vault_stats().unwrap().telegram_blob_count, 5);

    // Dibuka untuk ditulis tetapi tidak diubah: tidak terjadi apa-apa.
    let file = vault.open(&id);
    assert!(!vault.staging.end_write(&file, &mut vault.db, 200).unwrap());
    assert!(!vault.db.is_staged(&id).unwrap());

    // Tulisan kecil di segmen ke-2, melintasi batas slot.
    let file = vault.open(&id);
    let at = SEG + SLOT_SIZE - 3;
    vault.write(&file, b"BERUBAH", at as u64).await;
    model[at..at + 7].copy_from_slice(b"BERUBAH");
    assert!(vault.view(&file).await == model);
    // Hanya dua slot yang tersimpan di komputer.
    assert!(vault.staging.used_bytes() <= 2 * SLOT_ON_DISK);
    vault.close(&file);

    // Sampai selesai diunggah, aplikasi tetap memakai isi lama.
    assert!(vault.download(&id).await == old);
    assert_eq!(
        vault.db.get_node(&id).unwrap().unwrap().blake3_hash,
        before.blake3_hash
    );
    // Unggahan dilanjutkan setelah aplikasi dimulai ulang.
    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    vault.staging.recover(&mut vault.db, 300).unwrap();
    let claim = vault.claim(&id);
    let done = vault.upload(&claim, || false).await.unwrap();
    assert_eq!(done.hash, *blake3::hash(&model).as_bytes());
    assert!(vault.download(&id).await == model);
    assert_eq!(vault.db.vault_stats().unwrap().telegram_blob_count, 6);
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));

    // Isi lama utuh di Sampah dan bisa dipulihkan.
    let [version] = &vault.versions()[..] else {
        panic!("harus ada satu versi lama");
    };
    assert_eq!(
        (&version.name, version.size_bytes, version.modified_at),
        (&before.name, before.size_bytes, before.modified_at)
    );
    vault.db.restore_node(&version.id).unwrap();
    assert!(vault.download(&version.id).await == old);

    // Menghapus versi lama tidak menyentuh blob yang masih dipakai versi baru.
    vault
        .db
        .purge_nodes(std::slice::from_ref(&version.id), 300)
        .unwrap();
    assert_eq!(vault.deletes(), 1);
    assert!(vault.download(&id).await == model);
}

#[tokio::test]
async fn scattered_edits_of_an_old_file_behave_like_a_normal_file() {
    for round in 0..6 {
        let mut vault = Vault::new();
        let mut model = random(2 * SEG + rand::random_range(0..SEG));
        let id = vault.uploaded("acak.bin", &model).await;
        let file = vault.open(&id);
        for step in 0..25 {
            let offset = rand::random_range(0..3 * SEG);
            if step % 8 == 7 - round {
                file.begin_change(&mut vault.db, 200).unwrap();
                file.set_len(offset as u64).unwrap();
                model.resize(offset, 0);
            } else {
                let bytes = random([1, 700, 65_536, SLOT_SIZE][step % 4]);
                vault.write(&file, &bytes, offset as u64).await;
                model.resize(model.len().max(offset + bytes.len()), 0);
                model[offset..offset + bytes.len()].copy_from_slice(&bytes);
            }
            if step % 5 == 0 {
                assert!(vault.view(&file).await == model, "{round} {step}");
            }
        }
        vault.close(&file);
        vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
        assert!(vault.view(&vault.get(&id)).await == model, "{round}");
        let claim = vault.claim(&id);
        let done = vault.upload(&claim, || false).await.unwrap();
        assert_eq!(done.hash, *blake3::hash(&model).as_bytes());
        assert!(vault.download(&id).await == model, "{round}");
    }
}

#[tokio::test]
async fn an_interrupted_edit_leaves_the_old_file_alone() {
    let mut vault = Vault::new();
    let old = random(2 * SEG);
    let id = vault.uploaded("penting.bin", &old).await;
    let before = vault.db.get_node(&id).unwrap().unwrap();
    let file = vault.open(&id);
    file.begin_change(&mut vault.db, 200).unwrap();
    file.set_len(0).unwrap();
    vault.write(&file, b"setengah", 0).await;
    vault.db.set_node_times(&id, None, Some(999)).unwrap();
    drop(file);

    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    vault.staging.recover(&mut vault.db, 300).unwrap();
    assert_eq!(vault.db.get_node(&id).unwrap().unwrap(), before);
    assert!(vault.download(&id).await == old);
    assert!(vault.versions().is_empty());
    assert_eq!((vault.staging.used_bytes(), vault.disk_bytes()), (0, 0));

    // Terputus saat ditulis ulang setelah pernah selesai: tidak dibuang.
    let kept = vault.add("baru.txt", b"sudah selesai");
    let file = vault.open(&kept);
    vault.write(&file, b"S", 0).await;
    file.flush().unwrap();
    drop(file);
    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    vault.staging.recover(&mut vault.db, 300).unwrap();
    assert_eq!(content(&vault.get(&kept)), b"Sudah selesai");
    assert_eq!(
        vault
            .staging
            .queue_uploads(&mut vault.db, 300, 300)
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn saving_again_during_the_upload_replaces_it() {
    let mut vault = Vault::new();
    let id = vault.uploaded("kerja.bin", &random(3 * SEG)).await;
    let mut second = random(3 * SEG);
    let file = vault.open(&id);
    vault.write(&file, &second, 0).await;
    vault.close(&file);

    // Satu segmen sudah terkirim saat aplikasi menyimpan lagi.
    let claim = vault.claim(&id);
    let sent = Arc::clone(claim.file());
    let stop = move || !sent.state().uploaded.is_empty();
    assert!(vault.upload(&claim, stop).await.is_err());
    let file = vault.open(&id);
    vault.write(&file, b"SIMPAN LAGI", 0).await;
    second[..11].copy_from_slice(b"SIMPAN LAGI");
    assert!(vault.view(&file).await == second);
    // Unggahan yang masih berjalan tidak boleh menyelesaikan versi lamanya.
    assert!(vault.upload(&claim, || false).await.is_err());
    drop(claim);
    vault.close(&file);
    assert_eq!(vault.deletes(), 1);

    let claim = vault.claim(&id);
    vault.upload(&claim, || false).await.unwrap();
    assert!(vault.download(&id).await == second);
    assert_eq!(vault.versions().len(), 1);

    // Selesai diunggah selagi masih dipegang aplikasi, lalu diubah lagi.
    let file = vault.open(&id);
    vault.write(&file, b"tiga", 0).await;
    vault.close(&file);
    let holder = vault.open(&id);
    let claim = vault.claim(&id);
    vault.upload(&claim, || false).await.unwrap();
    drop(claim);
    vault.write(&holder, b"EMPAT", 0).await;
    second[..5].copy_from_slice(b"EMPAT");
    assert!(vault.view(&holder).await == second);
    vault.close(&holder);
    let claim = vault.claim(&id);
    vault.upload(&claim, || false).await.unwrap();
    assert!(vault.download(&id).await == second);
    assert_eq!(vault.versions().len(), 3);
}

#[tokio::test]
async fn only_the_newest_old_versions_are_kept() {
    let mut vault = Vault::new();
    let id = vault.uploaded("catatan.txt", b"versi 0").await;
    // Menyimpan tanpa perubahan bukan versi baru.
    vault.save(&id, b"versi 0").await;
    assert!(vault.versions().is_empty() && vault.deletes() == 0);
    for number in 1..=7 {
        vault.save(&id, format!("versi {number}").as_bytes()).await;
    }
    let versions = vault.versions();
    assert_eq!((versions.len(), vault.deletes()), (5, 2));
    let mut kept = Vec::new();
    for version in &versions {
        let node = vault.db.restore_node(&version.id).unwrap();
        kept.push(String::from_utf8(vault.download(&node.id).await).unwrap());
    }
    kept.sort();
    assert_eq!(
        kept,
        ["versi 2", "versi 3", "versi 4", "versi 5", "versi 6"]
    );
    assert_eq!(vault.download(&id).await, b"versi 7");

    // Aplikasi yang menyimpan lewat file baru + ganti nama ikut dihitung.
    let mut current = id;
    for number in 10..18 {
        let bytes = format!("versi {number}");
        let next = vault.uploaded("x.tmp", bytes.as_bytes()).await;
        vault
            .db
            .relocate_node(&next, None, "catatan.txt", Some(&current), 400)
            .unwrap();
        current = next;
    }
    assert_eq!(vault.versions().len(), 5);
    // Yang sudah dipulihkan pengguna tidak ikut terhapus.
    for version in &versions {
        assert!(vault.db.get_node(&version.id).unwrap().is_some());
    }
}

#[tokio::test]
async fn an_old_version_can_be_restored_and_undone() {
    let mut vault = Vault::new();
    let id = vault.uploaded("catatan.txt", b"versi 0").await;
    for number in 1..=5 {
        vault.save(&id, format!("versi {number}").as_bytes()).await;
    }
    let other = vault.uploaded("lain.txt", b"lain").await;
    let mut listed = Vec::new();
    for version in vault.db.list_versions(&id).unwrap() {
        // Versi lama bisa diunduh langsung dari riwayat.
        listed.push(String::from_utf8(vault.download(&version.id).await).unwrap());
    }
    assert_eq!(
        listed,
        ["versi 4", "versi 3", "versi 2", "versi 1", "versi 0"]
    );

    let old = vault.db.list_versions(&id).unwrap()[1].clone();
    vault.db.restore_version(&id, &old.id, 300).unwrap();
    assert_eq!(vault.download(&id).await, b"versi 3");
    let node = vault.db.get_node(&id).unwrap().unwrap();
    assert_eq!(
        (node.name.as_str(), node.size_bytes, node.modified_at),
        ("catatan.txt", 7, old.modified_at)
    );
    // Yang dipulihkan tidak tampil dua kali, dan isi sebelumnya menjadi versi.
    let versions = vault.db.list_versions(&id).unwrap();
    assert_eq!(vault.download(&versions[0].id).await, b"versi 5");
    assert_eq!(versions.len(), 4);

    // Bolak-balik tidak menghabiskan jatah versi.
    let deletes = vault.deletes();
    for _ in 0..4 {
        let newest = vault.db.list_versions(&id).unwrap()[0].id.clone();
        vault.db.restore_version(&id, &newest, 400).unwrap();
    }
    assert_eq!(vault.db.list_versions(&id).unwrap().len(), 4);
    assert_eq!(vault.deletes(), deletes);

    // Bukan versi file itu, atau file sedang diubah.
    assert!(vault.db.restore_version(&other, &old.id, 500).is_err());
    let before = vault.download(&id).await;
    let file = vault.open(&id);
    file.begin_change(&mut vault.db, 500).unwrap();
    vault.write(&file, b"baru", 0).await;
    let target = vault.db.list_versions(&id).unwrap()[0].id.clone();
    assert!(matches!(
        vault.db.restore_version(&id, &target, 500),
        Err(DbError::FileBusy(_))
    ));
    assert_eq!(vault.download(&id).await, before);
}

#[tokio::test]
async fn small_edits_go_through_a_shared_blob_too() {
    let mut vault = Vault::new();
    let (one, two) = (
        vault.uploaded("satu.txt", b"isi satu lama").await,
        vault.uploaded("dua.txt", b"isi dua lama").await,
    );
    for id in [&one, &two] {
        let file = vault.open(id);
        vault.write(&file, b"ISI", 0).await;
        vault.close(&file);
    }
    // Setelah dimulai ulang, bagian lama harus diunduh dulu.
    vault.staging = Arc::new(Staging::new(vault.dir.join("staging")));
    let claims = [vault.claim(&one), vault.claim(&two)];
    let inputs = claims.each_ref().map(|claim| PackfileInput {
        local_path: PathBuf::new(),
        staged: Some(Arc::clone(claim.file())),
        parent_id: None,
        file_name: String::new(),
        mime_type: None,
        job_id: None,
    });
    // File kedua disimpan lagi selagi paketnya diunggah.
    let again = vault.open(&two);
    vault.write(&again, b"LAGI", 0).await;
    let db_path = vault.db_path();
    let sent = upload_packfile_batch_streaming(
        &db_path,
        &vault.staging,
        vault.transport.as_ref(),
        &vault.key,
        &vault.channel,
        &inputs,
        DEFAULT_PACKFILE_TARGET_BYTES,
        200,
        Arc::new(|_| {}),
        Arc::new(|| false),
    );
    sent.await.unwrap();
    assert_eq!(vault.download(&one).await, b"ISI satu lama");
    assert_eq!(vault.download(&two).await, b"isi dua lama");
    assert_eq!(vault.view(&again).await, b"LAGIdua lama");
    assert_eq!(vault.versions().len(), 1);
}

#[tokio::test]
async fn index_backups_keep_the_old_content_of_files_being_edited() {
    let mut vault = Vault::new();
    let id = vault.uploaded("surat.txt", b"isi lama").await;
    let before = vault.db.get_node(&id).unwrap().unwrap();
    let file = vault.open(&id);
    vault.write(&file, b"isi baru yang panjang", 0).await;
    vault.close(&file);
    vault.db.set_node_times(&id, None, Some(999)).unwrap();
    let copy = vault.dir.join("snapshot.db");
    vault.db.vacuum_into(&copy).unwrap();
    let snapshot = VaultDb::open(&copy).unwrap();
    snapshot.sanitize_for_snapshot().unwrap();
    assert_eq!(snapshot.get_node(&id).unwrap().unwrap(), before);
    assert!(!snapshot.is_staged(&id).unwrap());
    assert_eq!(snapshot.get_file_extents(&id).unwrap().len(), 1);
}

#[test]
fn drive_backlog_separates_open_waiting_and_failed_files() {
    let mut vault = Vault::new();
    assert_eq!(vault.db.drive_backlog().unwrap(), DriveBacklog::default());
    let saved = vault.add("laporan.docx", b"isi");
    // File kunci Office tidak pernah diunggah, jadi tidak ditunggu.
    vault.add("~$laporan.docx", b"kunci");
    let open = vault.create("menyalin.bin");
    open.write_at(b"isi", 0).unwrap();
    let backlog = vault.db.drive_backlog().unwrap();
    assert_eq!((backlog.writing, backlog.waiting), (1, 1));
    assert_eq!(backlog.failed, 0);

    vault.close(&open);
    vault
        .staging
        .queue_uploads(&mut vault.db, 300, 300)
        .unwrap();
    let jobs = vault.db.list_transfer_jobs(10).unwrap();
    let job = jobs
        .iter()
        .find(|job| job.node_id.as_deref() == Some(saved.as_str()))
        .unwrap();
    vault
        .db
        .update_transfer_job(&job.id, TransferStatus::Failed, 0, 3, None, None, 300)
        .unwrap();
    assert_eq!(
        vault.db.drive_backlog().unwrap(),
        DriveBacklog {
            writing: 0,
            waiting: 2,
            failed: 1,
        }
    );

    vault.db.retry_failed_drive_uploads(301).unwrap();
    assert_eq!(vault.db.drive_backlog().unwrap().failed, 0);
    let job = vault.db.get_transfer_job(&job.id).unwrap().unwrap();
    assert_eq!(job.status, TransferStatus::Queued);

    // Ditulis lagi setelah selesai: dihitung sebagai masih ditulis.
    vault.open(&saved).begin_change(&mut vault.db, 400).unwrap();
    let backlog = vault.db.drive_backlog().unwrap();
    assert_eq!((backlog.writing, backlog.waiting), (1, 1));
    assert_eq!(backlog.failed, 0);
}

#[test]
fn index_backups_leave_out_files_that_are_only_on_this_computer() {
    let mut vault = Vault::new();
    let folder = vault.db.create_folder(None, "Folder", 100).unwrap();
    vault.add("lokal.bin", b"isi");
    let copy = vault.dir.join("snapshot.db");
    vault.db.vacuum_into(&copy).unwrap();
    let snapshot = VaultDb::open(&copy).unwrap();
    snapshot.sanitize_for_snapshot().unwrap();
    let ids: Vec<_> = snapshot
        .list_children(None)
        .unwrap()
        .into_iter()
        .map(|node| node.id)
        .collect();
    assert_eq!(ids, [folder.id]);
    assert_eq!(vault.db.list_children(None).unwrap().len(), 2);
}

#[test]
fn editors_have_their_own_temp_names_on_linux() {
    let linux = cfg!(target_os = "linux");
    for name in [
        ".goutputstream-A1B2C3",
        ".~lock.surat.odt#",
        ".catatan.txt.swp",
    ] {
        assert_eq!(is_temp_name(name), linux, "{name}");
    }
    for name in ["4913", "catatan.swp", ".swp", ".goutputstream", "~lock.a#"] {
        assert!(!is_temp_name(name), "{name}");
    }
    assert!(is_temp_name("~$laporan.docx") && is_temp_name("a.TMP"));
}
