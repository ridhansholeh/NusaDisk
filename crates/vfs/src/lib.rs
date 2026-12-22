//! NusaDisk virtual filesystem (`readonly`) untuk Windows berbasis WinFsp.
//!
//! Fase 0 menyediakan validasi konfigurasi mount, deteksi driver WinFsp, dan
//! kontrak `VfsController`. Integrasi driver `winfsp`, LRU disk cache, dan
//! sequential read-ahead prefetcher diimplementasikan pada Fase 3.

use std::path::Path;

use thiserror::Error;
use tracing::info;

/// Label volume default yang ditampilkan di Windows Explorer.
pub const DEFAULT_VOLUME_LABEL: &str = "NusaDisk — Telegram Vault";

/// Huruf drive default di Windows.
pub const DEFAULT_DRIVE_LETTER: char = 'Z';

/// Status siklus hidup virtual drive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum MountState {
    #[default]
    Unmounted,
    Mounting,
    Mounted {
        drive_letter: char,
        volume_label: String,
    },
    Error(String),
}

/// Konfigurasi tervalidasi untuk mount virtual drive Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountConfig {
    drive_letter: char,
    volume_label: String,
    readonly: bool,
}

impl Default for MountConfig {
    fn default() -> Self {
        Self {
            drive_letter: DEFAULT_DRIVE_LETTER,
            volume_label: DEFAULT_VOLUME_LABEL.to_string(),
            readonly: true,
        }
    }
}

impl MountConfig {
    /// Membuat konfigurasi mount tervalidasi (`readonly` selalu `true` di v1).
    pub fn new(drive_letter: char, volume_label: impl Into<String>) -> Result<Self, VfsError> {
        let normalized = drive_letter.to_ascii_uppercase();
        if !normalized.is_ascii_uppercase() {
            return Err(VfsError::InvalidDriveLetter(drive_letter));
        }

        let label = volume_label.into().trim().to_string();
        if label.is_empty() {
            return Err(VfsError::EmptyVolumeLabel);
        }

        Ok(Self {
            drive_letter: normalized,
            volume_label: label,
            readonly: true,
        })
    }

    pub fn drive_letter(&self) -> char {
        self.drive_letter
    }

    pub fn volume_label(&self) -> &str {
        &self.volume_label
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }
}

/// Error yang dihasilkan oleh lapisan virtual filesystem.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum VfsError {
    #[error("invalid Windows drive letter '{0}': expected A-Z")]
    InvalidDriveLetter(char),
    #[error("volume label cannot be empty")]
    EmptyVolumeLabel,
    #[error("WinFsp driver is not installed on this system")]
    DriverMissing,
    #[error("WinFsp readonly mount is scheduled for Phase 3 and not yet implemented")]
    NotYetImplemented,
}

/// Memeriksa apakah driver WinFsp terpasang pada lokasi standar Windows.
pub fn is_winfsp_installed() -> bool {
    #[cfg(target_os = "windows")]
    {
        Path::new(r"C:\Program Files (x86)\WinFsp").exists()
            || Path::new(r"C:\Program Files\WinFsp").exists()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Pengontrol mount virtual drive NusaDisk.
#[derive(Debug, Default)]
pub struct VfsController {
    state: MountState,
}

impl VfsController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &MountState {
        &self.state
    }

    /// Meminta mount virtual drive `readonly`.
    ///
    /// Pada Fase 0, metode ini selalu memvalidasi keberadaan WinFsp lalu
    /// mengembalikan [`VfsError::NotYetImplemented`] secara eksplisit agar UI
    /// tidak pernah menampilkan status mount palsu.
    pub fn mount(&mut self, config: &MountConfig) -> Result<(), VfsError> {
        if !is_winfsp_installed() {
            self.state = MountState::Error(VfsError::DriverMissing.to_string());
            return Err(VfsError::DriverMissing);
        }

        info!(
            drive = %config.drive_letter(),
            label = %config.volume_label(),
            readonly = config.is_readonly(),
            "WinFsp detected; mount engine arrives in Phase 3"
        );
        Err(VfsError::NotYetImplemented)
    }

    /// Melepas virtual drive jika sedang terpasang.
    pub fn unmount(&mut self) {
        self.state = MountState::Unmounted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_readonly_z() {
        let cfg = MountConfig::default();
        assert_eq!(cfg.drive_letter(), 'Z');
        assert!(cfg.is_readonly());
        assert_eq!(cfg.volume_label(), DEFAULT_VOLUME_LABEL);
    }

    #[test]
    fn validates_and_normalizes_drive_letter() {
        let cfg = MountConfig::new('d', "Arsip Pribadi").expect("lowercase letter should work");
        assert_eq!(cfg.drive_letter(), 'D');
        assert!(cfg.is_readonly());

        assert_eq!(
            MountConfig::new('1', "Invalid"),
            Err(VfsError::InvalidDriveLetter('1'))
        );
        assert_eq!(
            MountConfig::new('Z', "   "),
            Err(VfsError::EmptyVolumeLabel)
        );
    }
}
