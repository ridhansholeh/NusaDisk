//! Sistem internasionalisasi (i18n) berbasis *stable intent keys*.
//!
//! Bahasa default NusaDisk adalah Bahasa Indonesia (`Locale::Id`), sementara
//! seluruh teks UI terstruktur agar Bahasa Inggris (`Locale::En`) siap dipakai
//! untuk rilis open-source publik.

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};

/// Locale antarmuka yang didukung NusaDisk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Locale {
    #[default]
    Id,
    En,
}

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::En => "EN",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Id => "Bahasa Indonesia",
            Self::En => "English",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Id => Self::En,
            Self::En => Self::Id,
        }
    }
}

/// State global locale aktif pada aplikasi GPUI.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppLocale(pub Locale);

impl Global for AppLocale {}

/// Membaca locale aktif dari global state GPUI (default `Locale::Id`).
pub fn current_locale(cx: &App) -> Locale {
    cx.try_global::<AppLocale>()
        .map(|state| state.0)
        .unwrap_or(Locale::Id)
}

/// Mengganti locale aktif dan menyegarkan seluruh jendela.
pub fn set_locale(locale: Locale, cx: &mut App) {
    cx.set_global(AppLocale(locale));
    cx.refresh_windows();
}

/// Kunci terjemahan berbasis niat stabil (bukan potongan kalimat).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    AppTitle,
    AppTagline,
    NavSectionTitle,
    NavAllFiles,
    NavPhotos,
    NavVideos,
    NavIsoArchives,
    DrivePanelTitle,
    DriveLetterLabel,
    DriveStatusUnmounted,
    DriveStatusReady,
    DriveStatusDriverMissing,
    DriveCacheSummary,
    DriveMountScheduledNote,
    ActionUploadFiles,
    ActionUploadFolder,
    ActionSettings,
    ActionTestEngine,
    ActionSwitchLanguage,
    ActionToggleTheme,
    ActionClose,
    ActionUnmountDisabled,
    ExplorerEmptyTitle,
    ExplorerEmptyBody,
    ExplorerFilterAllDesc,
    ExplorerFilterPhotosDesc,
    ExplorerFilterVideosDesc,
    ExplorerFilterIsoDesc,
    ExplorerPhaseNote,
    TransferQueueTitle,
    TransferQueueEmpty,
    TransferPingWaiting,
    StatusChannelDisconnected,
    StatusBotPoolCount,
    StatusIndexPending,
    StatusEngineReady,
    StatusEngineStarting,
    SettingsDialogTitle,
    SettingsDescription,
    SettingsLanguageLabel,
    SettingsThemeLabel,
    SettingsThemeDark,
    SettingsThemeLight,
    SettingsDriverLabel,
    SettingsLicenseLabel,
    SettingsRepoNote,
    SettingsWarningNote,
    NotificationPhaseOneTitle,
    NotificationPhaseOneBody,
}

impl TextKey {
    pub const ALL: &'static [Self] = &[
        Self::AppTitle,
        Self::AppTagline,
        Self::NavSectionTitle,
        Self::NavAllFiles,
        Self::NavPhotos,
        Self::NavVideos,
        Self::NavIsoArchives,
        Self::DrivePanelTitle,
        Self::DriveLetterLabel,
        Self::DriveStatusUnmounted,
        Self::DriveStatusReady,
        Self::DriveStatusDriverMissing,
        Self::DriveCacheSummary,
        Self::DriveMountScheduledNote,
        Self::ActionUploadFiles,
        Self::ActionUploadFolder,
        Self::ActionSettings,
        Self::ActionTestEngine,
        Self::ActionSwitchLanguage,
        Self::ActionToggleTheme,
        Self::ActionClose,
        Self::ActionUnmountDisabled,
        Self::ExplorerEmptyTitle,
        Self::ExplorerEmptyBody,
        Self::ExplorerFilterAllDesc,
        Self::ExplorerFilterPhotosDesc,
        Self::ExplorerFilterVideosDesc,
        Self::ExplorerFilterIsoDesc,
        Self::ExplorerPhaseNote,
        Self::TransferQueueTitle,
        Self::TransferQueueEmpty,
        Self::TransferPingWaiting,
        Self::StatusChannelDisconnected,
        Self::StatusBotPoolCount,
        Self::StatusIndexPending,
        Self::StatusEngineReady,
        Self::StatusEngineStarting,
        Self::SettingsDialogTitle,
        Self::SettingsDescription,
        Self::SettingsLanguageLabel,
        Self::SettingsThemeLabel,
        Self::SettingsThemeDark,
        Self::SettingsThemeLight,
        Self::SettingsDriverLabel,
        Self::SettingsLicenseLabel,
        Self::SettingsRepoNote,
        Self::SettingsWarningNote,
        Self::NotificationPhaseOneTitle,
        Self::NotificationPhaseOneBody,
    ];
}

/// Mengembalikan teks terlokalisasi untuk kombinasi `locale` dan `key`.
pub fn t(locale: Locale, key: TextKey) -> &'static str {
    match locale {
        Locale::Id => translate_id(key),
        Locale::En => translate_en(key),
    }
}

/// Membantu menerjemahkan `key` sesuai locale aktif di `App`.
pub fn tr(cx: &App, key: TextKey) -> &'static str {
    t(current_locale(cx), key)
}

fn translate_id(key: TextKey) -> &'static str {
    match key {
        TextKey::AppTitle => "NusaDisk",
        TextKey::AppTagline => "Virtual Disk Terenkripsi Berbasis Telegram",
        TextKey::NavSectionTitle => "Kategori Arsip",
        TextKey::NavAllFiles => "Semua File",
        TextKey::NavPhotos => "Foto",
        TextKey::NavVideos => "Video",
        TextKey::NavIsoArchives => "ISO & Arsip",
        TextKey::DrivePanelTitle => "Drive Virtual",
        TextKey::DriveLetterLabel => "Huruf Drive",
        TextKey::DriveStatusUnmounted => "Belum terpasang",
        TextKey::DriveStatusReady => "WinFsp terdeteksi",
        TextKey::DriveStatusDriverMissing => "Driver WinFsp belum terpasang",
        TextKey::DriveCacheSummary => "Batas cache default",
        TextKey::DriveMountScheduledNote => "Mount readonly WinFsp akan diaktifkan pada Fase 3.",
        TextKey::ActionUploadFiles => "Unggah File",
        TextKey::ActionUploadFolder => "Unggah Folder",
        TextKey::ActionSettings => "Pengaturan",
        TextKey::ActionTestEngine => "Uji Engine",
        TextKey::ActionSwitchLanguage => "Ganti Bahasa",
        TextKey::ActionToggleTheme => "Ubah Tema",
        TextKey::ActionClose => "Tutup",
        TextKey::ActionUnmountDisabled => "Pasang Drive",
        TextKey::ExplorerEmptyTitle => "Vault belum terhubung ke Telegram",
        TextKey::ExplorerEmptyBody => {
            "Pada Fase 0, kerangka UI dan bridge Tokio sudah aktif. Login MTProto, enkripsi blok 1 MiB, dan unggahan ke Private Channel masuk pada Fase 1."
        }
        TextKey::ExplorerFilterAllDesc => "Menampilkan seluruh folder dan file terenkripsi.",
        TextKey::ExplorerFilterPhotosDesc => {
            "Koleksi foto (packfile & thumbnail WebP pada Fase 2)."
        }
        TextKey::ExplorerFilterVideosDesc => {
            "Koleksi video (seekable 1 MiB & thumbnail sidecar FFmpeg LGPL)."
        }
        TextKey::ExplorerFilterIsoDesc => "Image ISO dan arsip berukuran besar (chunk maks 1 GiB).",
        TextKey::ExplorerPhaseNote => "Mode fondasi Fase 0",
        TextKey::TransferQueueTitle => "Antrean Transfer",
        TextKey::TransferQueueEmpty => "Belum ada unggahan atau unduhan yang berjalan.",
        TextKey::TransferPingWaiting => {
            "Tekan “Uji Engine” untuk memverifikasi bridge Tokio ↔ GPUI."
        }
        TextKey::StatusChannelDisconnected => "Channel: Belum terhubung",
        TextKey::StatusBotPoolCount => "Bot Pool",
        TextKey::StatusIndexPending => "Indeks: Menunggu onboarding",
        TextKey::StatusEngineReady => "Engine Tokio: Siap",
        TextKey::StatusEngineStarting => "Engine Tokio: Memulai…",
        TextKey::SettingsDialogTitle => "Pengaturan NusaDisk",
        TextKey::SettingsDescription => {
            "Konfigurasi dasar antarmuka, bahasa, tema Warm Amber/Gold, dan status driver Windows."
        }
        TextKey::SettingsLanguageLabel => "Bahasa Antarmuka",
        TextKey::SettingsThemeLabel => "Tema Tampilan",
        TextKey::SettingsThemeDark => "Gelap",
        TextKey::SettingsThemeLight => "Terang",
        TextKey::SettingsDriverLabel => "Status Driver WinFsp",
        TextKey::SettingsLicenseLabel => "Lisensi Open-Source",
        TextKey::SettingsRepoNote => "Build Fase 0 · Fondasi 7 Crates",
        TextKey::SettingsWarningNote => {
            "Gunakan akun Telegram sekunder dan terapkan prinsip backup 3-2-1."
        }
        TextKey::NotificationPhaseOneTitle => "Segera hadir pada Fase 1",
        TextKey::NotificationPhaseOneBody => {
            "Login MTProto, Master Passphrase, dan unggahan terenkripsi akan dihubungkan pada Fase 1."
        }
    }
}

fn translate_en(key: TextKey) -> &'static str {
    match key {
        TextKey::AppTitle => "NusaDisk",
        TextKey::AppTagline => "Encrypted Virtual Disk Backed by Telegram",
        TextKey::NavSectionTitle => "Archive Categories",
        TextKey::NavAllFiles => "All Files",
        TextKey::NavPhotos => "Photos",
        TextKey::NavVideos => "Videos",
        TextKey::NavIsoArchives => "ISO & Archives",
        TextKey::DrivePanelTitle => "Virtual Drive",
        TextKey::DriveLetterLabel => "Drive Letter",
        TextKey::DriveStatusUnmounted => "Unmounted",
        TextKey::DriveStatusReady => "WinFsp detected",
        TextKey::DriveStatusDriverMissing => "WinFsp driver missing",
        TextKey::DriveCacheSummary => "Default cache limit",
        TextKey::DriveMountScheduledNote => "WinFsp readonly mount arrives in Phase 3.",
        TextKey::ActionUploadFiles => "Upload Files",
        TextKey::ActionUploadFolder => "Upload Folder",
        TextKey::ActionSettings => "Settings",
        TextKey::ActionTestEngine => "Ping Engine",
        TextKey::ActionSwitchLanguage => "Switch Language",
        TextKey::ActionToggleTheme => "Toggle Theme",
        TextKey::ActionClose => "Close",
        TextKey::ActionUnmountDisabled => "Mount Drive",
        TextKey::ExplorerEmptyTitle => "Vault is not connected to Telegram yet",
        TextKey::ExplorerEmptyBody => {
            "In Phase 0, the desktop shell and Tokio bridge are active. MTProto login, 1 MiB seekable encryption, and Private Channel uploads arrive in Phase 1."
        }
        TextKey::ExplorerFilterAllDesc => "Shows all encrypted folders and files.",
        TextKey::ExplorerFilterPhotosDesc => {
            "Photo collection (packfiles & encrypted WebP thumbnails in Phase 2)."
        }
        TextKey::ExplorerFilterVideosDesc => {
            "Video collection (1 MiB seekable blocks & LGPL FFmpeg sidecar thumbnails)."
        }
        TextKey::ExplorerFilterIsoDesc => "ISO images and large archives (up to 1 GiB chunks).",
        TextKey::ExplorerPhaseNote => "Phase 0 foundation mode",
        TextKey::TransferQueueTitle => "Transfer Queue",
        TextKey::TransferQueueEmpty => "No active uploads or downloads.",
        TextKey::TransferPingWaiting => "Click “Ping Engine” to verify the Tokio ↔ GPUI bridge.",
        TextKey::StatusChannelDisconnected => "Channel: Disconnected",
        TextKey::StatusBotPoolCount => "Bot Pool",
        TextKey::StatusIndexPending => "Index: Awaiting onboarding",
        TextKey::StatusEngineReady => "Tokio Engine: Ready",
        TextKey::StatusEngineStarting => "Tokio Engine: Starting…",
        TextKey::SettingsDialogTitle => "NusaDisk Settings",
        TextKey::SettingsDescription => {
            "Basic interface language, Warm Amber/Gold theme, and Windows driver status."
        }
        TextKey::SettingsLanguageLabel => "Interface Language",
        TextKey::SettingsThemeLabel => "Appearance",
        TextKey::SettingsThemeDark => "Dark",
        TextKey::SettingsThemeLight => "Light",
        TextKey::SettingsDriverLabel => "WinFsp Driver Status",
        TextKey::SettingsLicenseLabel => "Open-Source License",
        TextKey::SettingsRepoNote => "Phase 0 Build · 7-Crate Foundation",
        TextKey::SettingsWarningNote => {
            "Use a secondary Telegram account and follow the 3-2-1 backup rule."
        }
        TextKey::NotificationPhaseOneTitle => "Coming in Phase 1",
        TextKey::NotificationPhaseOneBody => {
            "MTProto login, Master Passphrase, and encrypted uploads will be wired in Phase 1."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_translation_keys_are_populated_and_clean() {
        for &key in TextKey::ALL {
            let id = t(Locale::Id, key);
            let en = t(Locale::En, key);
            assert!(!id.trim().is_empty(), "empty Indonesian text for {key:?}");
            assert!(!en.trim().is_empty(), "empty English text for {key:?}");
            assert!(
                !id.contains("..."),
                "use Unicode ellipsis '…' instead of '...' in ID for {key:?}"
            );
            assert!(
                !en.contains("..."),
                "use Unicode ellipsis '…' instead of '...' in EN for {key:?}"
            );
        }
    }

    #[test]
    fn default_locale_is_indonesian_and_toggles() {
        assert_eq!(Locale::default(), Locale::Id);
        assert_eq!(Locale::Id.toggle(), Locale::En);
        assert_eq!(Locale::En.toggle(), Locale::Id);
    }
}
