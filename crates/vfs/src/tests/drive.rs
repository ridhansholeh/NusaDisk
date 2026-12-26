use super::*;

#[test]
fn capacity_shows_the_contents_but_never_fills_up() {
    assert_eq!(display_capacity(0), PIB);
    assert_eq!(display_capacity(40 << 30), PIB);
    assert_eq!(display_capacity(PIB), 2 * PIB);
    assert!(display_capacity(i64::MAX as u64) > i64::MAX as u64);
}

#[cfg(target_os = "linux")]
#[test]
fn new_names_must_fit_the_vault() {
    use std::os::unix::ffi::OsStrExt as _;

    let name = |raw: &[u8]| check_new_name(OsStr::from_bytes(raw)).map(str::to_owned);
    assert_eq!(name(b"foto:1?.jpg").as_deref(), Ok("foto:1?.jpg"));
    assert_eq!(name(b"foto\xff.jpg"), Err(DriveError::InvalidName));
    let kana = "\u{3042}";
    assert_eq!(name(kana.repeat(255).as_bytes()), Ok(kana.repeat(255)));
    assert_eq!(
        name(kana.repeat(256).as_bytes()),
        Err(DriveError::InvalidName)
    );
}
