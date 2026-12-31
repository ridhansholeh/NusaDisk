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

/// Bulan dan tahun setempat dari timestamp Unix (detik), misalnya `Desember 2026`.
pub fn format_month(ts: i64, locale: Locale) -> String {
    let Some(utc) = DateTime::from_timestamp(ts, 0) else {
        return "—".to_owned();
    };
    let local = utc.with_timezone(&Local);
    let months = match locale {
        Locale::Id => [
            "Januari",
            "Februari",
            "Maret",
            "April",
            "Mei",
            "Juni",
            "Juli",
            "Agustus",
            "September",
            "Oktober",
            "November",
            "Desember",
        ],
        Locale::En => [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ],
    };
    format!("{} {}", months[local.month0() as usize], local.year())
}

/// Menghitung estimasi sisa waktu transfer dalam detik berdasarkan sisa byte
/// dan kecepatan rata-rata (`speed_bps`). Mengembalikan `None` bila kecepatan
/// belum tersedia atau transfer sudah selesai.
pub fn compute_eta_secs(bytes_done: u64, bytes_total: u64, speed_bps: u64) -> Option<u64> {
    if speed_bps == 0 || bytes_total == 0 || bytes_done >= bytes_total {
        return None;
    }
    let remaining = bytes_total - bytes_done;
    Some(remaining / speed_bps)
}

/// Memformat durasi estimasi waktu (ETA) secara ringkas sesuai bahasa aktif.
/// - Indonesia (`id`): `< 1d`, `45d`, `3m 12d`, `1j 25m`, `1hr 1j`
/// - English (`en`): `< 1s`, `45s`, `3m 12s`, `1h 25m`, `1d 1h`
pub fn format_eta(seconds: u64, locale: Locale) -> String {
    let (u_sec, u_min, u_hour, u_day) = match locale {
        Locale::Id => ("d", "m", "j", "hr"),
        Locale::En => ("s", "m", "h", "d"),
    };
    if seconds == 0 {
        return format!("< 1{u_sec}");
    }
    if seconds < 60 {
        return format!("{seconds}{u_sec}");
    }
    if seconds < 3600 {
        let mins = seconds / 60;
        let secs = seconds % 60;
        return if secs == 0 {
            format!("{mins}{u_min}")
        } else {
            format!("{mins}{u_min} {secs}{u_sec}")
        };
    }
    if seconds < 86_400 {
        let hours = seconds / 3600;
        let mins = (seconds % 3600) / 60;
        return if mins == 0 {
            format!("{hours}{u_hour}")
        } else {
            format!("{hours}{u_hour} {mins}{u_min}")
        };
    }
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3600;
    if hours == 0 {
        format!("{days}{u_day}")
    } else {
        format!("{days}{u_day} {hours}{u_hour}")
    }
}

#[cfg(test)]
#[path = "tests/format.rs"]
mod tests;
