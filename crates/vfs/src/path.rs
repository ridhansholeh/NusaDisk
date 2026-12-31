//! Resolusi path virtual 100% lokal dari database SQLite (nol panggilan jaringan).

use std::path::MAIN_SEPARATOR_STR;

use nusadisk_core::db::{NodeKind, VaultDb};
pub use nusadisk_core::names::{
    VirtualEntry, display_name, resolve_directory_entries, sanitize_windows_name,
};

use crate::VfsError;

/// Selisih detik antara Unix epoch (1970-01-01) dan Windows FILETIME epoch (1601-01-01).
const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

/// Hasil resolusi path virtual Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedNode {
    Root,
    Entry(VirtualEntry),
}

/// Nama yang dibuat sistem operasi di setiap drive; tidak boleh masuk vault.
const OS_JUNK_NAMES: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    "desktop.ini",
    "Thumbs.db",
    ".DS_Store",
    "Autorun.inf",
];

pub fn is_os_junk(name: &str) -> bool {
    OS_JUNK_NAMES
        .iter()
        .any(|junk| name.eq_ignore_ascii_case(junk))
        // Tempat sampah manajer file Linux; NusaDisk punya Sampah sendiri.
        || (cfg!(target_os = "linux") && (name == ".Trash" || name.starts_with(".Trash-")))
}

/// Memisahkan path virtual menjadi folder induk dan nama terakhirnya.
/// `None` untuk root.
pub fn split_parent(win_path: &str) -> Option<(&str, &str)> {
    let trimmed = win_path.trim_end_matches('\\');
    let (parent, name) = trimmed.rsplit_once('\\').unwrap_or(("", trimmed));
    (!name.is_empty()).then_some((parent, name))
}

/// Menyelesaikan path Windows virtual (misal `\Foto\2026\pantai.jpg`) secara
/// 100% lokal dari database SQLite.
pub fn resolve_virtual_path(
    db: &VaultDb,
    win_path: &str,
) -> Result<Option<ResolvedNode>, VfsError> {
    let trimmed = win_path.trim_matches(|c| c == '\\' || c == '/');
    if trimmed.is_empty() {
        return Ok(Some(ResolvedNode::Root));
    }

    let components: Vec<&str> = trimmed
        .split(['\\', '/'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    if components.is_empty() {
        return Ok(Some(ResolvedNode::Root));
    }

    let mut current_parent: Option<String> = None;
    let mut last_entry: Option<VirtualEntry> = None;

    for (idx, comp) in components.iter().enumerate() {
        let children = db
            .list_children(current_parent.as_deref())
            .map_err(|err| VfsError::Io(err.to_string()))?;
        let entries = resolve_directory_entries(children);
        let Some(matched) = entries
            .into_iter()
            .find(|e| e.virtual_name.to_lowercase() == comp.to_lowercase())
        else {
            return Ok(None);
        };

        let is_last = idx + 1 == components.len();
        if !is_last && matched.node.kind != NodeKind::Folder {
            return Ok(None);
        }
        current_parent = Some(matched.node.id.clone());
        last_entry = Some(matched);
    }

    Ok(last_entry.map(ResolvedNode::Entry))
}

/// Membangun path relatif di drive (misal `Foto\2026\pantai.jpg`) dari `node_id`
/// untuk aksi UI *Buka di Drive*.
pub fn build_virtual_path_for_node(
    db: &VaultDb,
    node_id: &str,
) -> Result<Option<String>, VfsError> {
    let ancestors = db
        .list_ancestors(node_id)
        .map_err(|err| VfsError::Io(err.to_string()))?;
    if ancestors.is_empty() {
        return Ok(None);
    }

    let mut segments = Vec::with_capacity(ancestors.len());
    for node in ancestors {
        let siblings = db
            .list_children(node.parent_id.as_deref())
            .map_err(|err| VfsError::Io(err.to_string()))?;
        let entries = resolve_directory_entries(siblings);
        let virtual_name = entries
            .into_iter()
            .find(|e| e.node.id == node.id)
            .map(|e| e.virtual_name)
            .unwrap_or_else(|| display_name(&node.name));
        segments.push(virtual_name);
    }
    Ok(Some(segments.join(MAIN_SEPARATOR_STR)))
}

/// Mengonversi Unix epoch detik ke Windows FILETIME (interval 100ns sejak 1601).
pub fn unix_to_win_filetime(unix_secs: i64) -> u64 {
    let secs = unix_secs.saturating_add(WINDOWS_EPOCH_DIFF_SECS).max(0) as u64;
    secs.saturating_mul(10_000_000)
}

/// Kebalikan [`unix_to_win_filetime`]; `0` berarti "tidak berubah" di Windows.
pub fn win_filetime_to_unix(filetime: u64) -> Option<i64> {
    let secs = i64::try_from(filetime / 10_000_000).ok()?;
    (filetime != 0).then_some(secs - WINDOWS_EPOCH_DIFF_SECS)
}

/// Menghasilkan `index_number` 64-bit stabil untuk sebuah node (root = `1`).
pub fn node_index_number(node_id: Option<&str>) -> u64 {
    let Some(id) = node_id else {
        return 1;
    };
    let hash = blake3::hash(id.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(bytes).max(2)
}

#[cfg(test)]
#[path = "tests/path.rs"]
mod tests;
