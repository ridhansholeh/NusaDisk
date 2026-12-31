use super::*;
use std::collections::HashSet;
use uuid::Uuid;

#[test]
fn wal_mode_foreign_keys_and_idempotent_migration() {
    let dir = std::env::temp_dir().join(format!("nusadisk-db-test-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("vault.db");

    {
        let db = VaultDb::open(&db_path).expect("open WAL db");
        assert_eq!(db.journal_mode().unwrap().to_ascii_lowercase(), "wal");
        let ver = db.get_meta(SCHEMA_VERSION_KEY).unwrap().unwrap();
        assert_eq!(ver, SCHEMA_VERSION.to_le_bytes());

        // Migrasi ulang harus idempoten.
        db.migrate().expect("idempotent migrate");

        // Foreign key harus aktif (parent tidak ada -> ditolak).
        assert!(
            db.create_folder(Some("nonexistent-parent"), "Bad", 100)
                .is_err()
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn folder_file_ordering_dedup_and_ref_count() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let root_folder = db.create_folder(None, "Foto", 1000).expect("folder");
    let _alpha_file = db
        .create_file_node(None, "alpha.txt", 10, Some("text/plain"), &[1u8; 32], 1001)
        .expect("alpha file");
    let _z_folder = db.create_folder(None, "arsip", 1002).expect("arsip folder");

    let root_children = db.list_children(None).expect("list root");
    let names: Vec<&str> = root_children.iter().map(|n| n.name.as_str()).collect();
    // Folder dulu (case-insensitive), baru file.
    assert_eq!(names, vec!["arsip", "Foto", "alpha.txt"]);

    let hash = [0x9Au8; 32];
    let blob_id = [0x7Bu8; BLOB_ID_LEN];
    let blob = BlobRecord {
        id: blob_id,
        channel_id: -1001234567890,
        message_id: 42,
        nonce_prefix: [0x5Cu8; NONCE_PREFIX_LEN],
        plain_size: 2048,
        cipher_size: 2064,
        is_packfile: false,
        created_at: 1010,
    };
    db.insert_blob(&blob).expect("insert blob");
    assert_eq!(db.get_blob(&blob_id).unwrap(), Some(blob));

    let file1 = db
        .create_file_node(
            Some(&root_folder.id),
            "liburan.jpg",
            2048,
            Some("image/jpeg"),
            &hash,
            1010,
        )
        .expect("file1");
    db.insert_file_extents(
        &file1.id,
        &[FileExtentRecord {
            node_id: file1.id.clone(),
            extent_index: 0,
            blob_id,
            blob_offset: 0,
            length: 2048,
        }],
    )
    .expect("insert extents");
    assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 1);

    let found = db
        .find_active_file_by_hash(&hash)
        .unwrap()
        .expect("should find by hash");
    assert_eq!(found.id, file1.id);

    // Deduplikasi tanpa upload ulang.
    let file2 = db
        .deduplicate_file(Some(&root_folder.id), "liburan-copy.jpg", &file1.id, 1020)
        .expect("dedup");
    assert_ne!(file2.id, file1.id);
    assert_eq!(file2.blake3_hash, Some(hash));
    assert_eq!(db.get_file_extents(&file2.id).unwrap().len(), 1);
    assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 2);

    // Soft delete file1 menurunkan ref_count ke 1.
    db.soft_delete_node(&file1.id, 1030).expect("soft delete");
    assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 1);
    let children = db.list_children(Some(&root_folder.id)).unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, file2.id);

    // Pencarian by hash kini menemukan file2.
    let found_after = db.find_active_file_by_hash(&hash).unwrap().unwrap();
    assert_eq!(found_after.id, file2.id);
}

#[test]
fn phase2_rename_ancestors_filter_thumbnails_and_transfer_jobs() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    let root_dir = db.create_folder(None, "Media", 10).unwrap();
    let sub_dir = db.create_folder(Some(&root_dir.id), "2026", 11).unwrap();
    let img_node = db
        .create_file_node(
            Some(&sub_dir.id),
            "pantai.jpg",
            1000,
            Some("image/jpeg"),
            &[2u8; 32],
            12,
        )
        .unwrap();
    let iso_node = db
        .create_file_node(
            Some(&sub_dir.id),
            "ubuntu.iso",
            2000,
            Some("application/octet-stream"),
            &[3u8; 32],
            13,
        )
        .unwrap();

    let renamed = db.rename_node(&img_node.id, "sunset.jpg").unwrap();
    assert_eq!(renamed.name, "sunset.jpg");
    assert!(
        db.find_child_by_name(Some(&sub_dir.id), "SUNSET.JPG")
            .unwrap()
            .is_some()
    );

    let chain = db.list_ancestors(&sub_dir.id).unwrap();
    let chain_names: Vec<&str> = chain.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(chain_names, vec!["Media", "2026"]);

    let photos = db.list_nodes_filtered(None, Some("photos"), None).unwrap();
    assert_eq!(photos.len(), 1);
    assert_eq!(photos[0].id, img_node.id);

    let isos = db.list_nodes_filtered(None, Some("iso"), None).unwrap();
    assert_eq!(isos.len(), 1);
    assert_eq!(isos[0].id, iso_node.id);

    let search = db.list_nodes_filtered(None, None, Some("SUN")).unwrap();
    assert_eq!(search.len(), 1);
    assert_eq!(search[0].id, img_node.id);

    db.upsert_thumbnail(&ThumbnailRecord {
        node_id: img_node.id.clone(),
        width: 256,
        height: 192,
        encrypted_webp: vec![1, 2, 3, 4],
        updated_at: 20,
    })
    .unwrap();
    let thumb = db.get_thumbnail(&img_node.id).unwrap().unwrap();
    assert_eq!(thumb.width, 256);
    assert_eq!(thumb.encrypted_webp, vec![1, 2, 3, 4]);

    let job = TransferJobRecord {
        id: "job-1".to_owned(),
        direction: TransferDirection::Upload,
        node_id: None,
        local_path: "C:\\tmp\\a.jpg".to_owned(),
        target_parent: Some(sub_dir.id.clone()),
        status: TransferStatus::Running,
        bytes_total: 1024,
        bytes_done: 512,
        resume_state: None,
        error_message: None,
        updated_at: 30,
    };
    db.insert_transfer_job(&job).unwrap();
    assert_eq!(db.reset_interrupted_jobs_to_queued(31).unwrap(), 1);
    assert_eq!(
        db.get_transfer_job("job-1").unwrap().unwrap().status,
        TransferStatus::Queued
    );
    db.update_transfer_job(
        "job-1",
        TransferStatus::Completed,
        1024,
        1024,
        None,
        None,
        32,
    )
    .unwrap();
    assert_eq!(db.clear_finished_transfer_jobs().unwrap(), 1);
    assert!(db.list_transfer_jobs(10).unwrap().is_empty());
}

#[test]
fn transfer_job_order_stays_stable_during_concurrent_updates() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    let ids = ["0190-a", "0190-b", "0190-c"];
    for (idx, id) in ids.iter().enumerate() {
        db.insert_transfer_job(&TransferJobRecord {
            id: (*id).to_owned(),
            direction: TransferDirection::Upload,
            node_id: None,
            local_path: format!("C:\\tmp\\file-{idx}.bin"),
            target_parent: None,
            status: TransferStatus::Running,
            bytes_total: 1000,
            bytes_done: 100,
            resume_state: None,
            error_message: None,
            updated_at: 10,
        })
        .unwrap();
    }

    // Update timestamps out of order — running job order must stay FIFO by id.
    db.update_transfer_job("0190-c", TransferStatus::Running, 500, 1000, None, None, 30)
        .unwrap();
    db.update_transfer_job("0190-a", TransferStatus::Running, 200, 1000, None, None, 20)
        .unwrap();
    db.update_transfer_job("0190-b", TransferStatus::Running, 800, 1000, None, None, 40)
        .unwrap();

    let running_ids: Vec<String> = db
        .list_transfer_jobs(10)
        .unwrap()
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(running_ids, vec!["0190-a", "0190-b", "0190-c"]);

    // Completed jobs appear after running jobs, newest-finished first.
    for (id, done_at) in [("0190-done-1", 50), ("0190-done-2", 60)] {
        db.insert_transfer_job(&TransferJobRecord {
            id: id.to_owned(),
            direction: TransferDirection::Upload,
            node_id: None,
            local_path: format!("C:\\tmp\\{id}.bin"),
            target_parent: None,
            status: TransferStatus::Completed,
            bytes_total: 1000,
            bytes_done: 1000,
            resume_state: None,
            error_message: None,
            updated_at: done_at,
        })
        .unwrap();
    }

    let all_ids: Vec<String> = db
        .list_transfer_jobs(10)
        .unwrap()
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(
        all_ids,
        vec!["0190-a", "0190-b", "0190-c", "0190-done-2", "0190-done-1"]
    );
}

#[test]
fn bot_workers_crud_and_total_file_bytes() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    assert_eq!(db.total_active_file_bytes().unwrap(), 0);
    db.create_file_node(None, "a.bin", 1000, None, &[1u8; 32], 1)
        .unwrap();
    let b = db
        .create_file_node(None, "b.bin", 2500, None, &[2u8; 32], 2)
        .unwrap();
    assert_eq!(db.total_active_file_bytes().unwrap(), 3500);
    db.soft_delete_node(&b.id, 3).unwrap();
    assert_eq!(db.total_active_file_bytes().unwrap(), 1000);

    let w = BotWorkerRecord {
        id: "bot-1".to_owned(),
        display_name: "Worker Alpha".to_owned(),
        bot_user_id: Some(777),
        token_dpapi: vec![9, 8, 7],
        enabled: true,
        flood_until: None,
        last_error: None,
        created_at: 100,
    };
    db.insert_bot_worker(&w).unwrap();
    assert_eq!(db.get_bot_worker("bot-1").unwrap(), Some(w));
    assert_eq!(db.list_bot_workers().unwrap().len(), 1);

    db.set_bot_worker_enabled("bot-1", false).unwrap();
    assert!(!db.get_bot_worker("bot-1").unwrap().unwrap().enabled);

    db.update_bot_worker_status("bot-1", Some(12345), Some("FLOOD_WAIT"))
        .unwrap();
    let updated = db.get_bot_worker("bot-1").unwrap().unwrap();
    assert_eq!(updated.flood_until, Some(12345));
    assert_eq!(updated.last_error.as_deref(), Some("FLOOD_WAIT"));

    db.delete_bot_worker("bot-1").unwrap();
    assert!(db.list_bot_workers().unwrap().is_empty());
}

#[test]
fn staging_tables_from_before_editing_are_upgraded() {
    let mut db = VaultDb::open_in_memory().unwrap();
    let file = db.create_staged_file(None, "besar.bin", 1).unwrap();
    let blob = BlobRecord {
        id: [3; 32],
        channel_id: 7,
        message_id: 1,
        nonce_prefix: [0; NONCE_PREFIX_LEN],
        plain_size: 10,
        cipher_size: 26,
        is_packfile: false,
        created_at: 1,
    };
    db.insert_blob(&blob).unwrap();
    db.conn
        .execute_batch(
            "ALTER TABLE staged_files DROP COLUMN size;
                 ALTER TABLE staged_files DROP COLUMN base_len;
                 ALTER TABLE staged_files DROP COLUMN base_modified_at;
                 ALTER TABLE staged_segments DROP COLUMN blob_id;
                 ALTER TABLE staged_segments DROP COLUMN blob_offset;
                 ALTER TABLE staged_segments DROP COLUMN length;",
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO staged_segments VALUES (?1, 2, zeroblob(32))",
            [&file.id],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO file_extents VALUES (?1, 2, ?2, 0, 10)",
            params![file.id, blob.id],
        )
        .unwrap();

    db.migrate().unwrap();
    db.migrate().unwrap();
    let segments = db.staged_segments(&file.id).unwrap();
    assert_eq!(segments.len(), 1);
    let (extent, reused) = &segments[0];
    assert_eq!(
        (extent.extent_index, extent.blob_id, extent.length, *reused),
        (2, blob.id, 10, false)
    );
    assert!(db.get_file_extents(&file.id).unwrap().is_empty());
    assert!(db.awaits_first_upload(&file.id).unwrap());
}

#[test]
fn open_existing_queries_and_updates_transfer_jobs_without_remigrating() {
    let dir = std::env::temp_dir().join(format!("nusadisk-db-existing-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("vault.db");

    {
        let db = VaultDb::open(&db_path).expect("initial open");
        let job = TransferJobRecord {
            id: "job-existing".to_owned(),
            direction: TransferDirection::Upload,
            node_id: None,
            local_path: "C:\\sample.bin".to_owned(),
            target_parent: None,
            status: TransferStatus::Queued,
            bytes_total: 2048,
            bytes_done: 0,
            resume_state: None,
            error_message: None,
            updated_at: 10,
        };
        db.insert_transfer_job(&job).unwrap();
    }

    let db = VaultDb::open_existing(&db_path).expect("open existing");
    db.update_transfer_job(
        "job-existing",
        TransferStatus::Running,
        512,
        2048,
        None,
        None,
        11,
    )
    .unwrap();
    let loaded = db.get_transfer_job("job-existing").unwrap().unwrap();
    assert_eq!(loaded.status, TransferStatus::Running);
    assert_eq!(loaded.bytes_done, 512);
    assert_eq!(db.list_transfer_jobs(10).unwrap().len(), 1);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn soft_delete_folder_cascades_active_subtree_and_preserves_older_trashed_child() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    let root_folder = db.create_folder(None, "Foto", 10).unwrap();
    let sub_folder = db.create_folder(Some(&root_folder.id), "2026", 11).unwrap();
    let active_file = db
        .create_file_node(
            Some(&sub_folder.id),
            "a.jpg",
            100,
            Some("image/jpeg"),
            &[1u8; 32],
            12,
        )
        .unwrap();
    let older_deleted = db
        .create_file_node(
            Some(&sub_folder.id),
            "old.jpg",
            200,
            Some("image/jpeg"),
            &[2u8; 32],
            13,
        )
        .unwrap();

    db.soft_delete_node(&older_deleted.id, 50).unwrap();
    db.soft_delete_node(&root_folder.id, 100).unwrap();

    assert_eq!(db.count_active_nodes().unwrap(), 0);
    assert!(
        db.list_nodes_filtered(None, Some("photos"), None)
            .unwrap()
            .is_empty()
    );
    // Timestamp anak yang sudah lebih dulu dihapus (50) tidak ditimpa menjadi 100.
    assert_eq!(
        db.get_node_any(&older_deleted.id)
            .unwrap()
            .unwrap()
            .deleted_at,
        Some(50)
    );
    assert_eq!(
        db.get_node_any(&active_file.id)
            .unwrap()
            .unwrap()
            .deleted_at,
        Some(100)
    );
}

#[test]
fn list_trashed_nodes_shows_top_level_with_original_path_and_folder_summary() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    let root = db.create_folder(None, "Arsip", 1).unwrap();
    let child_dir = db.create_folder(Some(&root.id), "Liburan", 2).unwrap();
    let f1 = db
        .create_file_node(Some(&child_dir.id), "1.jpg", 300, None, &[3u8; 32], 3)
        .unwrap();
    let _f2 = db
        .create_file_node(Some(&child_dir.id), "2.jpg", 700, None, &[4u8; 32], 4)
        .unwrap();

    db.soft_delete_node(&child_dir.id, 200).unwrap();
    assert_eq!(db.count_trashed_top_level_nodes().unwrap(), 1);
    let items = db.list_trashed_nodes(None).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].node.id, child_dir.id);
    assert_eq!(items[0].original_path, "Vault / Arsip");
    assert_eq!(items[0].descendant_count, 2);
    assert_eq!(items[0].total_size_bytes, 1000);

    // Pencarian berdasarkan path asal atau nama.
    assert_eq!(db.list_trashed_nodes(Some("arsip")).unwrap().len(), 1);
    assert_eq!(db.list_trashed_nodes(Some("tidak-ada")).unwrap().len(), 0);
    assert_eq!(
        db.get_node_any(&f1.id).unwrap().unwrap().deleted_at,
        Some(200)
    );
}

#[test]
fn restore_node_restores_matching_subtree_handles_missing_parent_and_name_collision() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let parent = db.create_folder(None, "Docs", 1).unwrap();
    let folder = db.create_folder(Some(&parent.id), "Proyek", 2).unwrap();
    let keep_in_trash = db
        .create_file_node(Some(&folder.id), "lama.txt", 10, None, &[5u8; 32], 3)
        .unwrap();
    let restore_with_dir = db
        .create_file_node(Some(&folder.id), "aktif.txt", 20, None, &[6u8; 32], 4)
        .unwrap();

    db.soft_delete_node(&keep_in_trash.id, 50).unwrap();
    db.soft_delete_node(&folder.id, 100).unwrap();
    // Hapus permanen parent sehingga fallback restore harus ke root Vault.
    db.soft_delete_node(&parent.id, 150).unwrap();
    db.purge_nodes(std::slice::from_ref(&parent.id), 160)
        .unwrap();

    // Buat folder aktif dengan nama sama di root untuk memicu resolusi bentrok nama.
    db.create_folder(None, "Proyek", 170).unwrap();

    let restored = db.restore_node(&folder.id).unwrap();
    assert_eq!(restored.parent_id, None);
    assert_eq!(restored.name, "Proyek (pulih)");
    assert!(db.get_node(&restore_with_dir.id).unwrap().is_some());
    // File lama yang timestamp hapusnya berbeda tetap berada di Sampah.
    assert!(db.get_node(&keep_in_trash.id).unwrap().is_none());
    assert_eq!(
        db.get_node_any(&keep_in_trash.id)
            .unwrap()
            .unwrap()
            .deleted_at,
        Some(50)
    );

    // Uji resolusi bentrok nama file dengan ekstensi.
    let dup1 = db
        .create_file_node(None, "laporan.pdf", 30, None, &[7u8; 32], 210)
        .unwrap();
    db.soft_delete_node(&dup1.id, 211).unwrap();
    let _active_same = db
        .create_file_node(None, "laporan.pdf", 30, None, &[8u8; 32], 212)
        .unwrap();
    let dup_restored = db.restore_node(&dup1.id).unwrap();
    assert_eq!(dup_restored.name, "laporan (pulih).pdf");
}

fn ids(nodes: &[&NodeRecord]) -> Vec<String> {
    nodes.iter().map(|n| n.id.clone()).collect()
}

#[test]
fn relocate_node_uses_the_exact_name_or_refuses() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let a = db.create_folder(None, "A", 1).unwrap();
    let b = db.create_folder(None, "B", 1).unwrap();
    let sub = db.create_folder(Some(&a.id), "Sub", 1).unwrap();
    let file = |db: &VaultDb, parent: &str, name: &str, hash: u8| {
        db.create_file_node(Some(parent), name, 1, None, &[hash; 32], 7)
            .unwrap()
    };
    let one = file(&db, &a.id, "satu.txt", 1);
    let two = file(&db, &b.id, "Dua.txt", 2);

    // Pindah sekaligus ganti nama; waktu ubah tetap.
    db.relocate_node(&one.id, Some(&b.id), "tiga.txt", None, 50)
        .unwrap();
    let moved = db.get_node(&one.id).unwrap().unwrap();
    assert_eq!(
        (moved.parent_id, moved.name.as_str(), moved.modified_at),
        (Some(b.id.clone()), "tiga.txt", 7)
    );
    // Ganti huruf besar/kecil pada nama sendiri diizinkan.
    db.relocate_node(&one.id, Some(&b.id), "Tiga.txt", None, 50)
        .unwrap();
    // Bentrok ditolak tanpa akhiran "(2)".
    assert!(matches!(
        db.relocate_node(&one.id, Some(&b.id), "dua.txt", None, 50),
        Err(DbError::NameTaken(_))
    ));
    assert_eq!(db.get_node(&one.id).unwrap().unwrap().name, "Tiga.txt");
    // Menimpa: yang lama masuk Sampah.
    db.relocate_node(&one.id, Some(&b.id), "Dua.txt", Some(&two.id), 60)
        .unwrap();
    assert!(db.get_node(&two.id).unwrap().is_none());
    assert_eq!(db.list_trashed_nodes(None).unwrap()[0].node.id, two.id);
    // Folder tidak bisa masuk ke dalam dirinya, dan item lama tidak ikut terbuang.
    assert!(matches!(
        db.relocate_node(&a.id, Some(&sub.id), "A", None, 70),
        Err(DbError::MoveIntoDescendant(_))
    ));
    assert!(matches!(
        db.relocate_node(&a.id, Some(&one.id), "A", None, 70),
        Err(DbError::TargetNotAFolder(_))
    ));

    db.set_node_times(&one.id, None, Some(99)).unwrap();
    let node = db.get_node(&one.id).unwrap().unwrap();
    assert_eq!((node.created_at, node.modified_at), (7, 99));
}

#[test]
fn folder_emptied_one_by_one_is_restored_whole() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let album = db.create_folder(None, "Album", 1).unwrap();
    let sub = db.create_folder(Some(&album.id), "Sub", 1).unwrap();
    let file = |db: &VaultDb, parent: &str, name: &str, hash: u8| {
        db.create_file_node(Some(parent), name, 1, None, &[hash; 32], 1)
            .unwrap()
    };
    let long_gone = file(&db, &album.id, "lama.jpg", 1);
    let top = file(&db, &album.id, "atas.jpg", 2);
    let deep = file(&db, &sub.id, "dalam.jpg", 4);
    db.soft_delete_node(&long_gone.id, 50).unwrap();

    // Urutan Windows: isi dulu, baru foldernya, dengan detik yang berbeda.
    let mut trashed = HashSet::new();
    db.soft_delete_node(&deep.id, 100).unwrap();
    trashed.insert(deep.id.clone());
    db.soft_delete_folder_with(&sub.id, &trashed, 101).unwrap();
    trashed.insert(sub.id.clone());
    db.soft_delete_node(&top.id, 102).unwrap();
    let twin = file(&db, &album.id, "atas.jpg", 3);
    db.soft_delete_node(&twin.id, 103).unwrap();
    trashed.extend([top.id, twin.id]);
    db.soft_delete_folder_with(&album.id, &trashed, 104)
        .unwrap();

    // Sampah: folder utuh, file yang dihapus jauh sebelumnya, dan nama kembar.
    let items = db.list_trashed_nodes(None).unwrap();
    assert_eq!(items.len(), 3);
    let whole = items.iter().find(|t| t.node.id == album.id).unwrap();
    assert_eq!(whole.descendant_count, 3);

    db.restore_node(&album.id).unwrap();
    for id in [&sub.id, &deep.id] {
        assert!(db.get_node(id).unwrap().is_some());
    }
    assert!(db.get_node(&long_gone.id).unwrap().is_none());
}

#[test]
fn move_nodes_reparents_files_and_whole_subtrees() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let a = db.create_folder(None, "A", 1).unwrap();
    let b = db.create_folder(None, "B", 1).unwrap();
    let inner = db.create_folder(Some(&a.id), "Dalam", 1).unwrap();
    let deep = db
        .create_file_node(Some(&inner.id), "x.txt", 1, None, &[1u8; 32], 1)
        .unwrap();

    // Folder beserta isinya, dengan ID ganda dalam satu permintaan.
    let out = db.move_nodes(&ids(&[&inner, &inner]), Some(&b.id)).unwrap();
    assert_eq!((out.moved_count, out.skipped_same_parent), (1, 0));
    assert!(out.renamed.is_empty());
    let moved = db.get_node(&inner.id).unwrap().unwrap();
    assert_eq!(moved.parent_id.as_deref(), Some(b.id.as_str()));
    assert_eq!(moved.modified_at, 1);
    assert_eq!(db.get_node(&deep.id).unwrap().unwrap(), deep);
    assert!(db.list_children(Some(&a.id)).unwrap().is_empty());

    // File ke root dan kembali; pindah ke tempat yang sama tidak mengubah apa pun.
    db.move_nodes(&ids(&[&deep]), None).unwrap();
    let at_root = db.get_node(&deep.id).unwrap().unwrap();
    assert_eq!(at_root.parent_id, None);
    let same = db.move_nodes(&ids(&[&deep]), None).unwrap();
    assert_eq!((same.moved_count, same.skipped_same_parent), (0, 1));
    assert_eq!(db.get_node(&deep.id).unwrap().unwrap(), at_root);
    db.move_nodes(&ids(&[&deep]), Some(&a.id)).unwrap();
    assert_eq!(db.list_children(Some(&a.id)).unwrap().len(), 1);
}

#[test]
fn move_nodes_rejects_cycles_and_bad_targets_without_partial_changes() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let file = db
        .create_file_node(None, "a.txt", 1, None, &[1u8; 32], 1)
        .unwrap();
    // Lebih dalam dari batas 128 milik `list_ancestors`.
    let top = db.create_folder(None, "0", 1).unwrap();
    let mut leaf = top.clone();
    for depth in 1..200 {
        leaf = db
            .create_folder(Some(&leaf.id), &depth.to_string(), 1)
            .unwrap();
    }

    for target in [&top, &leaf] {
        // `file` sah dan diproses lebih dulu, tetapi harus ikut dibatalkan.
        let err = db
            .move_nodes(&ids(&[&file, &top]), Some(&target.id))
            .unwrap_err();
        assert!(matches!(err, DbError::MoveIntoDescendant(id) if id == top.id));
        assert_eq!(db.get_node(&file.id).unwrap().unwrap(), file);
        assert_eq!(db.get_node(&top.id).unwrap().unwrap(), top);
    }

    let err = db.move_nodes(&ids(&[&top]), Some(&file.id)).unwrap_err();
    assert!(matches!(err, DbError::TargetNotAFolder(_)));

    let trashed = db.create_folder(None, "Sampah", 1).unwrap();
    db.soft_delete_node(&trashed.id, 5).unwrap();
    for (moving, target) in [(&file, &trashed), (&trashed, &top)] {
        let err = db
            .move_nodes(&ids(&[moving]), Some(&target.id))
            .unwrap_err();
        assert!(matches!(err, DbError::NodeNotFound(id) if id == trashed.id));
    }
}

#[test]
fn move_nodes_renames_on_case_insensitive_conflicts() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let target = db.create_folder(None, "Tujuan", 1).unwrap();
    let mut move_in = |name: &str, kind: NodeKind| {
        let src = db.create_folder(None, "Asal", 1).unwrap();
        let node = match kind {
            NodeKind::Folder => db.create_folder(Some(&src.id), name, 1),
            NodeKind::File => db.create_file_node(Some(&src.id), name, 1, None, &[1u8; 32], 1),
        }
        .unwrap();
        let out = db.move_nodes(&ids(&[&node]), Some(&target.id)).unwrap();
        let new_name = db.get_node(&node.id).unwrap().unwrap().name;
        let expected: Vec<String> = if new_name == name {
            Vec::new()
        } else {
            vec![new_name.clone()]
        };
        assert_eq!(out.renamed, expected);
        new_name
    };
    use NodeKind::{File, Folder};
    assert_eq!(move_in("foto.jpg", File), "foto.jpg");
    assert_eq!(move_in("Foto.JPG", File), "Foto (2).JPG");
    assert_eq!(move_in("foto.jpg", File), "foto (3).jpg");
    assert_eq!(move_in(".env", File), ".env");
    assert_eq!(move_in(".env", File), ".env (2)");
    assert_eq!(move_in("Arsip v1.0", Folder), "Arsip v1.0");
    assert_eq!(move_in("arsip V1.0", Folder), "arsip V1.0 (2)");

    // Dua file bernama sama dari folder berbeda dalam satu batch.
    let a = db.create_folder(None, "A", 1).unwrap();
    let b = db.create_folder(None, "B", 1).unwrap();
    let fa = db
        .create_file_node(Some(&a.id), "a.txt", 1, None, &[1u8; 32], 1)
        .unwrap();
    let fb = db
        .create_file_node(Some(&b.id), "a.txt", 1, None, &[2u8; 32], 1)
        .unwrap();
    let out = db.move_nodes(&ids(&[&fa, &fb]), Some(&target.id)).unwrap();
    assert_eq!(out.moved_count, 2);
    assert_eq!(out.renamed, ["a (2).txt"]);
    assert_eq!(db.get_node(&fa.id).unwrap().unwrap().name, "a.txt");
}

#[test]
fn purge_nodes_and_empty_trash_respect_fk_dedup_packfile_and_queue_telegram_deletes() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let dir = db.create_folder(None, "Bundle", 1).unwrap();

    // 1. Blob mandiri non-duplikat (langsung orphan saat di-purge).
    let solo_blob_id = [10u8; 32];
    db.insert_blob(&BlobRecord {
        id: solo_blob_id,
        channel_id: 777,
        message_id: 101,
        nonce_prefix: [1u8; 16],
        plain_size: 100,
        cipher_size: 116,
        is_packfile: false,
        created_at: 1,
    })
    .unwrap();
    let solo = db
        .create_file_node(Some(&dir.id), "solo.mkv", 100, None, &[11u8; 32], 2)
        .unwrap();
    db.insert_file_extents(
        &solo.id,
        &[FileExtentRecord {
            node_id: solo.id.clone(),
            extent_index: 0,
            blob_id: solo_blob_id,
            blob_offset: 0,
            length: 100,
        }],
    )
    .unwrap();

    // 2. Packfile berisi 2 file (hanya orphan setelah KEDUANYA dihapus permanen).
    let pack_blob_id = [20u8; 32];
    db.insert_blob(&BlobRecord {
        id: pack_blob_id,
        channel_id: 777,
        message_id: 202,
        nonce_prefix: [2u8; 16],
        plain_size: 50,
        cipher_size: 66,
        is_packfile: true,
        created_at: 1,
    })
    .unwrap();
    let p1 = db
        .create_file_node(None, "p1.jpg", 25, None, &[21u8; 32], 2)
        .unwrap();
    let p2 = db
        .create_file_node(None, "p2.jpg", 25, None, &[22u8; 32], 2)
        .unwrap();
    db.insert_file_extents(
        &p1.id,
        &[FileExtentRecord {
            node_id: p1.id.clone(),
            extent_index: 0,
            blob_id: pack_blob_id,
            blob_offset: 0,
            length: 25,
        }],
    )
    .unwrap();
    db.insert_file_extents(
        &p2.id,
        &[FileExtentRecord {
            node_id: p2.id.clone(),
            extent_index: 0,
            blob_id: pack_blob_id,
            blob_offset: 25,
            length: 25,
        }],
    )
    .unwrap();

    // 3. Deduplikasi: 1 file aktif, 1 di Sampah.
    let dedup_blob_id = [30u8; 32];
    db.insert_blob(&BlobRecord {
        id: dedup_blob_id,
        channel_id: 777,
        message_id: 303,
        nonce_prefix: [3u8; 16],
        plain_size: 40,
        cipher_size: 56,
        is_packfile: false,
        created_at: 1,
    })
    .unwrap();
    let d_active = db
        .create_file_node(None, "copy1.bin", 40, None, &[31u8; 32], 2)
        .unwrap();
    let d_trash = db
        .create_file_node(None, "copy2.bin", 40, None, &[31u8; 32], 2)
        .unwrap();
    for n in [&d_active, &d_trash] {
        db.insert_file_extents(
            &n.id,
            &[FileExtentRecord {
                node_id: n.id.clone(),
                extent_index: 0,
                blob_id: dedup_blob_id,
                blob_offset: 0,
                length: 40,
            }],
        )
        .unwrap();
    }

    // Purge folder berisi solo.mkv (bottom-up FK safe).
    db.soft_delete_node(&dir.id, 100).unwrap();
    // Pindahkan p1 dan d_trash ke sampah; p2 tetap aktif.
    db.soft_delete_node(&p1.id, 101).unwrap();
    db.soft_delete_node(&d_trash.id, 102).unwrap();

    let empty_out = db.empty_trash(200).unwrap();
    assert_eq!(empty_out.orphan_blob_ids, vec![solo_blob_id]);
    assert_eq!(empty_out.queued_telegram_deletes, 1);
    // pack_blob_id & dedup_blob_id masih dirujuk oleh p2 & d_active.
    assert!(db.get_blob(&solo_blob_id).unwrap().is_none());
    assert!(db.get_blob(&pack_blob_id).unwrap().is_some());
    assert!(db.get_blob(&dedup_blob_id).unwrap().is_some());

    // Sekarang hapus permanen p2 -> pack_blob_id ikut orphan!
    let p2_out = db.purge_nodes(&[p2.id], 201).unwrap();
    assert_eq!(p2_out.orphan_blob_ids, vec![pack_blob_id]);
    assert!(db.get_blob(&pack_blob_id).unwrap().is_none());

    let pending: Vec<i64> = db
        .list_pending_telegram_deletes(50)
        .unwrap()
        .into_iter()
        .map(|p| p.message_id)
        .collect();
    assert_eq!(pending, vec![101, 202]);
}

#[test]
fn sanitize_for_snapshot_preserves_pending_telegram_deletes() {
    let db = VaultDb::open_in_memory().expect("open memory db");
    db.enqueue_pending_telegram_deletes(555, &[10, 20], "blob", 1000)
        .unwrap();
    db.insert_bot_worker(&BotWorkerRecord {
        id: "b1".to_owned(),
        display_name: "Bot".to_owned(),
        bot_user_id: Some(1),
        token_dpapi: vec![1, 2, 3],
        enabled: true,
        flood_until: None,
        last_error: None,
        created_at: 1000,
    })
    .unwrap();

    db.sanitize_for_snapshot().unwrap();
    assert!(db.list_bot_workers().unwrap().is_empty());
    assert_eq!(db.count_pending_telegram_deletes().unwrap(), 2);
}

fn insert_test_blob(db: &VaultDb, id: u8, message_id: i64, plain: u64, is_packfile: bool) {
    db.insert_blob(&BlobRecord {
        id: [id; BLOB_ID_LEN],
        channel_id: 777,
        message_id,
        nonce_prefix: [id; NONCE_PREFIX_LEN],
        plain_size: plain,
        cipher_size: plain + 16,
        is_packfile,
        created_at: 1,
    })
    .unwrap();
}

fn insert_test_file(
    db: &mut VaultDb,
    name: &str,
    hash: u8,
    blob: u8,
    offset: u64,
    len: u64,
) -> String {
    let node = db
        .create_file_node(None, name, len, None, &[hash; 32], 2)
        .unwrap();
    db.insert_file_extents(
        &node.id,
        &[FileExtentRecord {
            node_id: node.id.clone(),
            extent_index: 0,
            blob_id: [blob; BLOB_ID_LEN],
            blob_offset: offset,
            length: len,
        }],
    )
    .unwrap();
    node.id
}

#[test]
fn vault_stats_of_empty_vault_is_all_zero() {
    let db = VaultDb::open_in_memory().unwrap();
    assert_eq!(db.vault_stats().unwrap(), VaultStats::default());
}

#[test]
fn vault_stats_tracks_active_dedup_and_trash() {
    let mut db = VaultDb::open_in_memory().unwrap();
    db.create_folder(None, "Foto", 1).unwrap();
    insert_test_blob(&db, 1, 101, 1000, false);
    insert_test_blob(&db, 2, 102, 500, false);
    let a = insert_test_file(&mut db, "a.iso", 1, 1, 0, 1000);
    insert_test_file(&mut db, "b.iso", 2, 2, 0, 500);

    let before = VaultStats {
        active_file_count: 2,
        active_folder_count: 1,
        active_logical_bytes: 1500,
        telegram_blob_count: 2,
        telegram_stored_bytes: 1532,
        ..VaultStats::default()
    };
    assert_eq!(db.vault_stats().unwrap(), before);
    assert_eq!(before.total_active_nodes(), 3);

    // Duplikat menaikkan ukuran logis & hemat dedup, bukan isi Telegram.
    db.deduplicate_file(None, "a-copy.iso", &a, 3).unwrap();
    let deduped = VaultStats {
        active_file_count: 3,
        active_logical_bytes: 2500,
        dedup_saved_bytes: 1000,
        ..before
    };
    assert_eq!(db.vault_stats().unwrap(), deduped);

    // Soft delete hanya memindahkan angka dari aktif ke Sampah.
    db.soft_delete_node(&a, 4).unwrap();
    assert_eq!(
        db.vault_stats().unwrap(),
        VaultStats {
            active_file_count: 2,
            active_logical_bytes: 1500,
            trash_file_count: 1,
            trash_logical_bytes: 1000,
            ..deduped
        }
    );
}

#[test]
fn vault_stats_partially_purged_packfile_does_not_underflow() {
    let mut db = VaultDb::open_in_memory().unwrap();
    insert_test_blob(&db, 9, 109, 50, true);
    let p1 = insert_test_file(&mut db, "p1.jpg", 1, 9, 0, 25);
    insert_test_file(&mut db, "p2.jpg", 2, 9, 25, 25);
    // Dua file berbeda dalam satu packfile bukan duplikat.
    assert_eq!(db.vault_stats().unwrap().dedup_saved_bytes, 0);

    db.soft_delete_node(&p1, 3).unwrap();
    db.purge_nodes(&[p1], 4).unwrap();
    assert_eq!(
        db.vault_stats().unwrap(),
        VaultStats {
            active_file_count: 1,
            active_logical_bytes: 25,
            telegram_blob_count: 1,
            telegram_stored_bytes: 66,
            ..VaultStats::default()
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn database_copy_in_the_shared_temp_folder_is_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let dest = std::env::temp_dir().join(format!("nusadisk-vacuum-{}.db", uuid::Uuid::now_v7()));
    let db = VaultDb::open_in_memory().unwrap();
    db.vacuum_into(&dest).unwrap();
    let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
    std::fs::remove_file(&dest).unwrap();
    assert_eq!(mode, 0o600);
}

#[test]
fn a_taken_name_gets_a_suffix_instead_of_a_twin() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let album = db.create_folder(None, "Album", 1).unwrap();
    let twin = db.create_folder(None, "album", 1).unwrap();
    assert_eq!(twin.name, "album (2)");

    let parent = Some(album.id.as_str());
    let file = |db: &VaultDb, name: &str, hash: u8| {
        db.create_file_node(parent, name, 1, None, &[hash; 32], 1)
            .unwrap()
    };
    let first = file(&db, "foto.jpg", 1);
    let second = file(&db, "foto.jpg", 2);
    let third = db
        .deduplicate_file(parent, "Foto.jpg", &first.id, 1)
        .unwrap();
    assert_eq!(second.name, "foto (2).jpg");
    assert_eq!(third.name, "Foto (3).jpg");
    // Yang dikembalikan sama dengan yang tersimpan.
    for node in [&twin, &second, &third] {
        assert_eq!(db.get_node(&node.id).unwrap().as_ref(), Some(node));
    }

    let renamed = db.rename_node(&second.id, "FOTO.jpg").unwrap();
    assert_eq!(renamed.name, "FOTO (2).jpg");
    // Nama sendiri tidak dianggap bentrok.
    assert_eq!(
        db.rename_node(&first.id, "FOTO.jpg").unwrap().name,
        "FOTO.jpg"
    );

    db.soft_delete_node(&album.id, 9).unwrap();
    assert!(db.list_children(parent).unwrap().is_empty());
}

#[test]
fn twins_from_an_older_version_are_renamed_once_when_the_vault_opens() {
    let dir = std::env::temp_dir().join(format!("nusadisk-twins-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("vault.db");
    let db = VaultDb::open(&path).unwrap();
    let album = db.create_folder(None, "Album", 1).unwrap();
    let insert = |id: &str, parent: Option<&str>, name: &str, deleted_at: Option<i64>| {
        db.conn
            .execute(
                "INSERT INTO nodes (id, parent_id, name, kind, created_at, modified_at, deleted_at)
                 VALUES (?1, ?2, ?3, 'file', 5, 5, ?4)",
                params![id, parent, name, deleted_at],
            )
            .unwrap();
    };
    let inside = Some(album.id.as_str());
    insert("a", inside, "foto.jpg", None);
    insert("b", inside, "foto.jpg", None);
    insert("c", inside, "FOTO.jpg", None);
    insert("d", inside, "foto.jpg", Some(7));
    insert("e", None, "x", None);
    insert("f", None, "x", None);
    db.set_meta(SCHEMA_VERSION_KEY, &1u32.to_le_bytes())
        .unwrap();
    drop(db);

    let db = VaultDb::open(&path).unwrap();
    let name = |id: &str| db.get_node_any(id).unwrap().unwrap().name;
    // Yang paling lama mempertahankan namanya; isi Sampah tidak disentuh.
    assert_eq!(
        ["a", "b", "c", "d", "e", "f"].map(name),
        [
            "foto.jpg",
            "foto (2).jpg",
            "FOTO (3).jpg",
            "foto.jpg",
            "x",
            "x (2)"
        ]
    );
    assert_eq!(db.get_node("b").unwrap().unwrap().modified_at, 5);
    db.soft_delete_node(&album.id, 9).unwrap();
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn organizing_a_file_keeps_its_modified_date() {
    let mut db = VaultDb::open_in_memory().expect("open memory db");
    let album = db.create_folder(None, "Album", 1).unwrap();
    let photo = db
        .create_file_node(None, "foto.jpg", 1, None, &[1; 32], 7)
        .unwrap();
    let date = |db: &VaultDb| db.get_node_any(&photo.id).unwrap().unwrap().modified_at;

    db.rename_node(&photo.id, "pantai.jpg").unwrap();
    assert_eq!(date(&db), 7);
    db.move_nodes(std::slice::from_ref(&photo.id), Some(&album.id))
        .unwrap();
    assert_eq!(date(&db), 7);
    db.soft_delete_node(&photo.id, 50).unwrap();
    assert_eq!(date(&db), 7);
    db.restore_node(&photo.id).unwrap();
    assert_eq!(date(&db), 7);
}

#[test]
fn several_nodes_are_trashed_together_even_with_their_own_parent() {
    let mut db = VaultDb::open_in_memory().unwrap();
    let folder = db.create_folder(None, "folder", 1).unwrap().id;
    let file = |parent: Option<&str>, name: &str| {
        db.create_file_node(parent, name, 1, None, &[1; 32], 1)
            .unwrap()
            .id
    };
    let inner = file(Some(&folder), "isi.jpg");
    let last = file(Some(&folder), "akhir.jpg");
    let other = file(None, "lain.jpg");

    // Hasil pencarian: folder di antara dua file miliknya.
    let picked = [inner.clone(), folder.clone(), last, other];
    db.soft_delete_nodes(&picked, 5).unwrap();
    assert_eq!(db.count_active_nodes().unwrap(), 0);
    let mut names: Vec<_> = db
        .list_trashed_nodes(None)
        .unwrap()
        .into_iter()
        .map(|item| (item.node.name, item.descendant_count))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [("folder".to_owned(), 2), ("lain.jpg".to_owned(), 0)]
    );
    db.restore_node(&folder).unwrap();
    assert!(db.get_node(&inner).unwrap().is_some());
}
