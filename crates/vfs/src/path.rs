//! Sanitasi nama Windows, disambiguasi tabrakan *case-insensitive*, dan resolusi
//! path virtual 100% lokal dari database SQLite (nol panggilan jaringan).

use std::collections::HashMap;

use nusadisk_core::db::{NodeKind, NodeRecord, VaultDb};

use crate::VfsError;

/// Selisih detik antara Unix epoch (1970-01-01) dan Windows FILETIME epoch (1601-01-01).
const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

/// Nama perangkat DOS tercadang di Windows (tidak boleh dipakai sebagai nama file/folder).
const RESERVED_DOS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Entri direktori virtual dengan nama yang sudah aman & unik di Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualEntry {
    pub node: NodeRecord,
    pub virtual_name: String,
}

/// Hasil resolusi path virtual Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedNode {
    Root,
    Entry(VirtualEntry),
}

/// Mengubah nama node dari SQLite agar aman terhadap aturan nama file Windows.
pub fn sanitize_windows_name(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (ch as u32) < 0x20
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    // Windows melarang titik atau spasi di akhir nama.
    while cleaned.ends_with(['.', ' ']) {
        cleaned.pop();
    }

    if cleaned.is_empty() {
        return "_".to_owned();
    }

    // Cek nama perangkat tercadang DOS (baik "CON" maupun "CON.txt").
    let stem = cleaned.split('.').next().unwrap_or(&cleaned);
    if RESERVED_DOS_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        cleaned.insert(0, '_');
    }

    cleaned
}

/// Nama yang dibuat Windows sendiri di setiap drive; tidak boleh masuk vault.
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
}

/// Memisahkan path virtual menjadi folder induk dan nama terakhirnya.
/// `None` untuk root.
pub fn split_parent(win_path: &str) -> Option<(&str, &str)> {
    let trimmed = win_path.trim_end_matches('\\');
    let (parent, name) = trimmed.rsplit_once('\\').unwrap_or(("", trimmed));
    (!name.is_empty()).then_some((parent, name))
}

/// Memecah nama file menjadi `(stem, extension_with_dot)` untuk disambiguasi tabrakan.
fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

/// Menetapkan nama virtual yang aman dan unik secara *case-insensitive* pada
/// satu daftar children direktori.
pub fn resolve_directory_entries(mut children: Vec<NodeRecord>) -> Vec<VirtualEntry> {
    // Urutkan stabil berdasarkan ID agar suffix "(2)" selalu deterministik.
    children.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });

    let mut used_lower: HashMap<String, usize> = HashMap::new();
    let mut entries = Vec::with_capacity(children.len());

    for node in children {
        let base = sanitize_windows_name(&node.name);
        let base_lower = base.to_lowercase();
        let virtual_name = if !used_lower.contains_key(&base_lower) {
            used_lower.insert(base_lower, 1);
            base
        } else {
            let (stem, ext) = split_stem_ext(&base);
            let mut counter = *used_lower.get(&base_lower).unwrap_or(&1) + 1;
            loop {
                let candidate = format!("{stem} ({counter}){ext}");
                let candidate_lower = candidate.to_lowercase();
                if !used_lower.contains_key(&candidate_lower) {
                    used_lower.insert(base_lower, counter);
                    used_lower.insert(candidate_lower, 1);
                    break candidate;
                }
                counter += 1;
            }
        };

        entries.push(VirtualEntry { node, virtual_name });
    }

    entries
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

/// Membangun path relatif Windows (misal `Foto\2026\pantai.jpg`) dari `node_id`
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
            .unwrap_or_else(|| sanitize_windows_name(&node.name));
        segments.push(virtual_name);
    }
    Ok(Some(segments.join("\\")))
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
mod tests {
    use super::*;

    #[test]
    fn sanitizes_forbidden_windows_chars_and_reserved_names() {
        assert_eq!(
            sanitize_windows_name("a<b>c:d\"e/f\\g|h?i*"),
            "a_b_c_d_e_f_g_h_i_"
        );
        assert_eq!(sanitize_windows_name("trailing. . "), "trailing");
        assert_eq!(sanitize_windows_name("CON"), "_CON");
        assert_eq!(sanitize_windows_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_windows_name("lpt1.tar.gz"), "_lpt1.tar.gz");
        assert_eq!(sanitize_windows_name("..."), "_");
        assert_eq!(sanitize_windows_name("normal-file.mkv"), "normal-file.mkv");
    }

    #[test]
    fn disambiguates_case_insensitive_collisions_deterministically() {
        let make = |id: &str, name: &str| NodeRecord {
            id: id.to_owned(),
            parent_id: None,
            name: name.to_owned(),
            kind: NodeKind::File,
            size_bytes: 10,
            mime_type: None,
            blake3_hash: None,
            created_at: 1,
            modified_at: 1,
            deleted_at: None,
        };
        let entries = resolve_directory_entries(vec![
            make("id-2", "Photo.jpg"),
            make("id-1", "photo.jpg"),
            make("id-3", "PHOTO.jpg"),
        ]);
        let names: Vec<&str> = entries.iter().map(|e| e.virtual_name.as_str()).collect();
        assert_eq!(names, vec!["photo.jpg", "Photo (2).jpg", "PHOTO (3).jpg"]);
    }

    #[test]
    fn resolves_and_builds_virtual_paths_from_sqlite() {
        let db = VaultDb::open_in_memory().expect("open memory db");
        let foto = db.create_folder(None, "Foto:2026", 100).unwrap();
        let file = db
            .create_file_node(
                Some(&foto.id),
                "liburan.jpg",
                4096,
                Some("image/jpeg"),
                &[1u8; 32],
                101,
            )
            .unwrap();

        assert!(matches!(
            resolve_virtual_path(&db, "\\").unwrap(),
            Some(ResolvedNode::Root)
        ));
        let found = resolve_virtual_path(&db, r"\foto_2026\LIBURAN.JPG")
            .unwrap()
            .expect("should resolve case-insensitively");
        match found {
            ResolvedNode::Entry(entry) => {
                assert_eq!(entry.node.id, file.id);
                assert_eq!(entry.virtual_name, "liburan.jpg");
            }
            ResolvedNode::Root => panic!("expected file entry"),
        }
        assert!(
            resolve_virtual_path(&db, r"\Foto_2026\missing.jpg")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            build_virtual_path_for_node(&db, &file.id)
                .unwrap()
                .as_deref(),
            Some(r"Foto_2026\liburan.jpg")
        );
        let time = unix_to_win_filetime(1_700_000_000);
        assert_eq!(win_filetime_to_unix(time), Some(1_700_000_000));
        assert_eq!(win_filetime_to_unix(0), None);

        // Huruf besar/kecil juga diabaikan di luar ASCII, seperti di Windows.
        db.create_folder(None, "Élan", 100).unwrap();
        assert!(resolve_virtual_path(&db, r"\éLAN").unwrap().is_some());
    }

    #[test]
    fn splits_paths_and_spots_names_windows_creates_itself() {
        assert_eq!(split_parent(r"\Foto\2026"), Some((r"\Foto", "2026")));
        assert_eq!(split_parent(r"\Foto"), Some(("", "Foto")));
        assert_eq!(split_parent(r"\"), None);
        assert!(is_os_junk("$Recycle.Bin") && is_os_junk("thumbs.db"));
        assert!(!is_os_junk("Foto"));
    }
}
