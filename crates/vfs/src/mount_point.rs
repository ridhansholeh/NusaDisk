//! Folder tempat drive dipasang di Linux: dibuat bila belum ada, dan sisa drive
//! NusaDisk yang prosesnya sudah mati dilepas dulu.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::VfsError;

const FUSERMOUNT: &str = "fusermount3";

/// Menyiapkan folder kosong di `path`. Isi folder dan pemasangan milik program
/// lain tidak pernah disentuh.
pub(crate) fn prepare(path: &Path) -> Result<(), VfsError> {
    let path = &real_path(path).map_err(io_error)?;
    let mounts = fs::read("/proc/self/mountinfo").map_err(io_error)?;
    if is_ours(&String::from_utf8_lossy(&mounts), path) {
        // Bukan `metadata`: jawabannya masih disimpan kernel sebentar.
        match fs::read_dir(path) {
            Err(err) if err.kind() == io::ErrorKind::NotConnected => release_dead_mount(path)?,
            _ => return Err(VfsError::MountPointBusy(path.clone())),
        }
    }
    let kind = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return fs::create_dir(path).map_err(io_error);
        }
        Err(err) => return Err(io_error(err)),
    };
    if !kind.is_dir() || fs::read_dir(path).map_err(io_error)?.next().is_some() {
        return Err(VfsError::MountPointNotEmpty(path.clone()));
    }
    Ok(())
}

/// Kernel mencatat path tanpa symlink, sedangkan folder rumah bisa berada di
/// baliknya (`/home` ke `/var/home`). Bagian terakhir dibiarkan apa adanya.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(parent.canonicalize()?.join(name)),
        _ => Ok(path.to_owned()),
    }
}

/// `true` bila yang terpasang paling akhir tepat di `path` adalah drive NusaDisk.
fn is_ours(mountinfo: &str, path: &Path) -> bool {
    let kind = mountinfo.lines().rev().find_map(|line| {
        let (mount, source) = line.split_once(" - ")?;
        let point = unescape(mount.split(' ').nth(4)?);
        (Path::new(&point) == path).then(|| source.split(' ').next())?
    });
    kind == Some("fuse.nusadisk")
}

/// Kernel menulis spasi, tab, baris baru, dan `\` sebagai oktal.
fn unescape(point: &str) -> String {
    [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ]
    .iter()
    .fold(point.to_owned(), |point, (from, to)| {
        point.replace(from, to)
    })
}

fn release_dead_mount(path: &Path) -> Result<(), VfsError> {
    let output = Command::new(FUSERMOUNT)
        .args(["-u", "-z", "--"])
        .arg(path)
        .output()
        .map_err(io_error)?;
    if output.status.success() {
        return Ok(());
    }
    Err(io_error(String::from_utf8_lossy(&output.stderr).trim()))
}

/// Paket `fuse3` terpasang.
pub(crate) fn fusermount_available() -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join(FUSERMOUNT).is_file())
    })
}

fn io_error(err: impl ToString) -> VfsError {
    VfsError::Io(err.to_string())
}

#[cfg(test)]
#[path = "tests/mount_point.rs"]
mod tests;
