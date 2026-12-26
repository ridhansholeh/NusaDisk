use super::*;

#[test]
fn desktop_entry_escapes_the_program_path() {
    let entry = desktop_entry(Path::new("/opt/Nusa Disk/a\"b$c%d.AppImage"));
    let lines: Vec<&str> = entry.lines().collect();
    assert_eq!(lines[0], "[Desktop Entry]");
    for line in [
        "Type=Application",
        "Name=NusaDisk",
        r#"Exec="/opt/Nusa Disk/a\\"b\\$c%%d.AppImage""#,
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
