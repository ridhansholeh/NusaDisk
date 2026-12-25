use super::*;

#[test]
fn capacity_shows_the_contents_but_never_fills_up() {
    assert_eq!(display_capacity(0), PIB);
    assert_eq!(display_capacity(40 << 30), PIB);
    assert_eq!(display_capacity(PIB), 2 * PIB);
    assert!(display_capacity(i64::MAX as u64) > i64::MAX as u64);
}
