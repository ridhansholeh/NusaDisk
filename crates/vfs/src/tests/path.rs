use nusadisk_core::db::NodeRecord;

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

fn make(id: &str, name: &str) -> NodeRecord {
    NodeRecord {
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
    }
}

/// Nama tampil tiap item, menurut urutan `names`.
#[cfg(target_os = "linux")]
fn shown(names: &[&str]) -> Vec<String> {
    let nodes = names.iter().map(|name| make(name, name)).collect();
    let entries = resolve_directory_entries(nodes);
    let of = |name| entries.iter().find(|entry| entry.node.name == name);
    names
        .iter()
        .map(|name| of(*name).unwrap().virtual_name.clone())
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_changed_name_never_takes_the_name_of_another_item() {
    assert_eq!(shown(&["a/b", "a_b"]), ["a_b (2)", "a_b"]);
    assert_eq!(
        shown(&["a/b.txt", "a_b (2).txt", "a_b.txt"]),
        ["a_b (3).txt", "a_b (2).txt", "a_b.txt"]
    );
    assert_eq!(shown(&["É", "é", "é (2)"]), ["É", "é (3)", "é (2)"]);
    assert_eq!(shown(&["a/b", "c"]), ["a_b", "c"]);
}

#[test]
fn disambiguates_case_insensitive_collisions_deterministically() {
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
    // Nama aslinya hanya diganti di Windows.
    let shown = if cfg!(windows) {
        "Foto_2026"
    } else {
        "Foto:2026"
    };
    let found = resolve_virtual_path(&db, &format!(r"\{}\LIBURAN.JPG", shown.to_lowercase()))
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
        resolve_virtual_path(&db, &format!(r"\{shown}\missing.jpg"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        build_virtual_path_for_node(&db, &file.id)
            .unwrap()
            .as_deref(),
        Some([shown, "liburan.jpg"].join(MAIN_SEPARATOR_STR).as_str())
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

#[cfg(target_os = "linux")]
#[test]
fn linux_names_are_shown_as_they_are() {
    for name in ["foto:2026?.jpg", "CON", "akhir. ", r"a\b"] {
        assert_eq!(display_name(name), name);
    }
    assert_eq!(display_name("a/b\0c"), "a_b_c");
    assert_eq!([".", "..", ""].map(display_name), ["_", "_", "_"]);
}

#[test]
fn file_manager_trash_folders_are_junk_on_linux() {
    let linux = cfg!(target_os = "linux");
    assert_eq!(is_os_junk(".Trash"), linux);
    assert_eq!(is_os_junk(".Trash-1000"), linux);
    assert!(!is_os_junk(".Trashcan") && !is_os_junk("Trash"));
}
