//! Helper pemformatan ukuran byte dan tanggal untuk antarmuka desktop.

use chrono::{DateTime, Datelike, Local, Timelike};

use crate::i18n::Locale;

/// Memformat ukuran byte menjadi string biner yang mudah dibaca manusia
/// (KiB, MiB, GiB, TiB).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit_ix = 0;
    while value >= 1024.0 && unit_ix < UNITS.len() - 1 {
        value /= 1024.0;
        unit_ix += 1;
    }

    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit_ix])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit_ix])
    } else {
        format!("{value:.2} {}", UNITS[unit_ix])
    }
}

/// Memformat timestamp Unix (detik) ke waktu lokal yang ramah pengguna.
pub fn format_unix_timestamp(ts: i64, locale: Locale) -> String {
    let Some(utc) = DateTime::from_timestamp(ts, 0) else {
        return "—".to_owned();
    };
    let local: DateTime<Local> = utc.with_timezone(&Local);
    let months_id = [
        "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des",
    ];
    let months_en = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let months = match locale {
        Locale::Id => months_id,
        Locale::En => months_en,
    };
    let month_ix = (local.month().saturating_sub(1) as usize).min(11);
    format!(
        "{:02} {} {}, {:02}:{:02}",
        local.day(),
        months[month_ix],
        local.year(),
        local.hour(),
        local.minute()
    )
}

#[cfg(test)]
mod tests {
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
    }
}
