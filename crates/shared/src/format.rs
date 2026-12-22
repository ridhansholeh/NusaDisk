//! Helper pemformatan ukuran byte untuk antarmuka desktop.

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
}
