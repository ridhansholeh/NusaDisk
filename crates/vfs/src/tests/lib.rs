use super::*;

#[test]
fn default_config_is_writable_z() {
    let cfg = MountConfig::default();
    assert_eq!(cfg.drive_letter(), 'Z');
    assert!(!cfg.is_readonly());
    assert!(cfg.clone().with_readonly(true).is_readonly());
    assert_eq!(cfg.volume_label(), DEFAULT_VOLUME_LABEL);
}

#[test]
fn validates_and_normalizes_drive_letter() {
    let cfg = MountConfig::new('d', "Arsip Pribadi").expect("lowercase letter should work");
    assert_eq!(cfg.drive_letter(), 'D');
    assert!(!cfg.is_readonly());

    assert_eq!(
        MountConfig::new('1', "Invalid"),
        Err(VfsError::InvalidDriveLetter('1'))
    );
    assert_eq!(
        MountConfig::new('Z', "   "),
        Err(VfsError::EmptyVolumeLabel)
    );
}
