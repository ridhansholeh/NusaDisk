use super::transfer::compute_ewma_speed_bps;
use super::*;
use crate::vault::{VaultState, initialize_new_vault};
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

fn recv_matching<T>(
    events: &Receiver<EngineEvent>,
    mut f: impl FnMut(EngineEvent) -> Option<T>,
) -> T {
    for _ in 0..32 {
        let ev = events.recv_blocking().expect("event channel closed early");
        if let Some(v) = f(ev) {
            return v;
        }
    }
    panic!("did not receive expected EngineEvent within 32 events");
}

#[test]
fn ping_and_query_status_round_trip() {
    let dir = std::env::temp_dir().join(format!("nusadisk-engine-ping-{}", Uuid::now_v7()));
    let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
        .expect("engine should start");
    let events = engine.events();

    let initial = events
        .recv_blocking()
        .expect("should receive initial status");
    assert_eq!(initial, EngineEvent::Status(EngineStatus::default()));
    let initial_state = events
        .recv_blocking()
        .expect("should receive initial vault state");
    assert_eq!(
        initial_state,
        EngineEvent::VaultStateChanged(VaultState::NeedsOnboarding)
    );
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::TransferQueueUpdated { .. }).then_some(())
    });

    engine
        .send(EngineCommand::Ping { seq: 42 })
        .expect("ping command should send");
    let (seq, uptime_ms) = recv_matching(&events, |ev| match ev {
        EngineEvent::Pong { seq, uptime_ms } => Some((seq, uptime_ms)),
        _ => None,
    });
    assert_eq!(seq, 42);
    assert!(uptime_ms < Duration::from_secs(30).as_millis() as u64);

    engine
        .send(EngineCommand::QueryStatus)
        .expect("query status should send");
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::Status(s) if s.engine_ready).then_some(())
    });

    engine.shutdown();
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::ShutdownComplete).then_some(())
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vault_onboarding_lock_unlock_lifecycle_and_debug_redaction() {
    let dir = std::env::temp_dir().join(format!("nusadisk-engine-lifecycle-{}", Uuid::now_v7()));
    let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
        .expect("engine should start");
    let events = engine.events();

    assert!(matches!(
        events.recv_blocking().unwrap(),
        EngineEvent::Status(_)
    ));
    assert_eq!(
        events.recv_blocking().unwrap(),
        EngineEvent::VaultStateChanged(VaultState::NeedsOnboarding)
    );
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::TransferQueueUpdated { .. }).then_some(())
    });

    let qr_cmd = EngineCommand::TelegramStartQrLogin {
        api_id: 12345,
        api_hash: "super-secret-api-hash".to_owned(),
    };
    let qr_dbg = format!("{qr_cmd:?}");
    assert!(!qr_dbg.contains("super-secret-api-hash"));
    assert!(qr_dbg.contains("[REDACTED]"));

    let bot_cmd = EngineCommand::AddBotWorker {
        display_name: "Bot A".to_owned(),
        token: "999999:SUPER-SECRET-BOT-TOKEN".to_owned(),
        api_hash: "super-secret-api-hash".to_owned(),
    };
    let bot_dbg = format!("{bot_cmd:?}");
    assert!(!bot_dbg.contains("SUPER-SECRET-BOT-TOKEN"));
    assert!(!bot_dbg.contains("super-secret-api-hash"));

    let init_cmd = EngineCommand::InitializeVault {
        passphrase: "super-secret-passphrase".to_owned(),
        channel: None,
    };
    assert!(!format!("{init_cmd:?}").contains("super-secret-passphrase"));
    let change_pw_cmd = EngineCommand::ChangePassphrase {
        old_passphrase: Zeroizing::new("old-secret-pw".to_owned()),
        new_passphrase: Zeroizing::new("new-secret-pw".to_owned()),
    };
    let change_pw_dbg = format!("{change_pw_cmd:?}");
    assert!(!change_pw_dbg.contains("old-secret-pw"));
    assert!(!change_pw_dbg.contains("new-secret-pw"));
    assert!(change_pw_dbg.contains("[REDACTED]"));
    let export_rk_cmd = EngineCommand::ExportRecoveryKey {
        passphrase: Zeroizing::new("export-secret-pw".to_owned()),
    };
    assert!(!format!("{export_rk_cmd:?}").contains("export-secret-pw"));
    let exported_ev = EngineEvent::RecoveryKeyExported {
        recovery_key: Zeroizing::new("SECRET-RECOVERY-KEY".to_owned()),
    };
    assert!(!format!("{exported_ev:?}").contains("SECRET-RECOVERY-KEY"));
    engine.send(init_cmd).unwrap();

    let recovery_key = recv_matching(&events, |ev| match ev {
        EngineEvent::VaultInitialized { recovery_key } => Some(recovery_key),
        _ => None,
    });
    let redacted_dbg = format!(
        "{:?}",
        EngineEvent::VaultInitialized {
            recovery_key: recovery_key.clone()
        }
    );
    assert!(!redacted_dbg.contains(&recovery_key));
    recv_matching(&events, |ev| {
        matches!(
            ev,
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        )
        .then_some(())
    });
    assert!(engine.read_handle().session().is_some());

    // Mutasi node memancarkan statistik vault terbaru.
    engine
        .send(EngineCommand::CreateFolder {
            parent_id: None,
            name: "Foto".to_owned(),
        })
        .unwrap();
    let stats = recv_matching(&events, |ev| match ev {
        EngineEvent::ExplorerSnapshot { vault_stats, .. } => Some(vault_stats),
        _ => None,
    });
    assert_eq!((stats.active_folder_count, stats.active_file_count), (1, 0));

    // Pindah node: hasil, snapshot segar, dan penolakan siklus.
    for name in ["Album", "foto"] {
        engine
            .send(EngineCommand::CreateFolder {
                parent_id: None,
                name: name.to_owned(),
            })
            .unwrap();
    }
    // Nama yang terpakai diberi akhiran dan diberitahukan, juga saat ganti nama.
    let next_renamed = || {
        recv_matching(&events, |ev| match ev {
            EngineEvent::NodesMoved { renamed } if !renamed.is_empty() => Some(renamed),
            _ => None,
        })
    };
    assert_eq!(next_renamed(), ["foto (2)"]);
    engine.send(EngineCommand::ListAllFolders).unwrap();
    let folders = recv_matching(&events, |ev| match ev {
        EngineEvent::AllFoldersListed { folders } => Some(folders),
        _ => None,
    });
    let folder_id = |name: &str| {
        let found = folders.iter().find(|f| f.name == name);
        found.expect(name).id.clone()
    };
    let (album, foto, foto_lower) = (folder_id("Album"), folder_id("Foto"), folder_id("foto (2)"));
    let rename_lower = |new_name: &str| {
        engine
            .send(EngineCommand::RenameNode {
                node_id: foto_lower.clone(),
                new_name: new_name.to_owned(),
            })
            .unwrap();
    };
    rename_lower("ALBUM");
    assert_eq!(next_renamed(), ["ALBUM (2)"]);
    let move_into_album = |node_id: &String| {
        engine
            .send(EngineCommand::MoveNodes {
                node_ids: vec![node_id.clone()],
                target_parent_id: Some(album.clone()),
            })
            .unwrap();
    };
    move_into_album(&foto);
    let left = recv_matching(&events, |ev| match ev {
        EngineEvent::ExplorerSnapshot { nodes, .. } if nodes.len() == 2 => Some(nodes),
        _ => None,
    });
    assert!(left.iter().all(|n| n.id != foto));
    rename_lower("foto");
    move_into_album(&foto_lower);
    assert_eq!(next_renamed(), ["foto (2)"]);
    move_into_album(&album);
    let into_descendant = recv_matching(&events, |ev| match ev {
        EngineEvent::MoveNodesFailed {
            into_descendant, ..
        } => Some(into_descendant),
        _ => None,
    });
    assert!(into_descendant);
    engine
        .send(EngineCommand::ListNodesFiltered {
            parent_id: None,
            category: None,
            search: None,
        })
        .unwrap();
    let stats = recv_matching(&events, |ev| match ev {
        EngineEvent::ExplorerSnapshot { vault_stats, .. } => Some(vault_stats),
        _ => None,
    });
    assert_eq!(stats.active_folder_count, 3);

    // Lock vault.
    // Perubahan dari drive virtual sampai ke Explorer, yang kembali ke root
    // bila folder yang sedang dibuka dihapus.
    let drive_db = VaultDb::open_existing(engine.read_handle().db_path()).unwrap();
    let opened = drive_db.create_folder(None, "Dibuka", 1).unwrap().id;
    engine
        .send(EngineCommand::ListNodesFiltered {
            parent_id: Some(opened.clone()),
            category: None,
            search: None,
        })
        .unwrap();
    drive_db
        .create_folder(Some(&opened), "Dari Drive", 1)
        .unwrap();
    engine.read_handle().notify_drive_changed();
    recv_matching(&events, |ev| match ev {
        EngineEvent::ExplorerSnapshot { nodes, .. } => {
            nodes.iter().any(|n| n.name == "Dari Drive").then_some(())
        }
        _ => None,
    });
    drive_db.soft_delete_node(&opened, 5).unwrap();
    engine.read_handle().notify_drive_changed();
    recv_matching(&events, |ev| {
        matches!(
            ev,
            EngineEvent::ExplorerSnapshot {
                parent_id: None,
                ..
            }
        )
        .then_some(())
    });

    engine.send(EngineCommand::LockVault).unwrap();
    recv_matching(&events, |ev| {
        matches!(
            ev,
            EngineEvent::VaultStateChanged(VaultState::Locked { .. })
        )
        .then_some(())
    });
    assert!(engine.read_handle().session().is_none());

    // Wrong passphrase rejected.
    engine
        .send(EngineCommand::UnlockWithPassphrase {
            passphrase: "wrong-password".to_owned(),
        })
        .unwrap();
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::VaultError { .. }).then_some(())
    });

    // Correct passphrase unlocks.
    engine
        .send(EngineCommand::UnlockWithPassphrase {
            passphrase: "super-secret-passphrase".to_owned(),
        })
        .unwrap();
    let unlocked_stats = recv_matching(&events, |ev| match ev {
        EngineEvent::VaultStateChanged(VaultState::Unlocked { stats, .. }) => Some(stats),
        _ => None,
    });
    assert_eq!(unlocked_stats, stats);
    assert!(engine.read_handle().session().is_some());

    // Lock again, reject foreign Recovery Key, then unlock with real Recovery Key.
    engine.send(EngineCommand::LockVault).unwrap();
    recv_matching(&events, |ev| {
        matches!(
            ev,
            EngineEvent::VaultStateChanged(VaultState::Locked { .. })
        )
        .then_some(())
    });
    let foreign_rk = crate::crypto::format_recovery_key(&RootKey::generate()).to_string();
    engine
        .send(EngineCommand::UnlockWithRecoveryKey {
            recovery_key: foreign_rk,
        })
        .unwrap();
    recv_matching(&events, |ev| {
        matches!(ev, EngineEvent::VaultError { .. }).then_some(())
    });
    engine
        .send(EngineCommand::UnlockWithRecoveryKey { recovery_key })
        .unwrap();
    recv_matching(&events, |ev| {
        matches!(
            ev,
            EngineEvent::VaultStateChanged(VaultState::Unlocked { .. })
        )
        .then_some(())
    });

    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_vault_without_session_reports_session_revoked_on_startup() {
    let dir = std::env::temp_dir().join(format!("nusadisk-engine-revoked-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = VaultDb::open(&dir.join("vault.db")).unwrap();
    let channel = TelegramChannelInfo {
        channel_id: 1001,
        access_hash: 42,
        title: "Vault Test".to_owned(),
    };
    initialize_new_vault(
        &db,
        "super-secret-passphrase",
        Some(&channel),
        KdfParams::fast_for_tests(),
    )
    .unwrap();
    drop(db);

    let mut engine = EngineHandle::start_with_options(dir.clone(), KdfParams::fast_for_tests())
        .expect("engine should start");
    let events = engine.events();

    let session_event = recv_matching(&events, |ev| match ev {
        EngineEvent::TelegramSessionChanged { state, api_id } => Some((state, api_id)),
        _ => None,
    });
    assert_eq!(session_event, (TelegramSessionState::SessionRevoked, None));

    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ewma_speed_calculation_smooths_samples() {
    // Sampel pertama langsung memakai kecepatan instan.
    let first = compute_ewma_speed_bps(0, 10 * 1024 * 1024, Duration::from_secs(1));
    assert_eq!(first, 10 * 1024 * 1024);

    // Sampel kedua menghaluskan dengan bobot 70% lama + 30% baru.
    let second = compute_ewma_speed_bps(first, 20 * 1024 * 1024, Duration::from_secs(1));
    assert_eq!(second, 13 * 1024 * 1024);

    // Durasi nol tidak membagi dengan nol.
    assert_eq!(compute_ewma_speed_bps(second, 1024, Duration::ZERO), second);
}

#[cfg(target_os = "linux")]
#[test]
fn data_folder_is_private_on_linux() {
    use std::os::unix::fs::PermissionsExt as _;

    let parent = std::env::temp_dir().join(format!("nusadisk-engine-mode-{}", Uuid::now_v7()));
    let new = parent.join("baru");
    let old = parent.join("lama");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();

    for dir in [new, old] {
        let mut engine = EngineHandle::start_with_data_dir(dir.clone()).expect("engine starts");
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", dir.display());
        engine.shutdown();
    }
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn only_a_lost_device_key_ends_the_telegram_session() {
    use super::context::state_after_connect_error;
    use crate::security::SecurityError;
    use crate::telegram::TelegramError;

    for err in [
        SecurityError::SecretKeyMissing,
        SecurityError::SecretUnreadable,
    ] {
        assert_eq!(
            state_after_connect_error(&TelegramError::Security(err)),
            TelegramSessionState::SessionRevoked
        );
    }
    for err in [
        TelegramError::Security(SecurityError::SecretStoreUnavailable("x".into())),
        TelegramError::Security(SecurityError::DpapiUnprotectFailed(5)),
        TelegramError::Transport("x".into()),
    ] {
        assert_eq!(
            state_after_connect_error(&err),
            TelegramSessionState::Disconnected
        );
    }
}

#[test]
fn backup_folders_are_remembered_and_can_be_removed() {
    let dir = std::env::temp_dir().join(format!("nusadisk-engine-backup-{}", uuid::Uuid::now_v7()));
    let docs = dir.join("Dokumen");
    std::fs::create_dir_all(&docs).unwrap();
    let start = || EngineHandle::start_with_options(dir.join("data"), KdfParams::default());
    let folders = |engine: &EngineHandle| {
        recv_matching(&engine.events(), |event| match event {
            EngineEvent::BackupFoldersUpdated { folders, .. } => Some(folders),
            _ => None,
        })
    };

    let engine = start().unwrap();
    assert!(folders(&engine).is_empty());
    let path = docs.clone();
    engine
        .send(EngineCommand::AddBackupFolder { path })
        .unwrap();
    assert_eq!(folders(&engine)[0].path, docs.to_str().unwrap());
    let path = docs.join("hilang");
    engine
        .send(EngineCommand::AddBackupFolder { path })
        .unwrap();
    let reason = recv_matching(&engine.events(), |event| match event {
        EngineEvent::BackupFolderRejected(reason) => Some(reason),
        _ => None,
    });
    assert_eq!(reason, crate::backup::BackupRejection::NotAFolder);
    drop(engine);

    let engine = start().unwrap();
    let folder_id = folders(&engine).remove(0).id;
    engine
        .send(EngineCommand::RemoveBackupFolder { folder_id })
        .unwrap();
    assert!(folders(&engine).is_empty());
    drop(engine);
    let _ = std::fs::remove_dir_all(&dir);
}
