use super::*;

#[test]
fn closing_hides_only_a_window_that_can_come_back() {
    for case in 0..16 {
        let [quitting, to_tray, tray_available, can_hide] = [1, 2, 4, 8].map(|bit| case & bit != 0);
        let expected = if case == 2 | 4 | 8 {
            CloseAction::ToTray
        } else {
            CloseAction::Quit
        };
        assert_eq!(
            close_action(quitting, to_tray, tray_available, can_hide),
            expected
        );
    }
}

#[test]
fn mount_errors_are_translated() {
    use nusadisk_shared::Locale;
    use nusadisk_vfs::VfsError;

    let folder = PathBuf::from("/home/u/NusaDisk");
    let text = |locale, err: &VfsError| drive::mount_error_text(locale, err);
    let busy = VfsError::MountPointBusy(folder.clone());
    let full = VfsError::MountPointNotEmpty(folder);
    let failed = VfsError::MountFailed("Permission denied".into());
    let io = VfsError::Io("Permission denied".into());

    assert_eq!(
        text(Locale::Id, &full),
        "/home/u/NusaDisk: folder ini sudah ada dan tidak kosong"
    );
    assert_eq!(
        text(Locale::En, &full),
        "/home/u/NusaDisk: this folder already exists and is not empty"
    );
    assert_eq!(
        text(Locale::Id, &busy),
        "/home/u/NusaDisk: sudah dipakai NusaDisk atau drive lain"
    );
    for err in [&failed, &io] {
        assert_eq!(
            text(Locale::Id, err),
            "Drive gagal dipasang: Permission denied"
        );
    }
    // Cara memasangnya sudah tertulis tepat di bawahnya.
    assert_eq!(
        text(Locale::Id, &VfsError::DriverMissing),
        nusadisk_shared::t(Locale::Id, TextKey::DriveStatusDriverMissing)
    );
}
