//! Integrasi **System Tray Windows** (`tray-icon`) serta helper manajemen
//! visibilitas jendela HWND, peluncuran file di Windows, dan startup registry.

use std::path::Path;

use async_channel::{Receiver, unbounded};
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../../assets/brand/nusadisk-256.png");

/// Aksi yang dikirim dari ikon/menu System Tray ke shell GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ToggleMount,
    ToggleTransfers,
    Quit,
}

/// Pengontrol ikon dan menu konteks System Tray Windows.
pub struct TrayController {
    _tray: TrayIcon,
    open_item: MenuItem,
    mount_item: MenuItem,
    pause_item: MenuItem,
    _quit_item: MenuItem,
}

impl TrayController {
    /// Membuat ikon System Tray beserta menu konteks dinamis.
    pub fn new(
        open_label: &str,
        mount_label: &str,
        pause_label: &str,
        quit_label: &str,
    ) -> Option<(Self, Receiver<TrayAction>)> {
        let icon = load_tray_icon().ok()?;
        let menu = Menu::new();
        let open_item = MenuItem::new(open_label, true, None);
        let mount_item = MenuItem::new(mount_label, true, None);
        let pause_item = MenuItem::new(pause_label, true, None);
        let quit_item = MenuItem::new(quit_label, true, None);

        let _ = menu.append(&open_item);
        let _ = menu.append(&mount_item);
        let _ = menu.append(&pause_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        let (tx, rx) = unbounded::<TrayAction>();

        let open_id = open_item.id().clone();
        let mount_id = mount_item.id().clone();
        let pause_id = pause_item.id().clone();
        let quit_id = quit_item.id().clone();

        let menu_tx = tx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = if event.id == open_id {
                Some(TrayAction::ShowWindow)
            } else if event.id == mount_id {
                Some(TrayAction::ToggleMount)
            } else if event.id == pause_id {
                Some(TrayAction::ToggleTransfers)
            } else if event.id == quit_id {
                Some(TrayAction::Quit)
            } else {
                None
            };
            if let Some(act) = action {
                let _ = menu_tx.try_send(act);
            }
        }));

        let click_tx = tx;
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                let _ = click_tx.try_send(TrayAction::ShowWindow);
            }
            _ => {}
        }));

        let tray = match TrayIconBuilder::new()
            .with_tooltip("NusaDisk — Virtual Disk Terenkripsi")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
        {
            Ok(t) => t,
            Err(err) => {
                warn!(?err, "failed to create Windows system tray icon");
                return None;
            }
        };

        info!("Windows system tray icon initialized");
        Some((
            Self {
                _tray: tray,
                open_item,
                mount_item,
                pause_item,
                _quit_item: quit_item,
            },
            rx,
        ))
    }

    pub fn update_labels(&self, open_label: &str, mount_label: &str, pause_label: &str) {
        self.open_item.set_text(open_label);
        self.mount_item.set_text(mount_label);
        self.pause_item.set_text(pause_label);
    }
}

fn load_tray_icon() -> Result<Icon, String> {
    let decoded = image::load_from_memory(TRAY_ICON_PNG).map_err(|e| e.to_string())?;
    let resized = decoded
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let (w, h) = resized.dimensions();
    Icon::from_rgba(resized.into_raw(), w, h).map_err(|e| e.to_string())
}

/// Mengambil HWND native dari `gpui_kit::Window` di Windows.
#[cfg(target_os = "windows")]
pub fn extract_hwnd(window: &gpui_kit::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn extract_hwnd(_window: &gpui_kit::Window) -> Option<isize> {
    None
}

/// Menyembunyikan jendela ke System Tray tanpa menutup proses.
///
/// Mengembalikan `true` apabila jendela sedang dalam keadaan *maximized*
/// sebelum disembunyikan agar dapat dipulihkan dengan ukuran semula.
#[cfg(target_os = "windows")]
pub fn hide_window_hwnd(hwnd: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsZoomed, SW_HIDE, ShowWindowAsync};
    let raw = hwnd as *mut core::ffi::c_void;
    unsafe {
        let was_maximized = IsZoomed(raw) != 0;
        // Gunakan `ShowWindowAsync` agar tidak memicu dispatch WndProc sinkron
        // saat dipanggil dari dalam callback GPUI (mis. `on_window_should_close`).
        ShowWindowAsync(raw, SW_HIDE);
        was_maximized
    }
}

#[cfg(not(target_os = "windows"))]
pub fn hide_window_hwnd(_hwnd: isize) -> bool {
    false
}

/// Menampilkan kembali jendela yang disembunyikan ke System Tray dan memfokuskannya,
/// sambil mempertahankan status *maximized* apabila sebelumnya dimaksimalkan.
///
/// **Penting**: harus dipanggil di luar borrow aktif GPUI `App` karena
/// `ShowWindow` dan `SetForegroundWindow` memicu dispatch `WndProc` sinkron
/// yang dapat menyebabkan error `RefCell already borrowed`.
#[cfg(target_os = "windows")]
pub fn show_window_hwnd(hwnd: isize, was_maximized: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsZoomed, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SetForegroundWindow, ShowWindow,
    };
    let raw = hwnd as *mut core::ffi::c_void;
    unsafe {
        if IsIconic(raw) != 0 {
            ShowWindow(raw, SW_RESTORE);
        } else if was_maximized || IsZoomed(raw) != 0 {
            ShowWindow(raw, SW_SHOWMAXIMIZED);
        } else {
            ShowWindow(raw, SW_SHOW);
        }
        SetForegroundWindow(raw);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn show_window_hwnd(_hwnd: isize, _was_maximized: bool) {}

/// Membuka folder drive (`Z:\`) atau file di aplikasi default Windows (VLC/MPV/dll.).
#[cfg(target_os = "windows")]
pub fn open_path_in_windows(path: &Path) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let target = path.to_string_lossy().into_owned();
    let _ = std::process::Command::new("explorer.exe")
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(not(target_os = "windows"))]
pub fn open_path_in_windows(_path: &Path) {}

/// Membuka URL HTTPS di browser default Windows (divalidasi skema `https://`).
#[cfg(target_os = "windows")]
pub fn open_https_url_in_browser(url: &str) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !url.starts_with("https://") {
        return;
    }
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(not(target_os = "windows"))]
pub fn open_https_url_in_browser(_url: &str) {}

/// Menulis atau menghapus entri auto-start `NusaDisk` di `HKCU\...\Run`.
#[cfg(target_os = "windows")]
pub fn apply_launch_at_startup(enabled: bool) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    };

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = wide_null("NusaDisk");
    let mut hkey: HKEY = std::ptr::null_mut();
    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_status != 0 {
        return Err(format!("RegOpenKeyExW failed: {open_status}"));
    }

    let result = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let data = wide_null(&format!("\"{}\"", exe.display()));
        let byte_len = (data.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                byte_len,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("RegSetValueExW failed: {status}"))
        }
    } else {
        let status = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
        if status == 0 || status == 2 {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed: {status}"))
        }
    };

    unsafe {
        RegCloseKey(hkey);
    }
    result
}

#[cfg(not(target_os = "windows"))]
pub fn apply_launch_at_startup(_enabled: bool) -> Result<(), String> {
    Ok(())
}
