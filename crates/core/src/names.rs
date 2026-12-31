//! Nama item vault yang aman dipakai sebagai nama file di komputer ini, untuk
//! drive virtual dan unduhan.

use std::collections::{HashMap, HashSet};

use crate::db::NodeRecord;

/// Nama perangkat DOS tercadang di Windows (tidak boleh dipakai sebagai nama file/folder).
const RESERVED_DOS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Entri direktori virtual dengan nama yang sudah aman & unik.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualEntry {
    pub node: NodeRecord,
    pub virtual_name: String,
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

/// Nama yang ditampilkan di drive. Linux hanya melarang `/` dan karakter nol.
pub fn display_name(raw: &str) -> String {
    if !cfg!(target_os = "linux") {
        return sanitize_windows_name(raw);
    }
    match raw {
        "" | "." | ".." => "_".to_owned(),
        raw => raw.replace(['/', '\0'], "_"),
    }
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
    // Di Linux, nama asli tidak boleh tampil pada item lain: `a/b` mengalah pada
    // `a_b`. Di Windows urutan lamanya dipertahankan.
    let keeps_name =
        |node: &NodeRecord| cfg!(target_os = "linux") && display_name(&node.name) == node.name;
    let kept: HashSet<String> = children
        .iter()
        .filter(|node| keeps_name(node))
        .map(|node| node.name.to_lowercase())
        .collect();
    // Urutkan stabil berdasarkan ID agar suffix "(2)" selalu deterministik.
    children.sort_by_cached_key(|node| {
        let changed = !keeps_name(node);
        (changed, node.name.to_lowercase(), node.id.clone())
    });

    let mut used_lower: HashMap<String, usize> = HashMap::new();
    let mut entries = Vec::with_capacity(children.len());

    for node in children {
        let base = display_name(&node.name);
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
                if !used_lower.contains_key(&candidate_lower) && !kept.contains(&candidate_lower) {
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
