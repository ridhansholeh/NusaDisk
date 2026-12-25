//! NusaDisk virtual filesystem untuk Windows berbasis WinFsp,
//! lengkap dengan Encrypted LRU Disk Cache (default `5 GiB`) dan Sequential
//! Read-Ahead Prefetcher.

pub mod cache;
mod media_server;
pub mod path;
mod read_file;
#[cfg(target_os = "windows")]
mod winfsp_fs;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nusadisk_core::telegram::TelegramError;
use nusadisk_core::{DEFAULT_CACHE_LIMIT_BYTES, VaultReadHandle};
use thiserror::Error;
use tracing::info;

pub use cache::{CacheStats, CachedBlockReader, DEFAULT_PREFETCH_BLOCKS};
pub use media_server::{MediaStream, open_media_stream};
pub use path::{
    ResolvedNode, VirtualEntry, build_virtual_path_for_node, resolve_directory_entries,
    resolve_virtual_path, sanitize_windows_name,
};
pub use read_file::{read_node_bytes_limited, read_vault_file};

/// Label volume default yang ditampilkan di Windows Explorer.
pub const DEFAULT_VOLUME_LABEL: &str = "NusaDisk — Telegram Vault";

/// Huruf drive default di Windows.
pub const DEFAULT_DRIVE_LETTER: char = 'Z';

/// Direktori default cache LRU terenkripsi (`%LOCALAPPDATA%\NusaDisk\cache`).
pub fn default_cache_dir() -> PathBuf {
    nusadisk_core::vault::default_data_dir().join("cache")
}

/// Status siklus hidup virtual drive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum MountState {
    #[default]
    Unmounted,
    Mounting,
    Mounted {
        drive_letter: char,
        volume_label: String,
        read_only: bool,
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
            readonly: false,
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
            readonly: false,
        })
    }

    pub fn with_readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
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
    #[error("vault must be unlocked with an active channel before mounting")]
    VaultNotReady,
    #[error("WinFsp mount failed: {0}")]
    MountFailed(String),
    #[error("file is {size} bytes, over the {limit} byte limit")]
    FileTooLarge { size: u64, limit: u64 },
    #[error("this file is still being uploaded; try again when it finishes")]
    StillUploading,
    #[error("Telegram FLOOD_WAIT: wait {seconds}s")]
    FloodWait { seconds: u64 },
    #[error("VFS I/O error: {0}")]
    Io(String),
    #[error("WinFsp mount is only supported on Windows")]
    UnsupportedPlatform,
}

impl From<TelegramError> for VfsError {
    fn from(err: TelegramError) -> Self {
        match err {
            TelegramError::FloodWait { seconds } => Self::FloodWait { seconds },
            err => Self::Io(err.to_string()),
        }
    }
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

/// Mengembalikan daftar huruf drive `D..=Z` yang belum terpakai di Windows
/// (mengutamakan `'Z'` di posisi paling awal bila tersedia).
pub fn available_drive_letters() -> Vec<char> {
    #[cfg(target_os = "windows")]
    let used_mask: u32 = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    #[cfg(not(target_os = "windows"))]
    let used_mask: u32 = 0;

    let mut letters = Vec::new();
    for ch in ('D'..='Z').rev() {
        let bit = (ch as u8 - b'A') as u32;
        if (used_mask & (1u32 << bit)) == 0 {
            letters.push(ch);
        }
    }
    letters
}

/// Pengontrol mount virtual drive NusaDisk beserta cache LRU terenkripsi.
pub struct VfsController {
    state: MountState,
    cache: Arc<CachedBlockReader>,
    #[cfg(target_os = "windows")]
    host: Option<winfsp_fs::MountedHost>,
}

impl Default for VfsController {
    fn default() -> Self {
        Self::new(default_cache_dir(), DEFAULT_CACHE_LIMIT_BYTES)
    }
}

impl VfsController {
    pub fn new(cache_dir: PathBuf, cache_limit_bytes: u64) -> Self {
        Self {
            state: MountState::Unmounted,
            cache: Arc::new(CachedBlockReader::new(cache_dir, cache_limit_bytes)),
            #[cfg(target_os = "windows")]
            host: None,
        }
    }

    pub fn state(&self) -> &MountState {
        &self.state
    }

    pub fn mounted_drive_letter(&self) -> Option<char> {
        match &self.state {
            MountState::Mounted { drive_letter, .. } => Some(*drive_letter),
            _ => None,
        }
    }

    /// Pembaca blok bersama; dipakai juga oleh pratinjau di dalam aplikasi.
    pub fn reader(&self) -> Arc<CachedBlockReader> {
        Arc::clone(&self.cache)
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    pub fn set_cache_limit(&self, max_bytes: u64) {
        self.cache.set_max_bytes(max_bytes);
    }

    pub fn clear_cache(&self) {
        self.cache.clear_all();
    }

    /// Menghapus cache disk & RAM untuk sekumpulan `blob_id` yang telah di-purge permanen.
    pub fn evict_blobs(&self, blob_ids: &[[u8; nusadisk_core::crypto::BLOB_ID_LEN]]) {
        for blob_id in blob_ids {
            self.cache.evict_blob(blob_id);
        }
    }

    /// Memasang virtual drive `readonly` melalui driver WinFsp.
    pub fn mount(
        &mut self,
        config: &MountConfig,
        read_handle: VaultReadHandle,
    ) -> Result<(), VfsError> {
        if !is_winfsp_installed() {
            self.state = MountState::Error(VfsError::DriverMissing.to_string());
            return Err(VfsError::DriverMissing);
        }
        let Some(session) = read_handle.session() else {
            return Err(VfsError::VaultNotReady);
        };
        if session.channel.is_none() {
            return Err(VfsError::VaultNotReady);
        }

        // Lepas mount lama bila masih terpasang.
        self.unmount();
        self.state = MountState::Mounting;

        #[cfg(target_os = "windows")]
        {
            match winfsp_fs::MountedHost::mount(config, read_handle, Arc::clone(&self.cache)) {
                Ok(host) => {
                    self.host = Some(host);
                    self.state = MountState::Mounted {
                        drive_letter: config.drive_letter(),
                        volume_label: config.volume_label().to_owned(),
                        read_only: config.is_readonly(),
                    };
                    info!(
                        drive = %config.drive_letter(),
                        label = %config.volume_label(),
                        "virtual drive mounted"
                    );
                    Ok(())
                }
                Err(err) => {
                    self.state = MountState::Error(err.to_string());
                    Err(err)
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = config;
            self.state = MountState::Error(VfsError::UnsupportedPlatform.to_string());
            Err(VfsError::UnsupportedPlatform)
        }
    }

    /// Melepas virtual drive dan membersihkan hot plaintext cache di RAM.
    pub fn unmount(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(host) = self.host.take() {
            host.unmount();
        }
        self.cache.clear_hot_memory();
        self.state = MountState::Unmounted;
    }
}

impl Drop for VfsController {
    fn drop(&mut self) {
        self.unmount();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_writable_z() {
        let cfg = MountConfig::default();
        assert_eq!(cfg.drive_letter(), 'Z');
        assert!(!cfg.is_readonly());
        assert!(cfg.clone().with_readonly(true).is_readonly());
        assert_eq!(cfg.volume_label(), DEFAULT_VOLUME_LABEL);
    }

    #[test]
    fn validates_and_normalizes_drive_letter() {
        let cfg = MountConfig::new('d', "Arsip Pribadi").expect("lowercase letter should work");
        assert_eq!(cfg.drive_letter(), 'D');
        assert!(!cfg.is_readonly());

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
