//! NusaDisk virtual filesystem berbasis WinFsp di Windows dan FUSE di Linux,
//! lengkap dengan Encrypted LRU Disk Cache (default `5 GiB`) dan Sequential
//! Read-Ahead Prefetcher.

pub mod cache;
#[cfg(any(target_os = "windows", target_os = "linux"))]
mod drive;
#[cfg(target_os = "linux")]
mod fuse_fs;
mod media_server;
#[cfg(target_os = "linux")]
mod mount_point;
pub mod path;
mod read_file;
#[cfg(all(test, any(target_os = "windows", target_os = "linux")))]
#[path = "tests/support.rs"]
mod test_support;
#[cfg(target_os = "windows")]
mod winfsp_fs;

#[cfg(target_os = "linux")]
use fuse_fs::MountedHost;
#[cfg(target_os = "windows")]
use winfsp_fs::MountedHost;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nusadisk_core::telegram::TelegramError;
use nusadisk_core::{DEFAULT_CACHE_LIMIT_BYTES, VaultReadHandle};
use thiserror::Error;
#[cfg(any(windows, target_os = "linux"))]
use tracing::info;

pub use cache::{CacheStats, CachedBlockReader, DEFAULT_PREFETCH_BLOCKS};
pub use media_server::{MediaStream, open_media_stream};
pub use path::{
    ResolvedNode, VirtualEntry, build_virtual_path_for_node, resolve_directory_entries,
    resolve_virtual_path,
};
pub use read_file::{read_node_bytes_limited, read_vault_file};

/// Label volume default yang ditampilkan di Windows Explorer.
pub const DEFAULT_VOLUME_LABEL: &str = "NusaDisk — Telegram Vault";

/// Huruf drive default di Windows.
pub const DEFAULT_DRIVE_LETTER: char = 'Z';

/// Direktori default cache LRU terenkripsi.
pub use nusadisk_core::vault::default_cache_dir;

/// Status siklus hidup virtual drive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum MountState {
    #[default]
    Unmounted,
    Mounting,
    Mounted {
        root: PathBuf,
        volume_label: String,
        read_only: bool,
    },
    Error(VfsError),
}

/// Folder akar drive: `Z:\\` di Windows, `~/NusaDisk` di Linux. `letter` hanya
/// berlaku di Windows.
pub fn default_root(letter: char) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let _ = letter;
        std::env::home_dir()
            .expect("no home directory")
            .join("NusaDisk")
    }
    #[cfg(not(target_os = "linux"))]
    PathBuf::from(format!("{letter}:\\"))
}

/// Nama singkat drive untuk ditampilkan: `Z:` atau `~/NusaDisk`.
pub fn drive_label(root: &Path) -> String {
    #[cfg(target_os = "linux")]
    if let Some(rest) = std::env::home_dir()
        .as_deref()
        .and_then(|home| root.strip_prefix(home).ok())
    {
        return Path::new("~").join(rest).display().to_string();
    }
    root.display().to_string().trim_end_matches('\\').to_owned()
}

/// Konfigurasi tervalidasi untuk memasang drive virtual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountConfig {
    drive_letter: char,
    root: PathBuf,
    volume_label: String,
    readonly: bool,
}

impl Default for MountConfig {
    fn default() -> Self {
        Self {
            drive_letter: DEFAULT_DRIVE_LETTER,
            root: default_root(DEFAULT_DRIVE_LETTER),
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
            root: default_root(normalized),
            volume_label: label,
            readonly: false,
        })
    }

    pub fn with_readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    /// Memasang di folder lain, untuk tes.
    #[cfg(all(test, target_os = "linux"))]
    fn at(mut self, root: PathBuf) -> Self {
        self.root = root;
        self
    }

    pub fn drive_letter(&self) -> char {
        self.drive_letter
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn volume_label(&self) -> &str {
        &self.volume_label
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }
}

/// Error yang dihasilkan oleh lapisan virtual filesystem.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VfsError {
    #[error("invalid Windows drive letter '{0}': expected A-Z")]
    InvalidDriveLetter(char),
    #[error("volume label cannot be empty")]
    EmptyVolumeLabel,
    #[cfg_attr(
        target_os = "linux",
        error("FUSE is not available; install the fuse3 package")
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        error("WinFsp driver is not installed on this system")
    )]
    DriverMissing,
    #[error("vault must be unlocked with an active channel before mounting")]
    VaultNotReady,
    #[error("{} already exists and is not an empty folder", .0.display())]
    MountPointNotEmpty(PathBuf),
    #[error("{} is already in use by NusaDisk or another drive", .0.display())]
    MountPointBusy(PathBuf),
    #[cfg_attr(target_os = "linux", error("the drive could not be mounted: {0}"))]
    #[cfg_attr(not(target_os = "linux"), error("WinFsp mount failed: {0}"))]
    MountFailed(String),
    #[error("file is {size} bytes, over the {limit} byte limit")]
    FileTooLarge { size: u64, limit: u64 },
    #[error("this file is still being uploaded; try again when it finishes")]
    StillUploading,
    #[error("Telegram FLOOD_WAIT: wait {seconds}s")]
    FloodWait { seconds: u64 },
    #[error("VFS I/O error: {0}")]
    Io(String),
    #[error("the virtual drive is not supported on this system")]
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

/// Memeriksa apakah drive bisa dipasang di sistem ini: driver WinFsp di Windows,
/// paket `fuse3` di Linux.
pub fn is_drive_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        Path::new(r"C:\Program Files (x86)\WinFsp").exists()
            || Path::new(r"C:\Program Files\WinFsp").exists()
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/dev/fuse").exists() && mount_point::fusermount_available()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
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
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    host: Option<MountedHost>,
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
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            host: None,
        }
    }

    pub fn state(&self) -> &MountState {
        &self.state
    }

    /// Folder akar drive selama terpasang.
    pub fn mounted_root(&self) -> Option<PathBuf> {
        match &self.state {
            MountState::Mounted { root, .. } => Some(root.clone()),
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

    /// Memasang virtual drive.
    pub fn mount(
        &mut self,
        config: &MountConfig,
        read_handle: VaultReadHandle,
    ) -> Result<(), VfsError> {
        if !is_drive_available() {
            self.state = MountState::Error(VfsError::DriverMissing);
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

        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            match MountedHost::mount(config, read_handle, Arc::clone(&self.cache)) {
                Ok(host) => {
                    self.host = Some(host);
                    self.state = MountState::Mounted {
                        root: config.root().to_owned(),
                        volume_label: config.volume_label().to_owned(),
                        read_only: config.is_readonly(),
                    };
                    info!(
                        drive = %config.root().display(),
                        label = %config.volume_label(),
                        "virtual drive mounted"
                    );
                    Ok(())
                }
                Err(err) => {
                    self.state = MountState::Error(err.clone());
                    Err(err)
                }
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = config;
            self.state = MountState::Error(VfsError::UnsupportedPlatform);
            Err(VfsError::UnsupportedPlatform)
        }
    }

    /// Membereskan drive yang dilepas dari luar aplikasi, misalnya lewat tombol eject.
    /// `true` bila itu baru saja terjadi.
    #[cfg(target_os = "linux")]
    pub fn release_if_detached(&mut self) -> bool {
        let detached = self.host.as_ref().is_some_and(|host| !host.is_attached());
        if detached {
            self.unmount();
        }
        detached
    }

    /// Melepas virtual drive dan membersihkan hot plaintext cache di RAM.
    pub fn unmount(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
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
#[path = "tests/lib.rs"]
mod tests;
