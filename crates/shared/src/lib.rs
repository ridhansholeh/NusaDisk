//! Shared UI tokens, i18n, formatting helpers, dan tipe lintas-fitur untuk NusaDisk.

pub mod format;
pub mod i18n;
pub mod theme;

pub use format::{compute_eta_secs, format_bytes, format_eta, format_month, format_unix_timestamp};
pub use i18n::{AppLocale, Locale, TextKey, current_locale, set_locale, t, tr, with_placeholder};
pub use theme::apply_nusadisk_theme;

/// Kategori filter utama pada Sidebar dan Explorer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExplorerFilter {
    #[default]
    All,
    Photos,
    Videos,
    IsoArchives,
    Trash,
}

impl ExplorerFilter {
    pub const ALL: &'static [Self] = &[
        Self::All,
        Self::Photos,
        Self::Videos,
        Self::IsoArchives,
        Self::Trash,
    ];

    pub fn label_key(self) -> TextKey {
        match self {
            Self::All => TextKey::NavAllFiles,
            Self::Photos => TextKey::NavPhotos,
            Self::Videos => TextKey::NavVideos,
            Self::IsoArchives => TextKey::NavIsoArchives,
            Self::Trash => TextKey::NavTrash,
        }
    }

    pub fn description_key(self) -> TextKey {
        match self {
            Self::All => TextKey::ExplorerFilterAllDesc,
            Self::Photos => TextKey::ExplorerFilterPhotosDesc,
            Self::Videos => TextKey::ExplorerFilterVideosDesc,
            Self::IsoArchives => TextKey::ExplorerFilterIsoDesc,
            Self::Trash => TextKey::ExplorerFilterTrashDesc,
        }
    }

    pub fn element_id(self) -> &'static str {
        match self {
            Self::All => "nav-filter-all",
            Self::Photos => "nav-filter-photos",
            Self::Videos => "nav-filter-videos",
            Self::IsoArchives => "nav-filter-iso-archives",
            Self::Trash => "nav-filter-trash",
        }
    }
}
