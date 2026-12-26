//! Teks yang berbeda di Linux: di sana tidak ada Windows, WinFsp, dan DPAPI.

use super::{Locale, TextKey};

pub(super) fn linux_text(locale: Locale, key: TextKey) -> Option<&'static str> {
    let (id, en) = match key {
        TextKey::DriveLetterLabel => ("Drive", "Drive"),
        TextKey::DriveStatusReady => ("FUSE terdeteksi", "FUSE detected"),
        TextKey::DriveStatusDriverMissing => {
            ("Paket fuse3 belum terpasang", "fuse3 package missing")
        }
        TextKey::DriveMountScheduledNote => (
            "Mount readonly FUSE akan diaktifkan pada Fase 3.",
            "FUSE readonly mount arrives in Phase 3.",
        ),
        TextKey::DriveDriverInstallHint => (
            "Pasang paket fuse3 dari distro Anda untuk mengaktifkan drive.",
            "Install your distro's fuse3 package to enable the drive.",
        ),
        TextKey::SettingsDescription => (
            "Konfigurasi dasar antarmuka, bahasa, tema Warm Amber/Gold, dan status FUSE.",
            "Basic interface language, Warm Amber/Gold theme, and FUSE status.",
        ),
        TextKey::SettingsDriverLabel => ("Status FUSE", "FUSE Status"),
        TextKey::SettingsRepoNote => (
            "Enkripsi NDKB v1, FUSE, Bot Pool & Auto-Updater",
            "NDKB v1 Encryption, FUSE, Bot Pool & Auto-Updater",
        ),
        TextKey::SettingsLaunchAtStartupLabel => ("Jalankan saat masuk desktop", "Launch at login"),
        TextKey::OnboardingTelegramHint => (
            "Masukkan kredensial dari my.telegram.org. Sesi MTProto disimpan terenkripsi dengan Secret Service.",
            "Enter credentials from my.telegram.org. Your MTProto session is encrypted locally with Secret Service.",
        ),
        TextKey::ExplorerDropZoneEmptyHint => (
            "Atau tarik & lepas file/folder dari manajer file ke sini",
            "Or drag & drop files/folders from your file manager here",
        ),
        _ => return None,
    };
    Some(match locale {
        Locale::Id => id,
        Locale::En => en,
    })
}
