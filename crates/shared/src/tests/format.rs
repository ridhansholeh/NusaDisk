use super::*;

#[test]
fn formats_common_sizes() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.50 KiB");
    assert_eq!(format_bytes(256 * 1024 * 1024), "256 MiB");
    assert_eq!(
        format_bytes(4 * 1024 * 1024 * 1024 + 215 * 1024 * 1024),
        "4.21 GiB"
    );
}

#[test]
fn formats_unix_timestamps_for_id_and_en() {
    // 2026-12-23T00:15:00Z
    let ts = 1_797_984_900;
    let id = format_unix_timestamp(ts, Locale::Id);
    let en = format_unix_timestamp(ts, Locale::En);
    assert!(
        id.contains("2026") && id.contains("Des"),
        "unexpected ID: {id}"
    );
    assert!(
        en.contains("2026") && en.contains("Dec"),
        "unexpected EN: {en}"
    );
    assert_eq!(format_unix_timestamp(i64::MAX, Locale::Id), "—");
    assert_eq!(format_month(ts, Locale::Id), "Desember 2026");
    assert_eq!(format_month(ts, Locale::En), "December 2026");
    assert_eq!(format_month(i64::MAX, Locale::Id), "—");
}

#[test]
fn computes_eta_secs_safely() {
    assert_eq!(compute_eta_secs(0, 1000, 0), None);
    assert_eq!(compute_eta_secs(0, 0, 1000), None);
    assert_eq!(compute_eta_secs(1000, 1000, 100), None);
    assert_eq!(compute_eta_secs(1500, 1000, 100), None);
    assert_eq!(compute_eta_secs(950, 1000, 200), Some(0));
    assert_eq!(compute_eta_secs(250, 1000, 250), Some(3));
}

#[test]
fn formats_eta_for_id_and_en() {
    assert_eq!(format_eta(0, Locale::Id), "< 1d");
    assert_eq!(format_eta(0, Locale::En), "< 1s");
    assert_eq!(format_eta(45, Locale::Id), "45d");
    assert_eq!(format_eta(45, Locale::En), "45s");
    assert_eq!(format_eta(192, Locale::Id), "3m 12d");
    assert_eq!(format_eta(192, Locale::En), "3m 12s");
    assert_eq!(format_eta(3600, Locale::Id), "1j");
    assert_eq!(format_eta(3600, Locale::En), "1h");
    assert_eq!(format_eta(5100, Locale::Id), "1j 25m");
    assert_eq!(format_eta(5100, Locale::En), "1h 25m");
    assert_eq!(format_eta(90_000, Locale::Id), "1hr 1j");
    assert_eq!(format_eta(90_000, Locale::En), "1d 1h");
}
