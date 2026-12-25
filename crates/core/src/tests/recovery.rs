use super::*;
use crate::crypto::KdfParams;
use crate::db::{ThumbnailRecord, TransferDirection, TransferJobRecord, TransferStatus};
use crate::telegram::MockBlobTransport;
use crate::vault::initialize_new_vault;

#[tokio::test]
async fn backup_and_restore_snapshot_via_passphrase_and_recovery_key() {
    let dir = std::env::temp_dir().join(format!("nusadisk-recovery-test-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let src_db_path = dir.join("vault.db");
    let restored_pass_path = dir.join("restored_pass.db");
    let restored_rk_path = dir.join("restored_rk.db");

    let channel = TelegramChannelInfo {
        channel_id: 555,
        access_hash: 77,
        title: "Recovery Vault".to_owned(),
    };
    let transport = MockBlobTransport::new();

    let src_db = VaultDb::open(&src_db_path).unwrap();
    let (root_key, recovery_key) = initialize_new_vault(
        &src_db,
        "strong-passphrase-123",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();
    let folder = src_db.create_folder(None, "Foto", 100).unwrap();
    let file = src_db
        .create_file_node(
            Some(&folder.id),
            "bali.jpg",
            1234,
            Some("image/jpeg"),
            &[9u8; 32],
            101,
        )
        .unwrap();
    src_db
        .upsert_thumbnail(&ThumbnailRecord {
            node_id: file.id.clone(),
            width: 200,
            height: 150,
            encrypted_webp: vec![11, 22, 33],
            updated_at: 102,
        })
        .unwrap();
    src_db
        .insert_transfer_job(&TransferJobRecord {
            id: "local-only-job".to_owned(),
            direction: TransferDirection::Upload,
            node_id: None,
            local_path: "C:\\temp\\bali.jpg".to_owned(),
            target_parent: None,
            status: TransferStatus::Queued,
            bytes_total: 1234,
            bytes_done: 0,
            resume_state: None,
            error_message: None,
            updated_at: 103,
        })
        .unwrap();

    let outcome = backup_index_snapshot(&src_db, &transport, &root_key, &channel, 2000)
        .await
        .expect("backup ok");
    assert_eq!(
        load_last_snapshot_meta(&src_db),
        (Some(2000), Some(outcome.message_id))
    );

    let found = transport
        .find_latest_snapshot(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
        .await
        .unwrap()
        .expect("snapshot must be pinned");
    assert_eq!(found.message_id, outcome.message_id);

    // Restore with Master Passphrase.
    let (rk1, count1) = restore_index_snapshot_to_path(
        &transport,
        &channel,
        found.message_id,
        Some("strong-passphrase-123"),
        None,
        &restored_pass_path,
    )
    .await
    .expect("restore via passphrase ok");
    assert_eq!(count1, 2);
    assert_eq!(rk1.as_bytes(), root_key.as_bytes());
    let restored_db = VaultDb::open(&restored_pass_path).unwrap();
    assert!(restored_db.get_thumbnail(&file.id).unwrap().is_some());
    assert!(restored_db.list_transfer_jobs(10).unwrap().is_empty());

    // Restore with Recovery Key.
    let (rk2, count2) = restore_index_snapshot_to_path(
        &transport,
        &channel,
        found.message_id,
        None,
        Some(recovery_key.as_str()),
        &restored_rk_path,
    )
    .await
    .expect("restore via recovery key ok");
    assert_eq!(count2, 2);
    assert_eq!(rk2.as_bytes(), root_key.as_bytes());

    // Wrong passphrase must fail.
    assert!(
        restore_index_snapshot_to_path(
            &transport,
            &channel,
            found.message_id,
            Some("wrong-passphrase"),
            None,
            &dir.join("bad.db"),
        )
        .await
        .is_err()
    );

    drop(src_db);
    drop(restored_db);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backup_with_retention_unpins_legacy_and_keeps_three_normal_snapshots() {
    let dir = std::env::temp_dir().join(format!("nusadisk-ret-norm-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let channel = TelegramChannelInfo {
        channel_id: 777,
        access_hash: 1,
        title: "Ret Vault".to_owned(),
    };
    let transport = MockBlobTransport::new();
    let db = VaultDb::open(&db_path).unwrap();
    let (root_key, _) = initialize_new_vault(
        &db,
        "strong-passphrase-123",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();

    // Simulasikan 5 snapshot legacy yang semuanya ter-pin.
    let mut legacy_ids = Vec::new();
    for ts in 1..=5 {
        let out = backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
            .await
            .unwrap();
        legacy_ids.push(out.message_id);
    }
    assert_eq!(transport.pinned_message_ids(channel.channel_id).len(), 5);

    // Backup mode normal -> hanya 1 pin terbaru aktif & sisa 3 generasi.
    // Delete-before-unpin: 3 snapshot paling lama langsung dihapus (tanpa unpin),
    // sehingga hanya 2 snapshot retained yang perlu di-unpin.
    let res = backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 6, false)
        .await
        .unwrap();
    assert!(res.pinned);
    assert_eq!(res.pin_retry_after_secs, None);
    assert_eq!(res.unpinned_count, 2);
    assert_eq!(transport.unpin_call_count(), 2);
    assert_eq!(res.deleted_old_snapshots, 3);
    assert_eq!(res.queued_old_snapshots, 0);
    assert_eq!(
        transport.pinned_message_ids(channel.channel_id),
        vec![res.outcome.message_id]
    );
    let remaining = transport
        .list_snapshot_messages(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
        .await
        .unwrap();
    assert_eq!(remaining.len(), NORMAL_SNAPSHOT_RETENTION);
    assert_eq!(remaining[0].message_id, res.outcome.message_id);
    assert_eq!(db.count_pending_telegram_deletes().unwrap(), 0);

    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backup_with_retention_purge_mode_cleans_all_old_snapshots() {
    let dir = std::env::temp_dir().join(format!("nusadisk-ret-purge-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let channel = TelegramChannelInfo {
        channel_id: 888,
        access_hash: 1,
        title: "Purge Vault".to_owned(),
    };
    let transport = MockBlobTransport::new();
    let db = VaultDb::open(&db_path).unwrap();
    let (root_key, _) = initialize_new_vault(
        &db,
        "strong-passphrase-123",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();

    for ts in 1..=3 {
        backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
            .await
            .unwrap();
    }

    // Mode purge: seluruh 3 snapshot lama langsung dihapus tanpa 1 pun panggilan unpin.
    let res = backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 10, true)
        .await
        .unwrap();
    assert!(res.pinned);
    assert_eq!(res.unpinned_count, 0);
    assert_eq!(transport.unpin_call_count(), 0);
    assert_eq!(res.deleted_old_snapshots, 3);
    let remaining = transport
        .list_snapshot_messages(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message_id, res.outcome.message_id);
    assert!(remaining[0].is_pinned);

    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backup_with_retention_deletes_before_unpin_to_avoid_unpin_storm() {
    let dir = std::env::temp_dir().join(format!("nusadisk-ret-storm-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let channel = TelegramChannelInfo {
        channel_id: 901,
        access_hash: 1,
        title: "Storm Vault".to_owned(),
    };
    let transport = MockBlobTransport::new();
    let db = VaultDb::open(&db_path).unwrap();
    let (root_key, _) = initialize_new_vault(
        &db,
        "strong-passphrase-123",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();

    for ts in 1..=10 {
        backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
            .await
            .unwrap();
    }
    assert_eq!(transport.pinned_message_ids(channel.channel_id).len(), 10);

    let res = backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 11, false)
        .await
        .unwrap();
    assert!(res.pinned);
    assert_eq!(res.deleted_old_snapshots, 8);
    assert_eq!(transport.unpin_call_count(), 2);
    assert_eq!(
        transport.pinned_message_ids(channel.channel_id),
        vec![res.outcome.message_id]
    );

    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backup_with_retention_schedules_pin_retry_on_flood_wait_and_recovers() {
    let dir = std::env::temp_dir().join(format!("nusadisk-pin-retry-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");
    let channel = TelegramChannelInfo {
        channel_id: 902,
        access_hash: 1,
        title: "Retry Vault".to_owned(),
    };
    let transport = MockBlobTransport::new();
    let db = VaultDb::open(&db_path).unwrap();
    let (root_key, _) = initialize_new_vault(
        &db,
        "strong-passphrase-123",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();

    let prev = backup_index_snapshot(&db, &transport, &root_key, &channel, 1)
        .await
        .unwrap();
    transport.fail_next_pin_with_flood_wait(421);

    let res = backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 2, false)
        .await
        .unwrap();
    assert!(!res.pinned);
    assert_eq!(res.pin_retry_after_secs, Some(423));
    assert!(db.get_meta(META_PENDING_PIN_MSG_ID).unwrap().is_some());
    // Pin lama tidak dilepas selama pin baru gagal.
    assert_eq!(
        transport.pinned_message_ids(channel.channel_id),
        vec![prev.message_id]
    );

    let retry = retry_pending_snapshot_pin(&db, &transport, &channel).await;
    assert_eq!(retry, None);
    assert!(db.get_meta(META_PENDING_PIN_MSG_ID).unwrap().is_none());
    assert_eq!(
        transport.pinned_message_ids(channel.channel_id),
        vec![res.outcome.message_id]
    );

    drop(db);
    let _ = fs::remove_dir_all(&dir);
}
