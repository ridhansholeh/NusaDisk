use super::*;

#[test]
fn closing_hides_only_with_a_working_tray() {
    for quitting in [false, true] {
        for to_tray in [false, true] {
            for tray_available in [false, true] {
                let expected = if (quitting, to_tray, tray_available) == (false, true, true) {
                    CloseAction::ToTray
                } else {
                    CloseAction::Quit
                };
                assert_eq!(close_action(quitting, to_tray, tray_available), expected);
            }
        }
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
        "/home/u/NusaDisk: sedang dipakai NusaDisk lain"
    );
    assert_eq!(
        text(Locale::Id, &failed),
        "Drive gagal dipasang: Permission denied"
    );
    assert_ne!(
        text(Locale::Id, &VfsError::DriverMissing),
        text(Locale::En, &VfsError::DriverMissing)
    );
}
