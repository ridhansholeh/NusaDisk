use super::*;

#[test]
fn desktop_entry_escapes_the_program_path() {
    let entry = desktop_entry(Path::new("/opt/Nusa Disk/a\"b$c%d.AppImage"));
    let lines: Vec<&str> = entry.lines().collect();
    assert_eq!(lines[0], "[Desktop Entry]");
    for line in [
        "Type=Application",
        "Name=NusaDisk",
        r#"Exec=env "/opt/Nusa Disk/a\\"b\\$c%%d.AppImage""#,
        "Icon=io.github.ridhansholeh.NusaDisk",
        "StartupWMClass=io.github.ridhansholeh.NusaDisk",
    ] {
        assert!(lines.contains(&line), "{line} is missing from\n{entry}");
    }
    assert!(desktop_entry(Path::new(r"/a\b`c")).contains(r#"Exec="/a\\\\b\\`c""#));
}

#[test]
fn launch_at_startup_writes_and_removes_its_entry() {
    let config = std::env::temp_dir().join(format!("nusadisk-autostart-{}", std::process::id()));
    let entry = config.join("autostart/io.github.ridhansholeh.NusaDisk.desktop");

    set_autostart(&config, false).expect("nothing to remove");
    set_autostart(&config, true).unwrap();
    assert!(
        std::fs::read_to_string(&entry)
            .unwrap()
            .contains("Exec=\"/")
    );
    set_autostart(&config, false).unwrap();
    assert!(!entry.exists());

    std::fs::remove_dir_all(&config).unwrap();
}

#[test]
fn app_menu_entry_comes_with_its_icon() {
    let data = std::env::temp_dir().join(format!("nusadisk-menu-{}", std::process::id()));

    install_menu_entry(&data).unwrap();
    assert!(
        data.join("applications/io.github.ridhansholeh.NusaDisk.desktop")
            .is_file()
    );
    let icon = data.join("icons/hicolor/256x256/apps/io.github.ridhansholeh.NusaDisk.png");
    assert_eq!(std::fs::read(icon).unwrap(), ICON_PNG);

    std::fs::remove_dir_all(&data).unwrap();
}

/// AppImage berganti nama di tiap versi; pilihan pengguna di berkasnya tidak boleh hilang.
#[test]
fn an_entry_follows_the_renamed_program() {
    let dir = std::env::temp_dir().join(format!("nusadisk-refresh-{}", std::process::id()));
    let entry = dir.join("nusadisk.desktop");
    let old = Path::new("/apps/NusaDisk-v0.2.0-linux-x64.AppImage");
    let new = Path::new("/apps/NusaDisk-v0.3.0-linux-x64.AppImage");

    assert!(point_entry_to(&entry, new).is_err(), "nothing to refresh");
    assert!(!entry.exists());

    let hidden = desktop_entry(old) + "Hidden=true\n";
    write_file(&entry, hidden.as_bytes()).unwrap();
    point_entry_to(&entry, new).unwrap();
    let expected = desktop_entry(new) + "Hidden=true\n";
    assert_eq!(fs::read_to_string(&entry).unwrap(), expected);

    let with_arguments = expected.replace(".AppImage\"", ".AppImage\" --flag");
    fs::write(&entry, &with_arguments).unwrap();
    point_entry_to(&entry, new).unwrap();
    assert_eq!(fs::read_to_string(&entry).unwrap(), with_arguments);

    fs::remove_dir_all(&dir).unwrap();
}

/// Tombol tutup hanya boleh menyembunyikan jendela selama ikon tray terlihat.
#[test]
fn the_tray_follows_the_panel() {
    use ksni::Tray as _;

    let available = Arc::new(AtomicBool::new(true));
    let tray = Tray {
        actions: unbounded().0,
        available: Arc::clone(&available),
        icon: tray_icon().unwrap(),
        open_label: String::new(),
        mount_label: String::new(),
        pause_label: String::new(),
        quit_label: String::new(),
    };
    assert!(
        tray.tray_unavailable(ksni::Error::NoWatcher),
        "keeps waiting"
    );
    assert!(!available.load(Ordering::Acquire));
    tray.tray_available();
    assert!(available.load(Ordering::Acquire));
}

#[test]
fn child_processes_do_not_inherit_open_files() {
    use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};

    let file = fs::File::open("/dev/null").unwrap();
    fcntl_setfd(&file, FdFlags::empty()).unwrap();
    keep_open_files_from_children();
    assert_eq!(fcntl_getfd(&file).unwrap(), FdFlags::CLOEXEC);
}
