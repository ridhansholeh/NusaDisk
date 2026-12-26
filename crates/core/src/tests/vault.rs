use super::*;

#[test]
fn telegram_api_id_round_trip() {
    let db = VaultDb::open_in_memory().expect("in-memory db should open");
    assert_eq!(load_telegram_api_id(&db).unwrap(), None);
    save_telegram_api_id(&db, 123456).unwrap();
    assert_eq!(load_telegram_api_id(&db).unwrap(), Some(123456));
    // Non-positive values are ignored.
    save_telegram_api_id(&db, 0).unwrap();
    assert_eq!(load_telegram_api_id(&db).unwrap(), Some(123456));
}

#[test]
fn vfs_settings_round_trip_and_default() {
    let db = VaultDb::open_in_memory().expect("in-memory db should open");
    assert_eq!(load_vfs_settings(&db), VfsSettings::default());

    let custom = VfsSettings {
        drive_letter: 'Y',
        volume_label: "Arsip Keluarga".to_owned(),
        cache_limit_bytes: 10 * 1024 * 1024 * 1024,
        auto_mount: true,
        read_only_mount: true,
        minimize_to_tray: false,
        launch_at_startup: true,
        upload_connections: 6,
        auto_check_updates: false,
        skipped_update_version: Some("0.2.0".to_owned()),
        last_update_check_at: Some(1_700_000_000),
    };
    save_vfs_settings(&db, &custom).unwrap();
    assert_eq!(load_vfs_settings(&db), custom);
}

#[test]
fn vfs_settings_legacy_json_defaults_upload_connections() {
    let db = VaultDb::open_in_memory().expect("in-memory db should open");
    let legacy = br#"{
            "drive_letter": "X",
            "volume_label": "Legacy Vault",
            "cache_limit_bytes": 2147483648,
            "auto_mount": true,
            "minimize_to_tray": false,
            "launch_at_startup": false
        }"#;
    db.set_meta(META_VFS_SETTINGS, legacy).unwrap();
    let loaded = load_vfs_settings(&db);
    assert_eq!(loaded.drive_letter, 'X');
    assert_eq!(loaded.upload_connections, DEFAULT_UPLOAD_CONNECTIONS);
    assert_eq!(loaded.normalized_upload_connections(), 4);
    assert!(!loaded.read_only_mount);
    assert!(loaded.auto_check_updates);
    assert_eq!(loaded.skipped_update_version, None);
    assert_eq!(loaded.last_update_check_at, None);
}

#[test]
fn change_passphrase_rewraps_without_changing_root_key() {
    let db = VaultDb::open_in_memory().expect("in-memory db should open");
    let fast = KdfParams::fast_for_tests();
    let (orig_root, orig_rk) =
        initialize_new_vault(&db, "old-passphrase-2026", None, fast).expect("init ok");

    // Passphrase baru terlalu pendek ditolak.
    assert!(matches!(
        change_vault_passphrase(&db, "old-passphrase-2026", "short", fast),
        Err(VaultError::PassphraseTooShort)
    ));
    // Passphrase lama salah ditolak.
    assert!(change_vault_passphrase(&db, "wrong-old-pass", "new-passphrase-2026", fast).is_err());

    change_vault_passphrase(&db, "old-passphrase-2026", "new-passphrase-2026", fast)
        .expect("change passphrase ok");

    // Passphrase lama tidak lagi berlaku, passphrase baru menghasilkan RootKey identik.
    assert!(unlock_vault_with_passphrase(&db, "old-passphrase-2026").is_err());
    let unlocked = unlock_vault_with_passphrase(&db, "new-passphrase-2026").expect("new unlock ok");
    assert_eq!(unlocked.as_bytes(), orig_root.as_bytes());

    // Recovery key tetap sama.
    let rk_after = export_vault_recovery_key(&db, "new-passphrase-2026").expect("export ok");
    assert_eq!(rk_after.as_str(), orig_rk.as_str());
}

#[test]
fn export_recovery_key_requires_valid_passphrase() {
    let db = VaultDb::open_in_memory().expect("in-memory db should open");
    let fast = KdfParams::fast_for_tests();
    let (_, expected_rk) =
        initialize_new_vault(&db, "correct-passphrase", None, fast).expect("init ok");

    assert!(export_vault_recovery_key(&db, "wrong-passphrase").is_err());
    let exported = export_vault_recovery_key(&db, "correct-passphrase").expect("export ok");
    assert_eq!(exported.as_str(), expected_rk.as_str());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_folders_follow_xdg_and_ignore_relative_values() {
    let home = Path::new("/home/u");
    let dir = |v: Option<&str>| xdg_dir(v.map(Into::into), home, ".local/share");
    assert_eq!(dir(None), Path::new("/home/u/.local/share/NusaDisk"));
    assert_eq!(dir(Some("/data")), Path::new("/data/NusaDisk"));
    assert_eq!(dir(Some("")), Path::new("/home/u/.local/share/NusaDisk"));
    assert_eq!(
        dir(Some("relatif")),
        Path::new("/home/u/.local/share/NusaDisk")
    );
}
