//! Memeriksa folder komputer yang dicadangkan dan menandai file yang perlu diunggah.

use std::fs::{DirEntry, Metadata};
use std::path::{Path, PathBuf};

use crate::db::{BackupFolder, DbError, KnownFile, LocalFile, VaultDb};
use crate::staging::is_temp_name;
use crate::storage::modified_ns;

/// Jarak antara dua pemeriksaan otomatis.
pub const SCAN_INTERVAL_SECS: u64 = 15 * 60;

/// File yang tidak berubah selama ini dianggap selesai ditulis.
const QUIET_SECS: i64 = 60 * 60;

/// Batas laju unggah ulang satu file yang terus berubah: 1 GiB kira-kira tiap 9 jam,
/// sedangkan file di bawah 28 MiB bisa ikut setiap pemeriksaan.
const REUPLOAD_BYTES_PER_SEC: u64 = 32 * 1024;
const MAX_REUPLOAD_GAP_SECS: u64 = 24 * 60 * 60;

/// Banyaknya file yang dicatat sekaligus, supaya database tidak lama terkunci.
const MARK_BATCH: usize = 2000;

/// Alasan sebuah folder tidak bisa dicadangkan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupRejection {
    NotAFolder,
    /// Sudah tercakup folder lain yang dicadangkan, atau sebaliknya.
    Overlaps,
    /// Data NusaDisk sendiri.
    OwnData,
}

/// Nama folder komputer ini di dalam `Backup`, supaya dua komputer tidak bercampur.
pub fn device_name() -> String {
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
    };
    name.map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "PC".to_owned())
}

/// Memeriksa apakah `path` boleh ditambahkan ke samping folder yang sudah ada.
pub fn check_new_folder(
    path: &Path,
    existing: &[BackupFolder],
    data_dir: &Path,
) -> Result<(), BackupRejection> {
    if !path.is_absolute() || !path.is_dir() || path.to_str().is_none() {
        return Err(BackupRejection::NotAFolder);
    }
    let path = comparable(path);
    if path.starts_with(comparable(data_dir)) {
        return Err(BackupRejection::OwnData);
    }
    let overlaps = existing.iter().any(|folder| {
        let other = comparable(Path::new(&folder.path));
        path.starts_with(&other) || other.starts_with(&path)
    });
    if overlaps {
        return Err(BackupRejection::Overlaps);
    }
    Ok(())
}

/// Windows tidak membedakan huruf besar dan kecil pada nama file.
fn comparable(path: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_owned()
    }
}

/// Apakah file yang berubah lagi ini sebaiknya ditunda. Tanpa ini, diska VM atau
/// database yang selalu ditulis diunggah utuh pada setiap pemeriksaan.
fn is_busy(known: &KnownFile, size: u64, modified_ns: i64, now: i64) -> bool {
    let age = |ns: i64| now - ns.div_euclid(1_000_000_000);
    let gap = (size / REUPLOAD_BYTES_PER_SEC).min(MAX_REUPLOAD_GAP_SECS) as i64;
    // Waktu di masa depan tidak pernah menunda.
    known.modified_ns != modified_ns
        && (0..gap).contains(&age(known.modified_ns))
        && (0..QUIET_SECS).contains(&age(modified_ns))
}

/// Mencari file baru atau berubah di `folder` dan menandainya untuk diunggah.
/// `data_dir` adalah data NusaDisk sendiri, yang tidak pernah dicadangkan.
pub fn scan_folder(
    db: &VaultDb,
    folder: &BackupFolder,
    data_dir: &Path,
    now: i64,
) -> Result<(), DbError> {
    let root = Path::new(&folder.path);
    let Ok(root_meta) = std::fs::metadata(root) else {
        return db.set_backup_folder_missing(&folder.id);
    };
    if std::fs::read_dir(root).is_err() {
        return db.set_backup_folder_missing(&folder.id);
    }
    let data_dir = comparable(data_dir);
    let mut known = db.known_backup_files(&folder.id)?;
    let mut changed = Vec::new();
    let mut skipped = 0;
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            skipped += 1;
            continue;
        };
        for entry in entries {
            let Ok((entry, kind)) = entry.and_then(|entry| {
                let kind = entry.file_type()?;
                Ok((entry, kind))
            }) else {
                skipped += 1;
                continue;
            };
            let path = entry.path();
            // Tautan simbolik dan junction tidak diikuti: isinya bisa berputar.
            if kind.is_dir() {
                if comparable(&path) != data_dir && same_volume(&root_meta, &entry) {
                    dirs.push(path);
                }
                continue;
            }
            if !kind.is_file() || is_ignored(&entry) {
                continue;
            }
            let (Some(name), Ok(meta)) = (path.to_str(), entry.metadata()) else {
                skipped += 1;
                continue;
            };
            let known = known.remove(name);
            let unchanged = |meta: &Metadata| {
                known.as_ref().is_some_and(|known| {
                    known.size == meta.len()
                        && known.modified_ns == modified_ns(meta).unwrap_or_default()
                })
            };
            let settled = known.as_ref().is_some_and(|known| !known.has_job);
            if settled && unchanged(&meta) {
                continue;
            }
            // Keterangan di daftar folder NTFS bisa tertinggal dari filenya sendiri.
            let Ok(meta) = std::fs::metadata(&path) else {
                skipped += 1;
                continue;
            };
            if settled && unchanged(&meta) {
                continue;
            }
            if is_online_only(&meta) {
                skipped += 1;
                continue;
            }
            let (size, modified_ns) = (meta.len(), modified_ns(&meta).unwrap_or_default());
            if known.is_some_and(|known| is_busy(&known, size, modified_ns, now)) {
                continue;
            }
            changed.push(LocalFile {
                path: name.to_owned(),
                size,
                modified_ns,
            });
            if changed.len() >= MARK_BATCH {
                db.mark_backup_files(&folder.id, &changed)?;
                changed.clear();
            }
        }
    }
    db.mark_backup_files(&folder.id, &changed)?;
    let gone: Vec<String> = known
        .into_iter()
        .filter(|(_, file)| !file.settled)
        .map(|(path, _)| path)
        .collect();
    db.finish_backup_scan(&folder.id, &gone, skipped, now)
}

/// File sementara dan catatan milik sistem operasi.
fn is_ignored(entry: &DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().to_lowercase();
    is_temp_name(&name) || matches!(name.as_str(), "desktop.ini" | "thumbs.db" | ".ds_store")
}

/// File OneDrive dan sejenisnya yang isinya belum ada di komputer; membacanya akan
/// mengunduh semuanya.
#[cfg(windows)]
fn is_online_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;

    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
fn is_online_only(_meta: &Metadata) -> bool {
    false
}

/// Drive NusaDisk di Linux terpasang di dalam folder pengguna; isinya tidak boleh
/// dicadangkan ke vault yang sama.
#[cfg(unix)]
fn same_volume(root: &Metadata, entry: &DirEntry) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    entry.metadata().is_ok_and(|meta| meta.dev() == root.dev())
}

#[cfg(not(unix))]
fn same_volume(_root: &Metadata, _entry: &DirEntry) -> bool {
    true
}

#[cfg(test)]
#[path = "tests/backup.rs"]
mod tests;
