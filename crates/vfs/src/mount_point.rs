//! Folder tempat drive dipasang di Linux: dibuat bila belum ada, dan sisa drive
//! NusaDisk yang prosesnya sudah mati dilepas dulu.

use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use tracing::warn;

use crate::VfsError;

const FUSERMOUNT: &str = "fusermount3";

/// Jenis pemasangan drive ini, dari subtipe yang dipakai `fuse_fs`.
const FS_TYPE: &str = "fuse.nusadisk";

/// Folder di balik drive, bisa ditulis hanya selama nilai ini hidup. Sesudahnya
/// terkunci: file yang disimpan ke sana saat drive tidak terpasang ditolak, bukan
/// tersimpan tanpa enkripsi.
pub(crate) struct Folder(File);

impl Folder {
    fn open(path: &Path) -> io::Result<Self> {
        let folder = Self(File::open(path)?);
        // `fusermount3` hanya mau memasang di folder yang bisa ditulis.
        folder.0.set_permissions(Permissions::from_mode(0o700))?;
        Ok(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Lewat handle, karena path-nya sudah tertutup drive.
        if let Err(err) = self.0.set_permissions(Permissions::from_mode(0o500)) {
            warn!(?err, "the folder behind the drive could not be locked");
        }
    }
}

/// Menyiapkan folder kosong di `path`. Isi folder dan pemasangan milik program
/// lain tidak pernah disentuh.
pub(crate) fn prepare(path: &Path) -> Result<Folder, VfsError> {
    let path = &real_path(path).map_err(io_error)?;
    if is_ours(&mountinfo().map_err(io_error)?, path) {
        // Bukan `metadata`: jawabannya masih disimpan kernel sebentar.
        match fs::read_dir(path) {
            Err(err) if err.kind() == io::ErrorKind::NotConnected => release_dead_mount(path)?,
            _ => return Err(VfsError::MountPointBusy(path.clone())),
        }
    }
    // Drive di atas pemasangan program lain akan menutupi isinya.
    if mounts_at(&mountinfo().map_err(io_error)?, path)
        .next()
        .is_some()
    {
        return Err(VfsError::MountPointBusy(path.clone()));
    }
    let kind = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(io_error)?;
            return Folder::open(path).map_err(io_error);
        }
        Err(err) => return Err(io_error(err)),
    };
    if !kind.is_dir() || fs::read_dir(path).map_err(io_error)?.next().is_some() {
        return Err(VfsError::MountPointNotEmpty(path.clone()));
    }
    Folder::open(path).map_err(io_error)
}

fn mountinfo() -> io::Result<String> {
    let mounts = fs::read("/proc/self/mountinfo")?;
    Ok(String::from_utf8_lossy(&mounts).into_owned())
}

/// Drive NusaDisk terpasang di `path`, walaupun tertutup pemasangan lain.
pub(crate) fn is_attached(path: &Path) -> io::Result<bool> {
    let path = real_path(path)?;
    Ok(mounts_at(&mountinfo()?, &path).any(|kind| kind == FS_TYPE))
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
    mounts_at(mountinfo, path).last() == Some(FS_TYPE)
}

/// Jenis setiap pemasangan tepat di `path`, dari yang paling lama.
fn mounts_at<'m>(mountinfo: &'m str, path: &Path) -> impl Iterator<Item = &'m str> {
    mountinfo.lines().filter_map(move |line| {
        let (mount, source) = line.split_once(" - ")?;
        let point = unescape(mount.split(' ').nth(4)?);
        (Path::new(&point) == path).then(|| source.split(' ').next())?
    })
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
