use super::drop_zone::filter_dropped_paths;
use super::*;
use std::path::Path;

#[test]
fn formats_blake3_digest_as_lowercase_64_hex() {
    let mut bytes = [0u8; 32];
    bytes[0] = 0xab;
    bytes[31] = 0x0f;
    let hex = blake3_hex(&bytes);
    assert_eq!(hex.len(), 64);
    assert!(hex.starts_with("ab"));
    assert!(hex.ends_with("0f"));
}

#[test]
fn summarizes_visible_folders_files_and_bytes() {
    let node = |kind, size_bytes| NodeRecord {
        id: String::new(),
        parent_id: None,
        name: String::new(),
        kind,
        size_bytes,
        mime_type: None,
        blake3_hash: None,
        created_at: 0,
        modified_at: 0,
        deleted_at: None,
    };
    assert_eq!(summarize_visible_nodes(&[]), (0, 0, 0));
    let nodes = [
        node(NodeKind::Folder, 0),
        node(NodeKind::File, 100),
        node(NodeKind::File, 25),
    ];
    assert_eq!(summarize_visible_nodes(&nodes), (1, 2, 125));
}

#[test]
fn dropped_paths_from_own_drive_or_missing_are_filtered() {
    let dir = std::env::temp_dir();
    let file = dir.join(format!("nusadisk-drop-filter-{}.txt", std::process::id()));
    std::fs::write(&file, b"x").unwrap();

    // Campuran file + folder dari drive lain lolos; path yang tidak ada dibuang.
    let missing = dir.join("nusadisk-tidak-ada-sama-sekali");
    let other_drive = Path::new(if cfg!(windows) { r"?:\" } else { "/tidak-ada" });
    let mixed = filter_dropped_paths(&[file.clone(), dir.clone(), missing], Some(other_drive));
    assert_eq!(mixed.valid_paths, vec![file.clone(), dir.clone()]);
    assert_eq!(mixed.rejected_self_drive_count, 0);

    #[cfg(windows)]
    {
        let own: Vec<PathBuf> = [r"Z:\a.txt", "z:/a.txt", r"\\?\Z:\a.txt", r"Z:\"]
            .iter()
            .map(PathBuf::from)
            .collect();
        for root in [r"Z:\", r"z:\"] {
            let filtered = filter_dropped_paths(&own, Some(Path::new(root)));
            assert_eq!(filtered.valid_paths, Vec::<PathBuf>::new());
            assert_eq!(filtered.rejected_self_drive_count, own.len());
        }
    }
    // Folder tetangga dengan awalan nama yang sama bukan bagian dari drive.
    #[cfg(target_os = "linux")]
    {
        let root = Path::new("/home/u/NusaDisk");
        let own = [
            "/home/u/NusaDisk",
            "/home/u/NusaDisk/a",
            "/home/u/NusaDisk2/a",
        ];
        let filtered = filter_dropped_paths(&own.map(PathBuf::from), Some(root));
        assert_eq!(filtered.rejected_self_drive_count, 2);
    }

    assert_eq!(filter_dropped_paths(&[], None).valid_paths.len(), 0);
    std::fs::remove_file(file).unwrap();
}

fn test_node(id: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: id.to_owned(),
        parent_id: None,
        name: id.to_owned(),
        kind,
        size_bytes: 1,
        mime_type: None,
        blake3_hash: None,
        created_at: 0,
        modified_at: 0,
        deleted_at: None,
    }
}

/// Item di dalam folder aktif milik `test_panel`.
fn child_node(id: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        parent_id: Some("aktif".to_owned()),
        ..test_node(id, kind)
    }
}

type SentCommands = Rc<std::cell::RefCell<Vec<EngineCommand>>>;

/// Panel online dalam window headless: folder aktif berisi `sub` dan `berkas`.
fn test_panel(
    cx: &mut gpui_kit::TestAppContext,
) -> (
    Entity<ExplorerPanel>,
    SentCommands,
    &mut gpui_kit::VisualTestContext,
) {
    let sent = SentCommands::default();
    let sink = sent.clone();
    let send: CommandSink = Rc::new(move |cmd| sink.borrow_mut().push(cmd));
    cx.update(gpui_kit::init);
    let mut panel = None;
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| ExplorerPanel::new(send, window, cx));
        panel = Some(view.clone());
        gpui_kit::component::Root::new(view, window, cx)
    });
    let panel = panel.unwrap();
    panel.update(cx, |p, cx| {
        p.set_telegram_connected(true, cx);
        p.on_explorer_snapshot(
            Some("aktif".to_owned()),
            vec![test_node("aktif", NodeKind::Folder)],
            vec![
                child_node("sub", NodeKind::Folder),
                child_node("berkas", NodeKind::File),
            ],
            Vec::new(),
            cx,
        );
    });
    cx.run_until_parked();
    sent.borrow_mut().clear();
    (panel, sent, cx)
}

/// Menarik `from` ke `to`, lalu mengembalikan setiap `MoveNodes` yang terkirim.
fn drag(
    cx: &mut gpui_kit::VisualTestContext,
    sent: &SentCommands,
    from: &'static str,
    to: &'static str,
) -> Vec<(String, Option<String>)> {
    use gpui_kit::point;

    let start = cx.debug_bounds(from).expect(from).center();
    let end = cx.debug_bounds(to).expect(to).center();
    let (left, none) = (MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(start, None, none);
    cx.simulate_mouse_down(start, left, none);
    cx.simulate_mouse_move(start + point(px(8.0), px(0.0)), left, none);
    cx.simulate_mouse_move(end, left, none);
    cx.simulate_mouse_up(end, left, none);
    // Drag bukan klik: tidak membuka folder maupun dialog detail.
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    sent.borrow_mut().drain(..).map(expect_move).collect()
}

fn expect_move(cmd: EngineCommand) -> (String, Option<String>) {
    match cmd {
        EngineCommand::MoveNodes {
            node_ids,
            target_parent_id,
        } => (node_ids.join(","), target_parent_id),
        other => panic!("perintah tak terduga: {other:?}"),
    }
}

#[gpui_kit::test]
fn dragging_an_item_moves_it_once_into_the_folder_under_the_cursor(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (panel, sent, cx) = test_panel(cx);
    let drag = |cx: &mut gpui_kit::VisualTestContext, from, to| drag(cx, &sent, from, to);
    let moved = |id: &str, to: Option<&str>| vec![(id.to_owned(), to.map(str::to_owned))];

    for mode in [ViewMode::Table, ViewMode::Gallery] {
        panel.update(cx, |p, cx| {
            p.view_mode = mode;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            drag(cx, "drag-berkas", "drop-sub"),
            moved("berkas", Some("sub"))
        );
        assert_eq!(drag(cx, "drag-sub", "drop-root"), moved("sub", None));
        // Folder asal, diri sendiri, file, dan area kosong bukan tujuan.
        assert_eq!(drag(cx, "drag-berkas", "drop-aktif"), vec![]);
        assert_eq!(drag(cx, "drag-sub", "drag-sub"), vec![]);
        assert_eq!(drag(cx, "drag-sub", "drag-berkas"), vec![]);
        assert_eq!(drag(cx, "drag-berkas", "explorer-panel"), vec![]);
    }

    // Klik biasa tetap berfungsi.
    let berkas = cx.debug_bounds("drag-berkas").unwrap().center();
    cx.simulate_click(berkas, Default::default());
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
}

#[test]
fn range_selection_follows_the_visible_order_in_both_directions() {
    let nodes = ["a", "b", "c", "d"].map(|id| test_node(id, NodeKind::File));
    let range = |anchor, clicked| {
        nodes_between(&nodes, anchor, clicked)
            .iter()
            .map(|n| n.id.as_str())
            .collect::<String>()
    };
    assert_eq!(range(Some("b"), "d"), "bcd");
    assert_eq!(range(Some("c"), "a"), "abc");
    assert_eq!(range(Some("b"), "b"), "b");
    // Tanpa jangkar, atau jangkarnya sudah tidak tampil.
    assert_eq!(range(None, "c"), "c");
    assert_eq!(range(Some("hilang"), "c"), "c");
    assert_eq!(range(Some("a"), "hilang"), "");
}

#[gpui_kit::test]
fn search_placeholder_follows_the_locale_and_keeps_typed_text(cx: &mut gpui_kit::TestAppContext) {
    use nusadisk_shared::{Locale, set_locale, t};

    let (panel, _sent, cx) = test_panel(cx);
    let search = panel.read_with(cx, |p, _| p.search_input.clone());
    cx.update(|window, cx| {
        search.update(cx, |input, cx| input.set_value("laporan", window, cx));
    });

    for locale in [Locale::En, Locale::Id] {
        cx.update(|_, cx| set_locale(locale, cx));
        search.read_with(cx, |input, _| {
            let expected = t(locale, TextKey::ExplorerSearchPlaceholder);
            assert_eq!(input.presentation().placeholder().as_ref(), expected);
            assert_eq!(input.value().as_ref(), "laporan");
        });
    }
}

fn focus_search(panel: &Entity<ExplorerPanel>, window: &mut Window, cx: &mut gpui_kit::App) {
    let search = panel.read(cx).search_input.clone();
    search.update(cx, |input, cx| input.focus(window, cx));
}

#[gpui_kit::test]
fn several_items_can_be_selected_and_moved_together(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{Modifiers, VisualTestContext};

    let (panel, sent, cx) = test_panel(cx);
    let show = |cx: &mut VisualTestContext, ids: &[&str]| {
        let nodes = ids
            .iter()
            .map(|&id| match id {
                "sub" => child_node(id, NodeKind::Folder),
                _ => child_node(id, NodeKind::File),
            })
            .collect();
        panel.update(cx, |p, cx| {
            let crumbs = vec![test_node("aktif", NodeKind::Folder)];
            p.on_explorer_snapshot(Some("aktif".to_owned()), crumbs, nodes, Vec::new(), cx);
        });
        cx.run_until_parked();
    };
    let click = |cx: &mut VisualTestContext, selector: &'static str, modifiers| {
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_mouse_move(position, None, modifiers);
        cx.simulate_click(position, modifiers);
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    };
    let hover = |cx: &mut VisualTestContext, selector: &'static str| {
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_mouse_move(position, None, Modifiers::default());
        cx.run_until_parked();
    };
    let selected = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |p, _| {
            let ids = p.selected_nodes().into_iter().map(|n| n.id);
            ids.collect::<Vec<_>>().join(",")
        })
    };
    let none = Modifiers::default();
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let shift = Modifiers::shift();
    let to = |id: &str| Some(id.to_owned());

    for mode in [ViewMode::Table, ViewMode::Gallery] {
        panel.update(cx, |p, _| p.view_mode = mode);
        show(cx, &["sub", "f1", "f2", "f3"]);

        // Ctrl+Klik, Shift+Klik, dan gabungannya.
        click(cx, "drag-f1", ctrl);
        assert_eq!(selected(cx), "f1");
        click(cx, "drag-f3", shift);
        assert_eq!(selected(cx), "f1,f2,f3");
        click(cx, "drag-f2", ctrl);
        assert_eq!(selected(cx), "f1,f3");
        click(cx, "drag-sub", shift);
        assert_eq!(selected(cx), "sub,f1,f2");
        click(cx, "drag-f3", ctrl | shift);
        assert_eq!(selected(cx), "sub,f1,f2,f3");

        // Keyboard dan kotak centang.
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), "");
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(selected(cx), "sub,f1,f2,f3");
        click(cx, "pick-all", none);
        assert_eq!(selected(cx), "");
        // Di Galeri, kotak centang baru muncul saat kursor di atas kartu.
        hover(cx, "drop-root");
        let hidden = cx.debug_bounds("pick-f1").is_none();
        assert_eq!(hidden, mode == ViewMode::Gallery);
        hover(cx, "drag-f1");
        // Mencentang memindahkan fokus dari kolom pencarian, jadi Ctrl+A
        // memilih item, bukan teks pencarian.
        cx.update(|window, cx| focus_search(&panel, window, cx));
        click(cx, "pick-f1", none);
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(selected(cx), "sub,f1,f2,f3");
        cx.simulate_keystrokes("escape");
        hover(cx, "drag-f1");
        click(cx, "pick-f1", none);
        click(cx, "pick-f3", none);
        assert_eq!(selected(cx), "f1,f3");
        click(cx, "pick-all", none);
        assert_eq!(selected(cx), "sub,f1,f2,f3");
        click(cx, "pick-f2", none);
        click(cx, "pick-sub", none);
        assert_eq!(selected(cx), "f1,f3");
        assert!(sent.borrow().is_empty());

        // Item terpilih membawa seluruh pilihan; item lain hanya dirinya.
        assert_eq!(
            drag(cx, &sent, "drag-f3", "drop-sub"),
            [("f1,f3".to_owned(), to("sub"))]
        );
        assert_eq!(
            drag(cx, &sent, "drag-f2", "drop-root"),
            [("f2".to_owned(), None)]
        );
        // Folder yang ikut terpilih bukan tujuan yang sah.
        click(cx, "pick-sub", none);
        assert_eq!(drag(cx, &sent, "drag-f1", "drop-sub"), []);

        // Pilihan bertahan saat gagal, dan dibersihkan setelah berhasil.
        panel.update(cx, |p, cx| p.on_move_failed(true, String::new(), cx));
        assert_eq!(selected(cx), "sub,f1,f3");
        panel.update(cx, |p, cx| p.on_nodes_moved(Vec::new(), cx));
        assert_eq!(selected(cx), "");
    }

    // Item yang hilang dari tampilan tidak ikut dipindahkan diam-diam.
    cx.simulate_keystrokes("ctrl-a");
    show(cx, &["sub", "f2"]);
    show(cx, &["sub", "f1", "f2"]);
    assert_eq!(selected(cx), "sub,f2");

    // Tombol di bar memindahkan seluruh pilihan lewat dialog yang sama.
    let bulk = cx.debug_bounds("bulk-move").unwrap().center();
    cx.simulate_click(bulk, none);
    cx.run_until_parked();
    assert!(matches!(
        sent.borrow_mut().drain(..).collect::<Vec<_>>()[..],
        [EngineCommand::ListAllFolders]
    ));
    panel.update(cx, |p, cx| p.on_all_folders_listed(Vec::new(), cx));
    for selector in ["move-target-root", "move-confirm"] {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_click(position, none);
    }
    let moves: Vec<_> = sent.borrow_mut().drain(..).map(expect_move).collect();
    assert_eq!(moves, [("sub,f2".to_owned(), None)]);

    // Begitu juga tombol hapus, setelah konfirmasi.
    settle(cx);
    let bulk = cx.debug_bounds("bulk-delete").unwrap().center();
    cx.simulate_click(bulk, none);
    settle(cx);
    assert!(sent.borrow().is_empty());
    let confirm = cx.debug_bounds("delete-confirm").unwrap().center();
    cx.simulate_click(confirm, none);
    settle(cx);
    assert!(matches!(
        &sent.borrow_mut().drain(..).collect::<Vec<_>>()[..],
        [EngineCommand::DeleteNodes { node_ids }] if node_ids.join(",") == "sub,f2"
    ));

    // Pindah folder, ganti kategori, dan pencarian membersihkan pilihan.
    let resets: [fn(&mut ExplorerPanel, &mut Context<ExplorerPanel>); 2] = [
        |p, cx| p.navigate_to(None, cx),
        |p, cx| p.set_filter(ExplorerFilter::Videos, cx),
    ];
    for reset in resets {
        panel.update(cx, |p, cx| p.select_all(cx));
        assert_eq!(selected(cx), "sub,f1,f2");
        panel.update(cx, reset);
        assert_eq!(selected(cx), "");
    }
    panel.update(cx, |p, cx| p.select_all(cx));
    cx.update(|window, cx| focus_search(&panel, window, cx));
    assert_eq!(selected(cx), "sub,f1,f2");
    cx.simulate_input("x");
    cx.run_until_parked();
    assert_eq!(selected(cx), "");
}

/// Menunggu animasi dialog, unduhan, dan dekode selesai.
fn settle(cx: &mut gpui_kit::VisualTestContext) {
    for _ in 0..2 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        // Dialog yang menutup baru dilepas saat frame berikutnya digambar.
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn click(cx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
    let position = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_click(position, Default::default());
    settle(cx);
}

fn has_dialog(cx: &mut gpui_kit::VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// Mengisi panel dengan file `(nama, ukuran)` dan pembaca file tiruan yang
/// mencatat setiap permintaan; file yang tidak ada di `contents` gagal dibaca.
fn show_files(
    panel: &Entity<ExplorerPanel>,
    cx: &mut gpui_kit::VisualTestContext,
    files: &[(&str, u64)],
    contents: HashMap<&'static str, Vec<u8>>,
) -> Rc<std::cell::RefCell<Vec<String>>> {
    let reads = Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = reads.clone();
    let mime = |name: &str| match name.rsplit_once('.')?.1 {
        "mp4" | "mkv" => Some("video/mp4".to_owned()),
        "mp3" => Some("audio/mpeg".to_owned()),
        _ => None,
    };
    let nodes = files.iter().map(|&(name, size_bytes)| NodeRecord {
        size_bytes,
        mime_type: mime(name),
        ..child_node(name, NodeKind::File)
    });
    let nodes = nodes.collect();
    panel.update(cx, |p, cx| {
        p.set_read_file_handler(Rc::new(move |id, limit| {
            let result = match contents.get(id.as_str()) {
                Some(bytes) if bytes.len() as u64 <= limit => Ok(bytes.clone().into()),
                _ => Err("koneksi putus".to_owned()),
            };
            log.borrow_mut().push(id);
            Box::pin(async move { result })
        }));
        let crumbs = vec![test_node("aktif", NodeKind::Folder)];
        p.on_explorer_snapshot(Some("aktif".to_owned()), crumbs, nodes, Vec::new(), cx);
    });
    cx.run_until_parked();
    reads
}

#[gpui_kit::test]
fn clicking_an_image_opens_the_viewer_and_arrows_walk_the_images(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (panel, _sent, cx) = test_panel(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(30, 20)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let reads = show_files(
        &panel,
        cx,
        &[("a.png", 9), ("b.txt", 9), ("c.png", 9), ("d.png", 9)],
        HashMap::from([
            ("a.png", png.clone()),
            ("b.txt", b"halo".to_vec()),
            ("c.png", png),
        ]),
    );
    let viewer = |cx: &mut gpui_kit::VisualTestContext| {
        panel.read_with(cx, |p, _| p.viewer.as_ref().and_then(|v| v.upgrade()))
    };
    let info = |cx: &mut gpui_kit::VisualTestContext| {
        let viewer = viewer(cx).unwrap();
        viewer.read_with(cx, |v, _| format!("{}: {}", v.node.name, v.info_text()))
    };

    for mode in [ViewMode::Table, ViewMode::Gallery] {
        panel.update(cx, |p, cx| {
            p.view_mode = mode;
            cx.notify();
        });
        cx.run_until_parked();

        click(cx, "drag-a.png");
        assert_eq!(info(cx), "a.png: 30 × 20 · 9 B");
        cx.simulate_keystrokes("left");
        settle(cx);
        assert_eq!(info(cx), "a.png: 30 × 20 · 9 B");
        // Teks di antaranya dilewati; perbesaran kembali ke semula.
        click(cx, "viewer-zoom-actual");
        click(cx, "viewer-zoom-in");
        assert_eq!(info(cx), "a.png: 30 × 20 · 9 B · 125%");
        cx.simulate_keystrokes("right");
        settle(cx);
        assert_eq!(info(cx), "c.png: 30 × 20 · 9 B");
        click(cx, "viewer-zoom-in");
        click(cx, "viewer-rotate");
        assert_eq!(info(cx), "c.png: 20 × 30 · 9 B");
        // Yang gagal dibaca tetap bisa ditinggalkan.
        click(cx, "viewer-next");
        assert_eq!(info(cx), "d.png: 9 B");
        click(cx, "viewer-prev");
        assert_eq!(info(cx), "c.png: 30 × 20 · 9 B");
        assert_eq!(
            reads.borrow_mut().drain(..).collect::<Vec<_>>(),
            ["a.png", "c.png", "d.png", "c.png"]
        );

        // Detail bertumpuk di atas penampil; Esc menutup satu per satu.
        click(cx, "viewer-details");
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(has_dialog(cx) && viewer(cx).is_some());
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
        assert!(viewer(cx).is_none(), "isi file masih tertahan di RAM");
    }
}

#[gpui_kit::test]
fn zooming_keeps_the_picture_centred_and_the_toolbar_still(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(3000, 4000)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let contents = HashMap::from([("a.png", png.into_inner())]);
    show_files(&panel, cx, &[("a.png", 9)], contents);
    click(cx, "drag-a.png");

    let bounds = |cx: &mut gpui_kit::VisualTestContext, id| cx.debug_bounds(id).unwrap();
    let (stage, button) = (bounds(cx, "viewer-stage"), bounds(cx, "viewer-zoom-in"));
    let mut previous = px(0.0);
    for step in 0..9 {
        let image = bounds(cx, "viewer-image");
        let drift = image.center() - stage.center();
        assert!(
            drift.x.abs() < px(1.5) && drift.y.abs() < px(1.5),
            "langkah {step}: bergeser {drift:?}"
        );
        assert!(image.size.height > previous, "langkah {step}");
        assert_eq!(bounds(cx, "viewer-zoom-in"), button, "langkah {step}");
        previous = image.size.height;
        click(cx, "viewer-zoom-in");
    }
}

#[gpui_kit::test]
fn pdf_pages_turn_jump_zoom_and_rotate(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    // Tiap halaman dikenali dari bentuknya: tegak, mendatar, persegi.
    let pages = ["100 200", "200 100", "150 150"].map(|size| format!("/MediaBox [0 0 {size}]"));
    let pdf = pdf::tests::sample_pdf(&pages.each_ref().map(|page| (page.as_str(), "")));
    let contents = HashMap::from([("a.pdf", pdf), ("rusak.pdf", b"bukan pdf".to_vec())]);
    show_files(
        &panel,
        cx,
        &[
            ("a.pdf", 9),
            ("rusak.pdf", 9),
            ("besar.pdf", 100 * 1024 * 1024 + 1),
        ],
        contents,
    );
    click(cx, "drag-a.pdf");
    settle(cx);

    let size = |cx: &mut gpui_kit::VisualTestContext| {
        let size = cx.debug_bounds("viewer-image").expect("halaman").size;
        (f32::from(size.width), f32::from(size.height))
    };
    let ratio = |cx: &mut gpui_kit::VisualTestContext| {
        let (width, height) = size(cx);
        (width / height * 100.0).round() / 100.0
    };
    // Halaman memenuhi layar tanpa melebihinya.
    let stage = cx.debug_bounds("viewer-stage").unwrap().size;
    assert!((size(cx).1 - f32::from(stage.height)).abs() < 1.5);
    assert_eq!(ratio(cx), 0.5);

    for (key, expected) in [
        ("left", 0.5),
        ("right", 2.0),
        ("pagedown", 1.0),
        ("right", 1.0),
        ("pageup", 2.0),
    ] {
        cx.simulate_keystrokes(key);
        settle(cx);
        assert_eq!(ratio(cx), expected, "{key}");
    }
    click(cx, "viewer-next");
    assert_eq!(ratio(cx), 1.0);
    click(cx, "viewer-prev");

    // Lompat halaman; angka berlebih ke halaman terakhir, bukan angka diabaikan.
    for (typed, expected) in [("1", 0.5), ("99", 1.0), ("x", 1.0), ("0", 0.5), ("2", 2.0)] {
        click(cx, "viewer-page");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(typed);
        cx.simulate_keystrokes("enter");
        settle(cx);
        assert_eq!(ratio(cx), expected, "{typed}");
    }
    // Setelah Enter panah kembali membalik halaman.
    cx.simulate_keystrokes("left");
    settle(cx);
    assert_eq!(ratio(cx), 0.5);

    // 100% berarti 96 piksel per inci, dan putaran menukar sisinya.
    let close = |(w, h): (f32, f32), expected: (f32, f32)| {
        (w - expected.0).abs() < 1.0 && (h - expected.1).abs() < 1.0
    };
    click(cx, "viewer-zoom-actual");
    assert!(close(size(cx), (133.3, 266.7)), "{:?}", size(cx));
    click(cx, "viewer-zoom-in");
    assert!(close(size(cx), (166.7, 333.3)), "{:?}", size(cx));
    click(cx, "viewer-rotate");
    assert_eq!(ratio(cx), 2.0);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!has_dialog(cx));
    assert!(panel.read_with(cx, |p, _| p.viewer.as_ref().unwrap().upgrade().is_none()));

    for name in ["drag-rusak.pdf", "drag-besar.pdf"] {
        click(cx, name);
        assert!(cx.debug_bounds("file-viewer").is_some(), "{name}");
        assert!(cx.debug_bounds("viewer-stage").is_none(), "{name}");
        cx.simulate_keystrokes("escape");
        settle(cx);
    }
}

#[gpui_kit::test]
fn text_is_copied_in_full_and_other_files_are_never_downloaded(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    const MIB: u64 = 1024 * 1024;
    let text = "baris satu\nbaris dua — é\n";
    let reads = show_files(
        &panel,
        cx,
        &[
            ("a.md", 9),
            ("besar.log", 4 * MIB + 1),
            ("besar.png", 50 * MIB + 1),
            ("film.mp4", 9),
            ("arsip.zip", 9),
        ],
        HashMap::from([("a.md", text.as_bytes().to_vec())]),
    );

    click(cx, "drag-a.md");
    click(cx, "viewer-copy");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied.as_deref(), Some(text));
    // Mengetik tidak mengubah isi, dan Esc tetap menutup.
    cx.simulate_input("x");
    click(cx, "viewer-copy");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied.as_deref(), Some(text));
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!has_dialog(cx));
    assert_eq!(reads.borrow_mut().drain(..).collect::<Vec<_>>(), ["a.md"]);

    for name in [
        "drag-besar.log",
        "drag-besar.png",
        "drag-film.mp4",
        "drag-arsip.zip",
    ] {
        click(cx, name);
        assert!(cx.debug_bounds("file-viewer").is_some(), "{name}");
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx), "{name}");
    }
    assert!(reads.borrow().is_empty());

    // Mengunci vault menutup penampil dan membuang isinya.
    click(cx, "drag-a.md");
    cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
    settle(cx);
    assert!(!has_dialog(cx));
    assert!(panel.read_with(cx, |p, _| p.viewer.is_none()));
}

#[gpui_kit::test]
fn media_is_opened_once_and_released_when_the_viewer_closes(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    show_files(
        &panel,
        cx,
        &[("film.mp4", 9), ("lagu.mp3", 9), ("rusak.mkv", 9)],
        HashMap::new(),
    );
    let opened = Rc::new(std::cell::RefCell::new(Vec::new()));
    let held = Rc::new(());
    let (log, guard) = (opened.clone(), held.clone());
    panel.update(cx, |p, _| {
        p.set_open_media_handler(Rc::new(move |id| {
            let guard = guard.clone();
            let result = match id.as_str() {
                "rusak.mkv" => Err("koneksi putus".to_owned()),
                // Port 9 tidak menjawab; yang diuji hanya kepemilikannya.
                _ => Ok(MediaSource {
                    url: "http://127.0.0.1:9/".to_owned(),
                    take_error: Box::new(move || {
                        let _ = &guard;
                        None
                    }),
                }),
            };
            log.borrow_mut().push(id);
            Box::pin(async move { result })
        }));
    });

    for (name, lock) in [("drag-film.mp4", false), ("drag-lagu.mp3", true)] {
        click(cx, name);
        assert!(cx.debug_bounds("player-stage").is_some(), "{name}");
        assert!(cx.debug_bounds("player-toggle").is_some(), "{name}");
        // Tombol tetap aman ditekan dalam keadaan apa pun.
        cx.simulate_keystrokes("space right left");
        click(cx, "player-mute");
        if lock {
            cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
            assert_eq!(Rc::strong_count(&held), 2, "langsung ditutup saat dikunci");
        } else {
            cx.simulate_keystrokes("escape");
        }
        settle(cx);
        assert!(!has_dialog(cx), "{name}");
        assert_eq!(Rc::strong_count(&held), 2, "{name} masih terbuka");
    }

    click(cx, "drag-rusak.mkv");
    assert!(cx.debug_bounds("player-error").is_some());
    assert_eq!(*opened.borrow(), ["film.mp4", "lagu.mp3", "rusak.mkv"]);
}

#[gpui_kit::test]
fn video_fills_the_screen_until_escape_or_lock(cx: &mut gpui_kit::TestAppContext) {
    fn is_fullscreen(cx: &mut gpui_kit::VisualTestContext) -> bool {
        settle(cx);
        cx.update(|window, _| window.is_fullscreen())
    }
    let (panel, _sent, cx) = test_panel(cx);
    show_files(
        &panel,
        cx,
        &[("film.mp4", 9), ("lagu.mp3", 9)],
        HashMap::new(),
    );
    panel.update(cx, |p, _| {
        p.set_open_media_handler(Rc::new(|_| Box::pin(async { Err("putus".to_owned()) })));
    });

    click(cx, "drag-film.mp4");
    click(cx, "player-fullscreen");
    assert!(is_fullscreen(cx));
    let screen = cx.update(|window, _| window.viewport_size());
    let stage = cx.debug_bounds("player-stage").unwrap();
    assert_eq!((stage.origin, stage.size), (Default::default(), screen));
    // Tepi layar berada di luar dialog; mengekliknya tidak boleh menutupnya.
    cx.simulate_click(gpui_kit::point(px(3.0), px(3.0)), Default::default());
    assert!(is_fullscreen(cx));
    assert!(has_dialog(cx));

    // Esc pertama hanya keluar dari layar penuh.
    cx.simulate_keystrokes("escape");
    assert!(!is_fullscreen(cx));
    assert!(has_dialog(cx));
    assert!(cx.debug_bounds("player-stage").unwrap().size != screen);
    cx.simulate_keystrokes("f");
    assert!(is_fullscreen(cx));
    cx.simulate_keystrokes("f11");
    assert!(!is_fullscreen(cx));

    cx.simulate_keystrokes("f");
    assert!(is_fullscreen(cx));
    cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
    assert!(!is_fullscreen(cx));
    assert!(!has_dialog(cx));

    // Audio tidak punya apa pun untuk ditampilkan selayar penuh.
    click(cx, "drag-lagu.mp3");
    assert!(cx.debug_bounds("player-fullscreen").is_none());
    cx.simulate_keystrokes("f");
    assert!(!is_fullscreen(cx));
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!has_dialog(cx));
}

/// Klik kanan pada `selector`, lalu pilih item ke-`nth` lewat keyboard.
fn choose_menu(cx: &mut gpui_kit::VisualTestContext, selector: &'static str, nth: usize) {
    let position = cx.debug_bounds(selector).expect(selector).center();
    let none = Modifiers::default();
    cx.simulate_mouse_move(position, None, none);
    cx.simulate_mouse_down(position, MouseButton::Right, none);
    cx.simulate_mouse_up(position, MouseButton::Right, none);
    settle(cx);
    for _ in 0..nth {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    settle(cx);
}

#[gpui_kit::test]
fn right_click_menu_acts_on_the_clicked_item(cx: &mut gpui_kit::TestAppContext) {
    let (panel, sent, cx) = test_panel(cx);
    let opened = Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = opened.clone();
    panel.update(cx, |p, _| {
        p.set_open_in_drive_handler(Rc::new(move |id| log.borrow_mut().push(id)));
    });
    let ctrl = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let commands = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        sent.borrow_mut().drain(..).collect::<Vec<_>>()
    };

    for mode in [ViewMode::Table, ViewMode::Gallery] {
        panel.update(cx, |p, cx| {
            p.view_mode = mode;
            p.set_mounted_drive(None, cx);
            p.on_explorer_snapshot(
                Some("aktif".to_owned()),
                vec![test_node("aktif", NodeKind::Folder)],
                vec![
                    child_node("sub", NodeKind::Folder),
                    child_node("berkas", NodeKind::File),
                    child_node("lain", NodeKind::File),
                ],
                Vec::new(),
                cx,
            );
        });
        cx.run_until_parked();

        // File: Pratinjau, Unduh, Pindahkan ke…, Ganti Nama, Riwayat Versi, Detail,
        // Hapus.
        choose_menu(cx, "drag-berkas", 1);
        assert!(cx.debug_bounds("file-viewer").is_some());
        cx.simulate_keystrokes("escape");
        settle(cx);
        choose_menu(cx, "drag-berkas", 3);
        assert!(matches!(commands(cx)[..], [EngineCommand::ListAllFolders]));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));

        // Item terpilih memindahkan seluruh pilihan; item lain hanya dirinya.
        for id in ["drag-berkas", "drag-lain"] {
            let position = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(position, ctrl);
        }
        for (clicked, expected) in [("drag-lain", "berkas,lain"), ("drag-sub", "sub")] {
            choose_menu(cx, clicked, 3);
            panel.update(cx, |p, cx| p.on_all_folders_listed(Vec::new(), cx));
            settle(cx);
            click(cx, "move-target-root");
            click(cx, "move-confirm");
            let moves: Vec<_> = commands(cx)
                .into_iter()
                .filter(|c| matches!(c, EngineCommand::MoveNodes { .. }))
                .map(expect_move)
                .collect();
            assert_eq!(moves, [(expected.to_owned(), None)]);
        }

        // Hapus juga berlaku untuk seluruh pilihan.
        for (clicked, expected) in [("drag-lain", "berkas,lain"), ("drag-sub", "sub")] {
            let nth = if clicked == "drag-sub" { 6 } else { 7 };
            choose_menu(cx, clicked, nth);
            click(cx, "delete-confirm");
            assert!(matches!(
                &commands(cx)[..],
                [EngineCommand::DeleteNodes { node_ids }] if node_ids.join(",") == expected
            ));
        }

        // "Buka di Drive" hanya ada saat drive terpasang.
        assert!(opened.borrow().is_empty());
        panel.update(cx, |p, cx| {
            p.set_mounted_drive(Some(PathBuf::from(r"Z:\")), cx)
        });
        cx.run_until_parked();
        choose_menu(cx, "drag-berkas", 2);
        assert_eq!(
            opened.borrow_mut().drain(..).collect::<Vec<_>>(),
            ["berkas"]
        );

        // Folder: item pertama membukanya.
        choose_menu(cx, "drag-sub", 1);
        assert!(matches!(
            &commands(cx)[..],
            [EngineCommand::ListNodesFiltered { parent_id: Some(id), .. }] if id == "sub"
        ));
    }

    // Sampah: hanya Pulihkan dan Hapus Permanen, dan klik biasa diam saja.
    let trashed = TrashedNodeRecord {
        node: test_node("buang", NodeKind::File),
        original_path: String::new(),
        total_size_bytes: 1,
        descendant_count: 0,
    };
    panel.update(cx, |p, cx| {
        p.set_filter(ExplorerFilter::Trash, cx);
        p.on_explorer_snapshot(None, Vec::new(), Vec::new(), vec![trashed], cx);
    });
    commands(cx);
    click(cx, "trash-buang");
    assert!(!has_dialog(cx) && commands(cx).is_empty());
    choose_menu(cx, "trash-buang", 1);
    assert!(matches!(
        &commands(cx)[..],
        [EngineCommand::RestoreNode { node_id }] if node_id == "buang"
    ));
    choose_menu(cx, "trash-buang", 2);
    assert!(has_dialog(cx) && commands(cx).is_empty());
}

#[test]
fn move_targets_are_nested_and_disable_origin_and_own_subtree() {
    let folder = |id: &str, parent: Option<&str>| NodeRecord {
        parent_id: parent.map(str::to_owned),
        ..test_node(id, NodeKind::Folder)
    };
    // Urutan masukan menurut nama, seperti `list_all_folders`.
    let folders = vec![
        folder("A", None),
        folder("A1", Some("A")),
        folder("A2", Some("A1")),
        folder("B", None),
        folder("Yatim", Some("tidak-ada")),
    ];
    let summary = |moving: &[NodeRecord]| {
        move_picker::build_move_targets(folders.clone(), moving, "Vault")
            .into_iter()
            .map(|t| (t.path, t.depth, t.enabled))
            .collect::<Vec<_>>()
    };
    let row = |path: &str, depth, enabled| (path.to_owned(), depth, enabled);
    assert_eq!(
        summary(&[folder("A1", Some("A"))]),
        [
            row("Vault", 0, true),
            row("Vault / A", 1, false),
            row("Vault / A / A1", 2, false),
            row("Vault / A / A1 / A2", 3, false),
            row("Vault / B", 1, true),
        ]
    );
    // Dua item dari folder berbeda: folder asal salah satunya tetap sah.
    let (x, y) = (folder("X", None), folder("Y", Some("B")));
    assert!(summary(&[x, y]).iter().all(|(_, _, enabled)| *enabled));
}

#[gpui_kit::test]
fn move_dialog_sends_the_chosen_folder(cx: &mut gpui_kit::TestAppContext) {
    let (panel, sent, cx) = test_panel(cx);
    let taken = || sent.borrow_mut().drain(..).collect::<Vec<_>>();
    let click = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
    };
    let settle = |cx: &mut gpui_kit::VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
    };

    click(cx, "move-berkas");
    assert!(matches!(taken()[..], [EngineCommand::ListAllFolders]));
    panel.update(cx, |p, cx| {
        let sub = NodeRecord {
            parent_id: Some("aktif".to_owned()),
            ..test_node("sub", NodeKind::Folder)
        };
        p.on_all_folders_listed(vec![test_node("aktif", NodeKind::Folder), sub], cx);
    });
    settle(cx);

    // Kolom pencarian langsung terfokus dan mencocokkan path, bukan hanya nama.
    assert!(cx.debug_bounds("move-target-root").is_some());
    cx.simulate_input("AKT");
    settle(cx);
    assert!(cx.debug_bounds("move-target-root").is_none());

    // Belum memilih, lalu memilih folder asal: tombol tidak melakukan apa pun.
    click(cx, "move-confirm");
    click(cx, "move-target-aktif");
    click(cx, "move-confirm");
    assert!(sent.borrow().is_empty());

    // Mengubah pencarian membatalkan pilihan.
    click(cx, "move-target-sub");
    click(cx, "move-search");
    cx.simulate_input("I");
    settle(cx);
    click(cx, "move-confirm");
    assert!(sent.borrow().is_empty());

    click(cx, "move-target-sub");
    click(cx, "move-confirm");
    settle(cx);
    match &sent.borrow()[..] {
        [
            EngineCommand::MoveNodes {
                node_ids,
                target_parent_id,
            },
        ] => {
            assert_eq!(node_ids, &["berkas"]);
            assert_eq!(target_parent_id.as_deref(), Some("sub"));
        }
        other => panic!("perintah tak terduga: {other:?}"),
    }
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
}

/// Mengirim event drop file sungguhan lewat window headless dan memastikan
/// setiap drop menghasilkan tepat satu (atau nol) `EnqueueUploads`.
#[gpui_kit::test]
fn file_drop_enqueues_once_into_the_target_under_the_cursor(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::FileDropEvent;

    let (panel, sent, cx) = test_panel(cx);
    let file = std::env::temp_dir();
    let drop_on = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
        let position = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths([file.clone()].into_iter().collect()),
        });
        cx.simulate_event(FileDropEvent::Pending { position });
        let hovered = panel.read_with(cx, |p, _| {
            p.drop_target.as_ref().and_then(|t| t.parent_id.clone())
        });
        cx.simulate_event(FileDropEvent::Submit { position });
        assert!(panel.read_with(cx, |p, _| p.drop_target.is_none()));
        let mut sent = sent.borrow_mut();
        let uploads = sent.drain(..).filter_map(|cmd| match cmd {
            EngineCommand::EnqueueUploads { parent_id, .. } => Some(parent_id),
            _ => None,
        });
        (hovered, uploads.collect::<Vec<_>>())
    };
    let id = |s: &str| Some(s.to_owned());

    for mode in [ViewMode::Table, ViewMode::Gallery] {
        panel.update(cx, |p, cx| {
            p.view_mode = mode;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(drop_on(cx, "drop-sub"), (id("sub"), vec![id("sub")]));
        assert_eq!(
            drop_on(cx, "explorer-panel"),
            (id("aktif"), vec![id("aktif")])
        );
        assert_eq!(drop_on(cx, "drop-aktif"), (id("aktif"), vec![id("aktif")]));
        assert_eq!(drop_on(cx, "drop-root"), (None, vec![None]));
    }

    // Drag yang keluar jendela tidak meninggalkan overlay.
    let position = cx.debug_bounds("explorer-panel").unwrap().center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths::default(),
    });
    assert!(panel.read_with(cx, |p, _| p.drop_target.is_some()));
    cx.simulate_event(FileDropEvent::Exited);
    assert!(panel.read_with(cx, |p, _| p.drop_target.is_none()));

    // Drive virtual sendiri: ditolak dengan peringatan.
    let own_drive = std::env::temp_dir().ancestors().last().map(PathBuf::from);
    panel.update(cx, |p, cx| p.set_mounted_drive(own_drive, cx));
    assert_eq!(drop_on(cx, "drop-sub").1, Vec::new());
    assert!(panel.read_with(cx, |p, _| p.self_drive_warning));
    panel.update(cx, |p, cx| p.set_mounted_drive(None, cx));
    assert_eq!(drop_on(cx, "drop-sub").1, vec![id("sub")]);
    assert!(!panel.read_with(cx, |p, _| p.self_drive_warning));

    // Offline dan Sampah: tidak ada yang diantrekan.
    panel.update(cx, |p, cx| p.set_telegram_connected(false, cx));
    cx.run_until_parked();
    assert_eq!(drop_on(cx, "drop-sub").1, Vec::new());
    panel.update(cx, |p, cx| {
        p.set_telegram_connected(true, cx);
        p.set_filter(ExplorerFilter::Trash, cx);
    });
    cx.run_until_parked();
    assert_eq!(drop_on(cx, "explorer-panel").1, Vec::new());
}

#[gpui_kit::test]
fn the_smallest_window_fits_dates_names_and_bulk_actions(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    // Lebar panel saat jendela 900 px (ukuran terkecil) dan sidebar terbuka.
    cx.simulate_resize(gpui_kit::size(px(664.0), px(600.0)));
    cx.run_until_parked();
    let header = cx.debug_bounds("col-modified").expect("judul kolom");
    let name = cx.debug_bounds("drag-berkas").expect("nama");
    let dates = ["modified-sub", "modified-berkas"].map(|id| cx.debug_bounds(id).expect(id));
    for date in dates {
        assert_eq!((date.left(), date.right()), (header.left(), header.right()));
    }
    assert!(header.left() - name.left() >= px(140.0));

    panel.update(cx, |p, cx| p.select_all(cx));
    for locale in [nusadisk_shared::Locale::Id, nusadisk_shared::Locale::En] {
        cx.update(|window, cx| {
            nusadisk_shared::set_locale(locale, cx);
            window.refresh();
        });
        cx.run_until_parked();
        let count = cx.debug_bounds("bulk-count").expect("jumlah terpilih");
        assert!(count.size.width >= px(100.0), "{locale:?}: {count:?}");
        let last = cx.debug_bounds("bulk-clear").expect("batal pilih");
        assert!(last.right() <= px(664.0), "{locale:?}: {last:?}");
    }
}

#[gpui_kit::test]
fn an_old_version_is_restored_from_the_menu(cx: &mut gpui_kit::TestAppContext) {
    let (panel, sent, cx) = test_panel(cx);
    choose_menu(cx, "drag-berkas", 5);
    assert!(matches!(
        &sent.borrow_mut().drain(..).collect::<Vec<_>>()[..],
        [EngineCommand::ListVersions { node_id }] if node_id == "berkas"
    ));
    let answer = |node_id: &str, cx: &mut gpui_kit::VisualTestContext| {
        let versions = vec![test_node("lama", NodeKind::File)];
        panel.update(cx, |p, cx| p.on_versions_listed(node_id, versions, cx));
        settle(cx);
    };
    // Jawaban untuk file lain diabaikan.
    answer("lain", cx);
    assert!(cx.debug_bounds("restore-lama").is_none());
    answer("berkas", cx);
    click(cx, "restore-lama");
    assert!(!has_dialog(cx));
    assert!(matches!(
        &sent.borrow_mut().drain(..).collect::<Vec<_>>()[..],
        [EngineCommand::RestoreVersion { node_id, version_id }]
            if node_id == "berkas" && version_id == "lama"
    ));
}

#[gpui_kit::test]
fn items_are_sorted_by_column_and_grouped_by_month(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    let file = |id: &str, size_bytes, modified_at| NodeRecord {
        size_bytes,
        modified_at,
        ..child_node(id, NodeKind::File)
    };
    // Tengah bulan, jadi zona waktu tidak menggeser bulannya.
    let (nov, dec) = (1_794_700_000, 1_797_300_000);
    let nodes = vec![
        child_node("sub", NodeKind::Folder),
        child_node("Arsip", NodeKind::Folder),
        file("b.txt", 30, dec),
        file("A.png", 10, nov),
        file("c.jpg", 20, dec + 60),
    ];
    let crumbs = vec![test_node("aktif", NodeKind::Folder)];
    panel.update(cx, |p, cx| {
        p.on_explorer_snapshot(Some("aktif".to_owned()), crumbs, nodes, Vec::new(), cx);
    });
    settle(cx);
    let order = |cx: &mut gpui_kit::VisualTestContext| {
        panel.read_with(cx, |p, _| {
            let names = p.nodes.iter().map(|n| n.name.as_str());
            names.collect::<Vec<_>>().join(" ")
        })
    };

    assert_eq!(order(cx), "Arsip sub A.png b.txt c.jpg");
    for (header, expected) in [
        ("sort-Name", "sub Arsip c.jpg b.txt A.png"),
        ("sort-Size", "Arsip sub b.txt c.jpg A.png"),
        ("sort-Size", "Arsip sub A.png c.jpg b.txt"),
        ("sort-Type", "Arsip sub c.jpg A.png b.txt"),
        ("sort-Modified", "Arsip sub c.jpg b.txt A.png"),
        ("sort-Name", "Arsip sub A.png b.txt c.jpg"),
    ] {
        click(cx, header);
        assert_eq!(order(cx), expected, "{header}");
    }

    // Galeri punya urutannya sendiri: terbaru lebih dulu, dibagi per bulan.
    panel.update(cx, |p, cx| p.set_view_mode(ViewMode::Gallery, cx));
    settle(cx);
    assert_eq!(order(cx), "Arsip sub c.jpg b.txt A.png");
    let tops = [
        "drag-Arsip",
        "month-Desember 2026",
        "drag-b.txt",
        "month-November 2026",
        "drag-A.png",
    ]
    .map(|id| cx.debug_bounds(id).expect(id).top());
    assert!(tops.is_sorted_by(|a, b| a < b), "{tops:?}");
    click(cx, "sort-Name");
    assert_eq!(order(cx), "Arsip sub A.png b.txt c.jpg");
    assert!(cx.debug_bounds("month-Desember 2026").is_none());

    panel.update(cx, |p, cx| p.set_view_mode(ViewMode::Table, cx));
    click(cx, "sort-Size");
    panel.update(cx, |p, cx| p.set_view_mode(ViewMode::Gallery, cx));
    assert_eq!(order(cx), "Arsip sub A.png b.txt c.jpg");
}

#[gpui_kit::test]
fn a_failed_action_is_shown_until_leaving_the_folder(cx: &mut gpui_kit::TestAppContext) {
    let (panel, _sent, cx) = test_panel(cx);
    assert!(cx.debug_bounds("notice").is_none());
    panel.update(cx, |p, cx| p.on_error("akses ditolak".to_owned(), cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("notice").is_some());
    panel.update(cx, |p, cx| p.navigate_to(None, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("notice").is_none());
}

#[test]
fn explorer_filters_have_unique_element_ids() {
    let ids: std::collections::HashSet<&str> =
        ExplorerFilter::ALL.iter().map(|f| f.element_id()).collect();
    assert_eq!(ids.len(), ExplorerFilter::ALL.len());
}

#[gpui_kit::test]
fn thumbnails_leave_memory_when_not_shown_hidden_or_locked(cx: &mut gpui_kit::TestAppContext) {
    let (panel, sent, cx) = test_panel(cx);
    // Isinya ditentukan huruf pertama: `b` dan `b2` adalah foto yang sama.
    let webp = |id: &str| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 4, image::Rgb([id.as_bytes()[0]; 3]))
            .write_to(&mut out, image::ImageFormat::WebP)
            .unwrap();
        out.into_inner()
    };
    let show = |cx: &mut gpui_kit::VisualTestContext, ids: &[&str]| {
        let photo = |id: &&str| NodeRecord {
            mime_type: Some("image/png".to_owned()),
            ..child_node(id, NodeKind::File)
        };
        let nodes = ids.iter().map(photo).collect();
        panel.update(cx, |p, cx| {
            p.view_mode = ViewMode::Gallery;
            p.on_explorer_snapshot(None, Vec::new(), nodes, Vec::new(), cx);
        });
        cx.run_until_parked();
    };
    let load = |cx: &mut gpui_kit::VisualTestContext, ids: &[&str]| {
        let items = ids
            .iter()
            .map(|id| ((*id).to_owned(), 4, 4, webp(id)))
            .collect();
        panel.update(cx, |p, cx| p.on_thumbnails_loaded(items, cx));
        cx.run_until_parked();
    };
    let held = |cx: &mut gpui_kit::VisualTestContext, id: &str| {
        let image = panel.read_with(cx, |p, _| p.thumbnails.get(id).cloned());
        image.expect(id)
    };
    let decoded = |cx: &mut gpui_kit::VisualTestContext, image: &Arc<Image>| {
        cx.update(|_, cx| image.is_asset_cached(cx))
    };
    let requested = || -> Vec<String> {
        let commands = sent.borrow_mut().drain(..).collect::<Vec<_>>();
        commands
            .into_iter()
            .flat_map(|cmd| match cmd {
                EngineCommand::LoadThumbnails { node_ids } => node_ids,
                other => panic!("perintah tak terduga: {other:?}"),
            })
            .collect()
    };

    show(cx, &["a", "b", "b2"]);
    assert_eq!(requested(), ["a", "b", "b2"]);
    load(cx, &["a", "b", "b2"]);
    let (a, b) = (held(cx, "a"), held(cx, "b"));
    assert!(decoded(cx, &a) && decoded(cx, &b));

    // Ganti folder: hanya yang masih tampil yang disimpan, juga bila terlambat datang.
    show(cx, &["b"]);
    assert!(!decoded(cx, &a) && decoded(cx, &b));
    load(cx, &["a", "b"]);
    assert_eq!(panel.read_with(cx, |p, _| p.thumbnails.len()), 1);
    assert!(Arc::ptr_eq(&held(cx, "b"), &b));
    assert!(requested().is_empty());

    // Di tray: tidak ada yang disimpan atau diminta sampai jendelanya dibuka lagi.
    panel.update(cx, |p, cx| p.pause_thumbnails(cx));
    cx.run_until_parked();
    assert!(!decoded(cx, &b));
    show(cx, &["b", "c"]);
    load(cx, &["b", "c"]);
    assert!(panel.read_with(cx, |p, _| p.thumbnails.is_empty()));
    assert!(requested().is_empty());
    panel.update(cx, |p, _| p.resume_thumbnails());
    assert_eq!(requested(), ["b", "c"]);

    load(cx, &["b"]);
    let b = held(cx, "b");
    assert!(decoded(cx, &b));
    cx.update(|window, cx| panel.update(cx, |p, cx| p.on_vault_locked(window, cx)));
    cx.run_until_parked();
    assert!(!decoded(cx, &b));
    assert!(panel.read_with(cx, |p, _| p.thumbnails.is_empty()));
}
