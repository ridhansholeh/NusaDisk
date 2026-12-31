use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use uuid::Uuid;

use super::*;
use crate::crypto::KdfParams;
use crate::db::{FileExtentRecord, StagedContent, ThumbnailRecord};
use crate::recovery::{find_index_snapshot, restore_index_snapshot_to_path};
use crate::telegram::MockBlobTransport;
use crate::vault::{META_WRAPPED_ROOT_KEY, change_vault_passphrase, initialize_new_vault};

const START: i64 = 1_700_000_000;

/// Satu akun Telegram yang dipakai beberapa perangkat.
struct Cloud {
    transport: MockBlobTransport,
    channel: TelegramChannelInfo,
    key: RootKey,
    now: i64,
    /// Semua isi file yang pernah ada.
    contents: RefCell<Vec<[u8; 32]>>,
    edits: HashMap<String, usize>,
}

struct Device {
    db: VaultDb,
    dir: PathBuf,
}

/// Seperti di aplikasi, sync memakai koneksinya sendiri.
fn sync_db(device: &Device) -> VaultDb {
    VaultDb::open_for_sync(&device.dir.join("vault.db")).unwrap()
}

impl Drop for Device {
    fn drop(&mut self) {
        self.db = VaultDb::open_in_memory().unwrap();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn new_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nusadisk-sync-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Cloud {
    /// Vault dengan satu perangkat; sync belum aktif.
    fn new() -> (Self, Device) {
        let channel = TelegramChannelInfo {
            channel_id: 42,
            access_hash: 7,
            title: "Sync".to_owned(),
        };
        let dir = new_dir();
        let db = VaultDb::open(&dir.join("vault.db")).unwrap();
        let (key, _) = initialize_new_vault(
            &db,
            "rahasia-lama",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();
        let transport = MockBlobTransport::new();
        transport.set_server_time(START);
        let cloud = Self {
            transport,
            channel,
            key,
            now: START,
            contents: RefCell::default(),
            edits: HashMap::new(),
        };
        (cloud, Device { db, dir })
    }

    /// `count` perangkat yang sync-nya sudah aktif dan isinya masih kosong.
    async fn synced(count: usize) -> (Self, Vec<Device>) {
        let (cloud, mut first) = Self::new();
        cloud.activate(&mut first).await;
        let mut devices = vec![first];
        while devices.len() < count {
            devices.push(cloud.restore().await);
        }
        (cloud, devices)
    }

    fn sync_channel(&self) -> SyncChannel<'_> {
        SyncChannel {
            transport: &self.transport,
            channel: &self.channel,
            key: &self.key,
        }
    }

    async fn activate(&self, device: &mut Device) -> SyncActivation {
        let channel = self.sync_channel();
        channel
            .activate(&mut sync_db(device), self.now)
            .await
            .unwrap()
    }

    /// Perangkat baru yang memulihkan vault dari checkpoint terbaru.
    async fn restore(&self) -> Device {
        let dir = new_dir();
        let path = dir.join("vault.db");
        let list = list_snapshots(&self.transport, &self.channel, CHECKPOINT_CAPTION_PREFIX)
            .await
            .unwrap();
        restore_index_snapshot_to_path(
            &self.transport,
            &self.channel,
            list[0].message_id,
            Some("rahasia-lama"),
            None,
            &path,
        )
        .await
        .unwrap();
        let db = VaultDb::open(&path).unwrap();
        Device { db, dir }
    }

    async fn list(&self, prefix: &str) -> Vec<i64> {
        let list = self
            .transport
            .list_snapshot_messages(&self.channel, prefix)
            .await
            .unwrap();
        list.into_iter().map(|message| message.message_id).collect()
    }

    fn tick(&mut self, seconds: i64) {
        self.now += seconds;
        self.transport.set_server_time(self.now);
    }

    async fn sync(&mut self, device: &mut Device) -> SyncOutcome {
        self.tick(1);
        let channel = self.sync_channel();
        channel.run(&mut sync_db(device), self.now).await.unwrap()
    }

    /// Menyamakan semua perangkat lalu memastikan isinya memang sama.
    async fn settle(&mut self, devices: &mut [Device]) {
        for _ in 0..2 {
            for device in devices.iter_mut() {
                self.sync(device).await;
            }
        }
        let first = devices[0].db.all_states().unwrap();
        for device in &devices[1..] {
            assert_eq!(device.db.all_states().unwrap(), first);
        }
        for device in devices.iter_mut() {
            assert_eq!(device.db.next_sync_log(self.now).unwrap(), None);
        }
    }

    async fn checkpoint(&self, device: &Device, purge_old: bool) {
        backup_index_snapshot_with_retention(
            &device.db,
            &self.transport,
            &self.key,
            &self.channel,
            self.now,
            purge_old,
        )
        .await
        .unwrap();
    }

    async fn blob(&self, content: &str) -> BlobRecord {
        let bytes = content.as_bytes();
        self.contents.borrow_mut().push(hash(content));
        let sent = self
            .transport
            .upload_snapshot_document(&self.channel, "blob", "", bytes)
            .await
            .unwrap();
        BlobRecord {
            id: *blake3::hash(Uuid::now_v7().as_bytes()).as_bytes(),
            channel_id: self.channel.channel_id,
            message_id: sent.message_id,
            nonce_prefix: [1; _],
            plain_size: bytes.len() as u64,
            cipher_size: bytes.len() as u64,
            is_packfile: false,
            created_at: self.now,
        }
    }

    async fn add(
        &self,
        device: &mut Device,
        parent: Option<&str>,
        name: &str,
        content: &str,
    ) -> String {
        let blob = self.blob(content).await;
        let node = device
            .db
            .create_file_node(
                parent,
                name,
                content.len() as u64,
                Some("text/plain"),
                &hash(content),
                self.now,
            )
            .unwrap();
        device.db.insert_blob(&blob).unwrap();
        let extent = extent_of(&node.id, &blob);
        device.db.insert_file_extents(&node.id, &[extent]).unwrap();
        node.id
    }

    /// Edit lewat drive: isi lama menjadi versi di Sampah.
    async fn edit(&self, device: &mut Device, id: &str, content: &str) {
        device.db.open_staged_file(id, self.now).unwrap();
        self.finish_edit(device, id, content).await;
    }

    async fn finish_edit(&self, device: &mut Device, id: &str, content: &str) {
        let blob = self.blob(content).await;
        let db = &mut device.db;
        let size = content.len() as u64;
        db.close_staged_file(id, size, 0, self.now).unwrap();
        db.add_staged_segment(id, Some(&blob), &extent_of(id, &blob), &hash(content))
            .unwrap();
        db.finish_staged_file(
            id,
            &hash(content),
            "text/plain",
            StagedContent::Segments,
            self.now,
        )
        .unwrap();
    }
}

fn hash(content: &str) -> [u8; 32] {
    *blake3::hash(content.as_bytes()).as_bytes()
}

fn extent_of(node_id: &str, blob: &BlobRecord) -> FileExtentRecord {
    FileExtentRecord {
        node_id: node_id.to_owned(),
        extent_index: 0,
        blob_id: blob.id,
        blob_offset: 0,
        length: blob.plain_size,
    }
}

impl Device {
    fn names(&self, parent: Option<&str>) -> Vec<String> {
        let mut names: Vec<String> = self
            .db
            .list_children(parent)
            .unwrap()
            .into_iter()
            .map(|node| node.name)
            .collect();
        names.sort();
        names
    }

    fn holds(&self, id: &str, content: &str) -> bool {
        self.db.find_node_blake3_hash(id).unwrap() == Some(hash(content))
    }

    /// Hash isi file di Sampah.
    fn trashed(&self) -> Vec<[u8; 32]> {
        let states = self.db.all_states().unwrap();
        let trashed = states.values().filter(|state| state.deleted_at.is_some());
        trashed.filter_map(NodeState::hash).collect()
    }
}

#[test]
fn a_log_opens_only_with_the_same_vault_key() {
    let log = SyncLog {
        op_id: "op".to_owned(),
        changes: vec![Change::between("a".to_owned(), None, None)],
        thumbs: Vec::new(),
        wrapped_root_key: Some("kunci".to_owned()),
    };
    let key = RootKey::from_bytes([1; 32]);
    let raw = encode_log(&log, &key).unwrap();
    assert_eq!(decode_log(&raw, &key).unwrap(), log);

    let other = decode_log(&raw, &RootKey::from_bytes([2; 32]));
    assert!(matches!(other, Err(SyncError::OtherVault)));
    let mut damaged = raw.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(matches!(
        decode_log(&damaged, &key),
        Err(SyncError::Corrupt)
    ));
    assert!(matches!(
        decode_log(&raw[..20], &key),
        Err(SyncError::Corrupt)
    ));
}

#[tokio::test]
async fn ordinary_changes_reach_the_other_device() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let folder = devices[0].db.create_folder(None, "Foto", START).unwrap().id;
    let file = cloud
        .add(&mut devices[0], Some(&folder), "bali.txt", "pantai")
        .await;
    let thumb = ThumbnailRecord {
        node_id: file.clone(),
        width: 20,
        height: 10,
        encrypted_webp: vec![1, 2, 3],
        updated_at: START,
    };
    devices[0].db.upsert_thumbnail(&thumb).unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[1].names(Some(&folder)), ["bali.txt"]);
    assert!(devices[1].holds(&file, "pantai"));
    assert_eq!(devices[1].db.get_thumbnail(&file).unwrap(), Some(thumb));

    devices[1].db.rename_node(&file, "ubud.txt").unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[0].names(Some(&folder)), ["ubud.txt"]);
    assert!(devices[0].db.get_thumbnail(&file).unwrap().is_some());

    devices[0].db.soft_delete_node(&folder, START + 20).unwrap();
    cloud.settle(&mut devices).await;
    assert!(devices[1].names(None).is_empty());
    devices[1].db.restore_node(&folder).unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[0].names(Some(&folder)), ["ubud.txt"]);

    let messages = cloud.list(LOG_CAPTION_PREFIX).await.len();
    cloud.settle(&mut devices).await;
    assert_eq!(cloud.list(LOG_CAPTION_PREFIX).await.len(), messages);
}

#[tokio::test]
async fn the_content_that_loses_an_edit_conflict_goes_to_the_trash() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    cloud.settle(&mut devices).await;

    cloud.edit(&mut devices[0], &file, "dari satu").await;
    cloud.edit(&mut devices[1], &file, "dari dua").await;
    cloud.settle(&mut devices).await;

    assert_eq!(devices[0].names(None), ["a.txt"]);
    assert!(devices[0].holds(&file, "dari dua"));
    let trashed = devices[0].trashed();
    assert!(trashed.contains(&hash("dari satu")));
    assert!(trashed.contains(&hash("awal")));
}

#[tokio::test]
async fn a_restored_version_reaches_the_other_device() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    cloud.settle(&mut devices).await;
    cloud.edit(&mut devices[0], &file, "baru").await;
    cloud.settle(&mut devices).await;

    let version = devices[1].db.list_versions(&file).unwrap()[0].id.clone();
    let now = cloud.now;
    devices[1].db.restore_version(&file, &version, now).unwrap();
    cloud.settle(&mut devices).await;
    assert!(devices[0].holds(&file, "awal"));
    let versions = devices[0].db.list_versions(&file).unwrap();
    assert_eq!(versions.len(), 1);
    assert!(devices[0].holds(&versions[0].id, "baru"));
    // Blob yang dipakai bersama tidak ikut dihapus setelah masa tunggu.
    cloud.tick(BLOB_GRACE_SECS + 10);
    cloud.settle(&mut devices).await;
    assert_eq!(devices[0].db.count_pending_telegram_deletes().unwrap(), 0);
}

#[tokio::test]
async fn different_kinds_of_change_are_combined() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let folder = devices[0]
        .db
        .create_folder(None, "Kerja", START)
        .unwrap()
        .id;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    let kept = cloud.add(&mut devices[0], None, "b.txt", "b").await;
    let gone = cloud.add(&mut devices[0], None, "c.txt", "c").await;
    cloud.settle(&mut devices).await;

    devices[0]
        .db
        .relocate_node(&file, Some(&folder), "baru.txt", None, START + 5)
        .unwrap();
    cloud.edit(&mut devices[1], &file, "edit").await;
    // Edit menang atas hapus, dari arah mana pun.
    devices[0].db.soft_delete_node(&kept, START + 5).unwrap();
    cloud.edit(&mut devices[1], &kept, "b edit").await;
    devices[1].db.soft_delete_node(&gone, START + 5).unwrap();
    cloud.edit(&mut devices[0], &gone, "c edit").await;
    cloud.settle(&mut devices).await;

    assert_eq!(devices[1].names(Some(&folder)), ["baru.txt"]);
    assert!(devices[1].holds(&file, "edit"));
    assert_eq!(devices[1].names(None), ["Kerja", "b.txt", "c.txt"]);
    assert!(devices[1].holds(&kept, "b edit"));
    assert!(devices[1].holds(&gone, "c edit"));
}

#[tokio::test]
async fn an_edited_file_survives_its_permanent_removal_elsewhere() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let folder = devices[0]
        .db
        .create_folder(None, "Arsip", START)
        .unwrap()
        .id;
    let file = cloud
        .add(&mut devices[0], Some(&folder), "a.txt", "awal")
        .await;
    cloud.settle(&mut devices).await;

    devices[0].db.purge_nodes(&[folder], START + 5).unwrap();
    cloud.edit(&mut devices[1], &file, "edit").await;
    cloud.settle(&mut devices).await;

    assert_eq!(devices[0].names(None), ["a.txt"]);
    assert!(devices[0].holds(&file, "edit"));
}

#[tokio::test]
async fn equal_names_and_folder_loops_are_resolved() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let a = devices[0].db.create_folder(None, "A", START).unwrap().id;
    let b = devices[0].db.create_folder(None, "B", START).unwrap().id;
    cloud.settle(&mut devices).await;

    devices[0]
        .db
        .move_nodes(std::slice::from_ref(&a), Some(&b))
        .unwrap();
    devices[1]
        .db
        .move_nodes(std::slice::from_ref(&b), Some(&a))
        .unwrap();
    cloud.add(&mut devices[0], None, "x.txt", "satu").await;
    cloud.add(&mut devices[1], None, "X.txt", "dua").await;
    cloud.settle(&mut devices).await;

    assert_eq!(devices[0].names(None), ["B", "X (2).txt", "x.txt"]);
    assert_eq!(devices[0].names(Some(&b)), ["A"]);
}

#[tokio::test]
async fn a_file_being_written_is_left_alone() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    cloud.settle(&mut devices).await;

    let now = cloud.now;
    devices[1].db.open_staged_file(&file, now).unwrap();
    cloud.edit(&mut devices[0], &file, "dari satu").await;
    cloud.sync(&mut devices[0]).await;
    cloud.sync(&mut devices[1]).await;
    assert!(devices[1].holds(&file, "awal"));
    assert!(devices[1].db.is_staged(&file).unwrap());

    cloud.finish_edit(&mut devices[1], &file, "dari dua").await;
    cloud.settle(&mut devices).await;
    assert!(devices[0].holds(&file, "dari dua"));
    assert!(devices[0].trashed().contains(&hash("dari satu")));

    // Tulisan yang dibatalkan mengikuti isi dari perangkat lain.
    let now = cloud.now;
    devices[1].db.open_staged_file(&file, now).unwrap();
    cloud.edit(&mut devices[0], &file, "terbaru").await;
    cloud.sync(&mut devices[0]).await;
    cloud.sync(&mut devices[1]).await;
    devices[1].db.discard_staged_file(&file, now).unwrap();
    cloud.settle(&mut devices).await;
    assert!(devices[1].holds(&file, "terbaru"));
}

#[tokio::test]
async fn an_interrupted_send_is_not_applied_twice() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let folder = devices[0].db.create_folder(None, "A", START).unwrap().id;
    let log = devices[0].db.next_sync_log(START).unwrap().unwrap();
    let raw = encode_log(&log, &cloud.key).unwrap();
    // Pesannya sampai, tetapi aplikasi tertutup sebelum mengetahuinya.
    cloud
        .transport
        .upload_snapshot_document(&cloud.channel, "log", LOG_CAPTION_PREFIX, &raw)
        .await
        .unwrap();
    devices[0].db.rename_node(&folder, "B").unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[1].names(None), ["B"]);
    assert_eq!(cloud.list(LOG_CAPTION_PREFIX).await.len(), 2);

    // Pesan yang sama terkirim lagi belakangan.
    cloud
        .transport
        .upload_snapshot_document(&cloud.channel, "log", LOG_CAPTION_PREFIX, &raw)
        .await
        .unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[0].names(None), ["B"]);
}

#[tokio::test]
async fn unfinished_uploads_are_not_sent() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let node = devices[0]
        .db
        .create_file_node(None, "a.txt", 4, None, &hash("awal"), START)
        .unwrap();
    cloud.sync(&mut devices[0]).await;
    assert!(cloud.list(LOG_CAPTION_PREFIX).await.is_empty());

    let blob = cloud.blob("awal").await;
    devices[0].db.insert_blob(&blob).unwrap();
    let extent = extent_of(&node.id, &blob);
    devices[0]
        .db
        .insert_file_extents(&node.id, &[extent])
        .unwrap();
    cloud.settle(&mut devices).await;
    assert_eq!(devices[1].names(None), ["a.txt"]);
}

#[tokio::test]
async fn unused_blobs_are_deleted_a_day_later() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    cloud.settle(&mut devices).await;

    let now = cloud.now;
    devices[0].db.purge_nodes(&[file], now).unwrap();
    cloud.settle(&mut devices).await;
    for device in &devices {
        assert_eq!(device.db.count_pending_telegram_deletes().unwrap(), 0);
    }

    // Jam komputer yang terlalu cepat tidak mempercepat penghapusan.
    let channel = cloud.sync_channel();
    let outcome = channel
        .run(&mut sync_db(&devices[0]), now + 10 * BLOB_GRACE_SECS)
        .await
        .unwrap();
    assert_eq!(outcome.checkpoint, None);
    assert_eq!(devices[0].db.count_pending_telegram_deletes().unwrap(), 0);

    cloud.tick(BLOB_GRACE_SECS + 10);
    let outcome = cloud.sync(&mut devices[0]).await;
    assert_eq!(outcome.checkpoint, Some(true));
    assert_eq!(devices[0].db.count_pending_telegram_deletes().unwrap(), 1);
}

#[tokio::test]
async fn a_blob_used_again_is_kept() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let file = cloud.add(&mut devices[0], None, "a.txt", "awal").await;
    cloud.settle(&mut devices).await;

    // Perangkat dua menyalin file tepat saat perangkat satu menghapusnya.
    let now = cloud.now;
    devices[1]
        .db
        .deduplicate_file(None, "salinan.txt", &file, now)
        .unwrap();
    devices[0].db.purge_nodes(&[file], now).unwrap();
    cloud.settle(&mut devices).await;
    cloud.tick(BLOB_GRACE_SECS + 10);
    cloud.settle(&mut devices).await;
    for device in &devices {
        assert_eq!(device.names(None), ["salinan.txt"]);
        assert_eq!(device.db.count_pending_telegram_deletes().unwrap(), 0);
    }
}

#[tokio::test]
async fn a_device_left_behind_catches_up_from_the_checkpoint() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let old = cloud.add(&mut devices[0], None, "lama.txt", "lama").await;
    cloud.settle(&mut devices).await;

    cloud.edit(&mut devices[0], &old, "lama edit").await;
    cloud.add(&mut devices[0], None, "baru.txt", "baru").await;
    cloud.sync(&mut devices[0]).await;
    cloud.checkpoint(&devices[0], true).await;
    assert!(cloud.list(LOG_CAPTION_PREFIX).await.is_empty());

    // Perubahan yang dibuat selama tertinggal tidak hilang.
    cloud.add(&mut devices[1], None, "lokal.txt", "lokal").await;
    cloud.settle(&mut devices).await;
    assert_eq!(
        devices[1].names(None),
        ["baru.txt", "lama.txt", "lokal.txt"]
    );
    assert!(devices[1].holds(&old, "lama edit"));

    let restored = cloud.restore().await;
    devices.push(restored);
    cloud.settle(&mut devices).await;
}

#[tokio::test]
async fn normal_checkpoints_keep_the_logs_others_may_still_need() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    for round in 0..4 {
        let name = format!("{round}.txt");
        cloud.add(&mut devices[0], None, &name, &name).await;
        cloud.sync(&mut devices[0]).await;
        cloud.checkpoint(&devices[0], false).await;
        // Checkpoint tidak pernah memuat perubahan yang belum terkirim.
        let unsent = format!("belum {round}");
        devices[0].db.create_folder(None, &unsent, START).unwrap();
        let restored = cloud.restore().await;
        assert!(!restored.names(None).contains(&unsent));
    }
    assert_eq!(cloud.list(CHECKPOINT_CAPTION_PREFIX).await.len(), 3);
    assert_eq!(cloud.list(LOG_CAPTION_PREFIX).await.len(), 2);
    cloud.settle(&mut devices).await;
}

#[tokio::test]
async fn a_device_with_its_own_changes_can_join() {
    let (mut cloud, mut first) = Cloud::new();
    let same = cloud.add(&mut first, None, "sama.txt", "sama").await;
    let edited = cloud.add(&mut first, None, "beda.txt", "awal").await;
    first.db.set_meta("bekas", b"1").unwrap();
    // Perangkat kedua memulihkan cadangan lama, lalu keduanya berjalan sendiri.
    let dir = new_dir();
    first.db.vacuum_into(&dir.join("vault.db")).unwrap();
    let db = VaultDb::open(&dir.join("vault.db")).unwrap();
    let mut second = Device { db, dir };
    cloud.edit(&mut first, &edited, "versi satu").await;
    cloud.edit(&mut second, &edited, "versi dua").await;
    first.db.create_folder(None, "Foto", START).unwrap();
    second.db.create_folder(None, "Foto", START).unwrap();
    cloud.add(&mut second, None, "hanya dua.txt", "dua").await;
    let lost = cloud.add(&mut second, None, "hilang.txt", "hilang").await;
    let lost_blob = second.db.get_file_extents(&lost).unwrap()[0].blob_id;
    let lost_message = second.db.get_blob(&lost_blob).unwrap().unwrap().message_id;
    cloud
        .transport
        .delete_messages(&cloud.channel, &[lost_message])
        .await
        .unwrap();

    let activation = cloud.activate(&mut first).await;
    assert!(!activation.joined);
    let activation = cloud.activate(&mut second).await;
    assert_eq!(
        activation,
        SyncActivation {
            joined: true,
            unavailable: 1
        }
    );
    let mut devices = [first, second];
    cloud.settle(&mut devices).await;
    assert_eq!(
        devices[0].names(None),
        ["Foto", "Foto (2)", "beda.txt", "hanya dua.txt", "sama.txt"]
    );
    assert!(devices[0].holds(&same, "sama"));
    assert!(devices[0].holds(&edited, "versi satu"));
    assert!(devices[0].trashed().contains(&hash("versi dua")));
}

#[tokio::test]
async fn activation_replaces_old_backups_and_notices_old_versions() {
    let (mut cloud, mut device) = Cloud::new();
    cloud.checkpoint(&device, false).await;
    assert_eq!(cloud.list(INDEX_SNAPSHOT_CAPTION_PREFIX).await.len(), 1);
    cloud.activate(&mut device).await;
    assert_eq!(device.db.count_pending_telegram_deletes().unwrap(), 1);
    cloud.sync(&mut device).await;
    assert!(!device.db.sync_old_device_seen(cloud.now).unwrap());

    cloud
        .transport
        .upload_snapshot_document(&cloud.channel, "x", "NUSADISK_INDEX_v1 ts=1", &[1])
        .await
        .unwrap();
    cloud.sync(&mut device).await;
    assert!(device.db.sync_old_device_seen(cloud.now).unwrap());
}

#[tokio::test]
async fn an_interrupted_activation_is_finished_later() {
    let (mut cloud, mut first) = Cloud::new();
    cloud.add(&mut first, None, "a.txt", "a").await;
    first.db.enable_sync().unwrap();
    cloud.add(&mut first, None, "b.txt", "b").await;
    cloud.sync(&mut first).await;
    let second = cloud.restore().await;
    assert_eq!(second.names(None), ["a.txt", "b.txt"]);

    // Terkirim, tetapi aplikasi tertutup sebelum mencatatnya.
    first.db.disable_sync().unwrap();
    first.db.enable_sync().unwrap();
    let mut devices = [first, second];
    cloud.settle(&mut devices).await;
    assert_eq!(cloud.list(CHECKPOINT_CAPTION_PREFIX).await.len(), 1);
}

#[tokio::test]
async fn a_device_that_has_not_joined_does_not_publish_old_backups() {
    let (cloud, mut first) = Cloud::new();
    let dir = new_dir();
    first.db.vacuum_into(&dir.join("vault.db")).unwrap();
    let db = VaultDb::open(&dir.join("vault.db")).unwrap();
    let second = Device { db, dir };
    cloud.checkpoint(&second, false).await;
    cloud.activate(&mut first).await;

    let result = backup_index_snapshot_with_retention(
        &second.db,
        &cloud.transport,
        &cloud.key,
        &cloud.channel,
        cloud.now,
        true,
    )
    .await;
    assert!(matches!(result, Err(RecoveryError::SyncActiveElsewhere)));
    let found = find_index_snapshot(&cloud.transport, &cloud.channel).await;
    let caption = found.unwrap().unwrap().caption;
    assert!(caption.starts_with(CHECKPOINT_CAPTION_PREFIX));
}

#[tokio::test]
async fn data_from_a_newer_version_stops_the_sync() {
    let (cloud, devices) = Cloud::synced(1).await;
    let cursor = devices[0].db.sync_cursor().unwrap();
    for caption in ["NUSADISK_LOG_v2 bytes=1", "NUSADISK_INDEX_v3 ts=1"] {
        let sent = cloud
            .transport
            .upload_snapshot_document(&cloud.channel, "x", caption, &[1])
            .await
            .unwrap();
        let channel = cloud.sync_channel();
        let result = channel.run(&mut sync_db(&devices[0]), cloud.now).await;
        assert!(matches!(result, Err(SyncError::NeedsUpdate)));
        assert_eq!(devices[0].db.sync_cursor().unwrap(), cursor);
        cloud
            .transport
            .delete_messages(&cloud.channel, &[sent.message_id])
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_incomplete_download_is_tried_again_instead_of_skipped() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    let id = cloud.add(&mut devices[0], None, "a.txt", "isi").await;
    cloud.sync(&mut devices[0]).await;
    let message_id = cloud.list(LOG_CAPTION_PREFIX).await[0];
    let channel_id = cloud.channel.channel_id;
    let full = cloud
        .transport
        .download_full_blob(&cloud.channel, message_id)
        .await
        .unwrap();
    let cut = full[..full.len() / 2].to_vec();
    cloud.transport.seed_blob(channel_id, message_id, cut);
    let channel = cloud.sync_channel();
    let result = channel.run(&mut sync_db(&devices[1]), cloud.now).await;
    assert!(matches!(result, Err(SyncError::Corrupt)));

    cloud.transport.seed_blob(channel_id, message_id, full);
    cloud.settle(&mut devices).await;
    assert!(devices[1].db.get_node(&id).unwrap().is_some());

    // Utuh tetapi isinya rusak: dilewati, supaya sync tidak berhenti selamanya.
    let caption = format!("{LOG_CAPTION_PREFIX} bytes=3");
    cloud
        .transport
        .upload_snapshot_document(&cloud.channel, "x", &caption, &[1, 2, 3])
        .await
        .unwrap();
    cloud.settle(&mut devices).await;
}

#[tokio::test]
async fn backup_folders_stay_on_their_own_computer() {
    let (cloud, mut first) = Cloud::new();
    first.db.add_backup_folder("C:\\Dokumen").unwrap();
    let folder = first.db.list_backup_folders().unwrap().remove(0);
    let file = crate::db::LocalFile {
        path: "C:\\Dokumen\\a.txt".to_owned(),
        size: 1,
        modified_ns: 1,
    };
    first.db.mark_backup_files(&folder.id, &[file]).unwrap();
    cloud.activate(&mut first).await;
    let second = cloud.restore().await;
    assert!(second.db.list_backup_folders().unwrap().is_empty());
    assert!(second.db.known_backup_files(&folder.id).unwrap().is_empty());
    assert_eq!(first.db.list_backup_folders().unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_passphrase_reaches_the_other_device() {
    let (mut cloud, mut devices) = Cloud::synced(2).await;
    change_vault_passphrase(
        &devices[0].db,
        "rahasia-lama",
        "rahasia-baru",
        KdfParams::fast_for_tests(),
    )
    .unwrap();
    devices[0].db.mark_passphrase_changed().unwrap();
    cloud.settle(&mut devices).await;
    let keys: Vec<_> = devices
        .iter()
        .map(|device| device.db.get_meta(META_WRAPPED_ROOT_KEY).unwrap())
        .collect();
    assert_eq!(keys[0], keys[1]);
}

/// Generator acak kecil supaya kegagalan bisa diulang dari angka awalnya.
struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

async fn random_step(cloud: &mut Cloud, device: &mut Device, rng: &mut Rng, purge: bool) {
    let states = device.db.all_states().unwrap();
    let pick = |rng: &mut Rng, want: &dyn Fn(&NodeState) -> bool| {
        let found: Vec<&NodeState> = states.values().filter(|state| want(state)).collect();
        (!found.is_empty()).then(|| found[rng.below(found.len())].id.clone())
    };
    let active = |state: &NodeState| state.deleted_at.is_none();
    let folder = |state: &NodeState| state.folder && state.deleted_at.is_none();
    let file = |state: &NodeState| !state.folder && state.deleted_at.is_none();
    let name = format!("{}.txt", ["a", "b", "c", "A"][rng.below(4)]);
    let now = cloud.now;
    // Operasi yang ditolak (nama sudah dipakai, folder ke dalam dirinya sendiri) wajar.
    match rng.below(if purge { 11 } else { 10 }) {
        0 | 1 => {
            let parent = pick(rng, &folder);
            let taken = device.db.find_child_by_name(parent.as_deref(), &name);
            if taken.unwrap().is_none() {
                let content = format!("isi {}", Uuid::now_v7());
                cloud.add(device, parent.as_deref(), &name, &content).await;
            }
        }
        2 => {
            let parent = pick(rng, &folder);
            let _ = device.db.create_folder(parent.as_deref(), &name, now);
        }
        3 => {
            if let Some(id) = pick(rng, &active) {
                let _ = device.db.rename_node(&id, &name);
            }
        }
        4 => {
            if let Some(id) = pick(rng, &active) {
                let parent = pick(rng, &folder);
                let _ = device.db.move_nodes(&[id], parent.as_deref());
            }
        }
        5 | 6 => {
            if let Some(id) = pick(rng, &file) {
                // Versi lama di luar batas jumlahnya memang dibuang, jadi tanpa hapus
                // permanen jumlah edit dibatasi supaya tidak ada isi yang boleh hilang.
                let edits = cloud.edits.entry(id.clone()).or_default();
                *edits += 1;
                if !purge && *edits > 2 {
                    return;
                }
                let content = format!("edit {}", Uuid::now_v7());
                cloud.edit(device, &id, &content).await;
            }
        }
        7 => {
            if let Some(id) = pick(rng, &active) {
                let _ = device.db.soft_delete_node(&id, now);
            }
        }
        8 => {
            if let Some(id) = pick(rng, &|state| state.deleted_at.is_some()) {
                let _ = device.db.restore_node(&id);
            }
        }
        9 => {
            if let Some(id) = pick(rng, &file)
                && let Some(version) = device.db.list_versions(&id).unwrap().first()
            {
                // Isi sekarang bisa menjadi versi baru, jadi dihitung sebagai edit.
                let edits = cloud.edits.entry(id.clone()).or_default();
                *edits += 1;
                if purge || *edits <= 2 {
                    device.db.restore_version(&id, &version.id, now).unwrap();
                }
            }
        }
        _ => {
            if let Some(id) = pick(rng, &|state| state.deleted_at.is_some()) {
                device.db.purge_nodes(&[id], now).unwrap();
            }
        }
    }
}

fn check_tree(device: &Device) {
    let states = device.db.all_states().unwrap();
    let mut names = BTreeSet::new();
    for state in states.values().filter(|state| state.deleted_at.is_none()) {
        let key = (state.parent_id.clone(), state.name.to_lowercase());
        assert!(names.insert(key), "nama kembar: {}", state.name);
        let mut parent = state.parent_id.as_ref();
        let mut depth = 0;
        while let Some(id) = parent {
            let folder = &states[id];
            assert!(folder.folder && folder.deleted_at.is_none());
            parent = folder.parent_id.as_ref();
            depth += 1;
            assert!(depth <= states.len(), "lingkaran folder");
        }
    }
}

async fn simulate(seed: u64, purge: bool) {
    let (mut cloud, mut devices) = Cloud::synced(3).await;
    let mut rng = Rng(seed);
    for step in 0..120 {
        let index = rng.below(devices.len());
        random_step(&mut cloud, &mut devices[index], &mut rng, purge).await;
        if rng.below(4) == 0 {
            let index = rng.below(devices.len());
            cloud.sync(&mut devices[index]).await;
        }
        if rng.below(40) == 0 {
            let index = rng.below(devices.len());
            let purge_old = rng.below(2) == 0;
            cloud.checkpoint(&devices[index], purge_old).await;
        }
        cloud.tick(1);
        if purge && step % 30 == 29 {
            // Perangkat yang luring melewati jeda hapus bisa memakai blob yang sudah
            // tidak ada, jadi di sini semuanya sempat tersambung sebelum hari berganti.
            for device in &mut devices {
                cloud.sync(device).await;
            }
            cloud.tick(BLOB_GRACE_SECS);
        }
    }
    cloud.settle(&mut devices).await;
    let restored = {
        cloud.checkpoint(&devices[0], true).await;
        cloud.restore().await
    };
    devices.push(restored);
    cloud.settle(&mut devices).await;

    if !purge {
        let states = devices[0].db.all_states().unwrap();
        let held: BTreeSet<_> = states.values().filter_map(NodeState::hash).collect();
        let contents = cloud.contents.borrow();
        assert!(contents.iter().all(|hash| held.contains(hash)));
    }
    let mut held = BTreeMap::new();
    for device in &devices {
        check_tree(device);
        for state in device.db.all_states().unwrap().values() {
            for message in state.message_ids() {
                held.insert(message, state.name.clone());
            }
        }
        let pending = device.db.list_pending_telegram_deletes(10_000).unwrap();
        for item in pending.iter().filter(|item| item.reason == "blob") {
            assert!(
                !held.contains_key(&item.message_id),
                "blob terpakai dihapus"
            );
        }
    }
    for message in held.keys() {
        assert!(
            cloud
                .transport
                .blob_exists(cloud.channel.channel_id, *message)
        );
    }
}

#[tokio::test]
async fn random_changes_on_three_devices_lose_nothing() {
    for seed in 1..=3 {
        simulate(seed * 7919, false).await;
    }
}

#[tokio::test]
async fn random_changes_with_permanent_removal_end_up_the_same() {
    for seed in 1..=3 {
        simulate(seed * 7919, true).await;
    }
}
