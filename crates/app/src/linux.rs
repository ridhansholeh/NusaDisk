//! Padanan Linux untuk `tray.rs`: tray, jendela, membuka file, dan mulai otomatis.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::{fs, io};

use async_channel::{Receiver, Sender, unbounded};
use ksni::blocking::TrayMethods as _;
use ksni::menu::StandardItem;
use nusadisk_core::updater::appimage_path;
use nusadisk_core::vault::xdg_home;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tracing::{info, warn};

use crate::shell::TrayAction;

/// Sama dengan nama berkas `.desktop`, supaya desktop mengenali jendelanya.
pub const APP_ID: &str = "io.github.ridhansholeh.NusaDisk";

const ICON_PNG: &[u8] = include_bytes!("../../../assets/brand/nusadisk-256.png");
const TRAY_ICON_SIZE: u32 = 64;

/// Pengontrol ikon tray (StatusNotifierItem).
pub struct TrayController {
    handle: ksni::blocking::Handle<Tray>,
    available: Arc<AtomicBool>,
}

struct Tray {
    actions: Sender<TrayAction>,
    available: Arc<AtomicBool>,
    icon: ksni::Icon,
    open_label: String,
    mount_label: String,
    pause_label: String,
    quit_label: String,
}

impl Tray {
    fn item(&self, label: &str, action: TrayAction) -> ksni::MenuItem<Self> {
        StandardItem {
            // Garis bawah tunggal dibaca sebagai penanda tombol akses.
            label: label.replace('_', "__"),
            activate: Box::new(move |tray: &mut Self, token| tray.send(action, token)),
            ..Default::default()
        }
        .into()
    }

    fn send(&self, action: TrayAction, token: Option<String>) {
        *activation_token() = token;
        let _ = self.actions.try_send(action);
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "nusadisk".into()
    }

    fn title(&self) -> String {
        "NusaDisk".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icon.clone()]
    }

    fn activate(&mut self, _x: i32, _y: i32, token: Option<String>) {
        self.send(TrayAction::ShowWindow, token);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            self.item(&self.open_label, TrayAction::ShowWindow),
            self.item(&self.mount_label, TrayAction::ToggleMount),
            self.item(&self.pause_label, TrayAction::ToggleTransfers),
            ksni::MenuItem::Separator,
            self.item(&self.quit_label, TrayAction::Quit),
        ]
    }

    fn tray_available(&self) {
        self.available.store(true, Ordering::Release);
    }

    /// `true`: tetap berjalan, supaya ikon kembali saat panel menyediakannya lagi.
    fn tray_unavailable(&self, reason: ksni::Error) -> bool {
        warn!(%reason, "tray is not available");
        self.available.store(false, Ordering::Release);
        true
    }
}

impl TrayController {
    /// `None` bila D-Bus tidak ada.
    pub fn new(
        open_label: &str,
        mount_label: &str,
        pause_label: &str,
        quit_label: &str,
    ) -> Option<(Self, Receiver<TrayAction>)> {
        let icon = tray_icon()
            .map_err(|err| warn!(%err, "failed to decode the tray icon"))
            .ok()?;
        let (actions, receiver) = unbounded();
        let available = Arc::new(AtomicBool::new(true));
        let tray = Tray {
            actions,
            available: Arc::clone(&available),
            icon,
            open_label: open_label.to_owned(),
            mount_label: mount_label.to_owned(),
            pause_label: pause_label.to_owned(),
            quit_label: quit_label.to_owned(),
        };
        // Saat login, panel bisa muncul setelah aplikasi ini.
        let handle = tray
            .assume_sni_available(true)
            .spawn()
            .map_err(|err| warn!(%err, "failed to create the tray"))
            .ok()?;
        info!("tray initialized");
        Some((Self { handle, available }, receiver))
    }

    /// `false` selama desktop tidak menampilkan ikon tray.
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    pub fn update_labels(&self, open_label: &str, mount_label: &str, pause_label: &str) {
        self.handle.update(|tray| {
            tray.open_label = open_label.to_owned();
            tray.mount_label = mount_label.to_owned();
            tray.pause_label = pause_label.to_owned();
        });
    }
}

fn tray_icon() -> image::ImageResult<ksni::Icon> {
    let mut icon = image::load_from_memory(ICON_PNG)?
        .resize_exact(
            TRAY_ICON_SIZE,
            TRAY_ICON_SIZE,
            image::imageops::FilterType::Lanczos3,
        )
        .into_rgba8();
    // RGBA ke ARGB.
    for pixel in icon.pixels_mut() {
        pixel.0.rotate_right(1);
    }
    Ok(ksni::Icon {
        width: TRAY_ICON_SIZE as i32,
        height: TRAY_ICON_SIZE as i32,
        data: icon.into_raw(),
    })
}

/// Tidak ada: di Linux jendela diminimalkan, bukan disembunyikan.
pub fn extract_hwnd(_window: &gpui_kit::Window) -> Option<isize> {
    None
}

pub fn hide_window_hwnd(_hwnd: isize) -> bool {
    false
}

pub fn show_window_hwnd(_hwnd: isize, _was_maximized: bool) {}

pub fn release_working_set(_hwnd: isize) {}

/// Izin dari panel untuk memunculkan jendela, dikirim bersama klik terakhir di tray.
fn activation_token() -> std::sync::MutexGuard<'static, Option<String>> {
    static TOKEN: Mutex<Option<String>> = Mutex::new(None);
    TOKEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Memunculkan jendela di depan, termasuk yang sedang diminimalkan.
pub fn activate_window(window: &gpui_kit::Window) {
    let token = activation_token().take();
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Xcb(handle) = handle.as_raw()
    {
        if let Err(err) = activate_x11(handle.window.get()) {
            warn!(%err, "failed to show the window");
        }
    } else if token.is_none_or(|token| wayland::activate(window, token).is_none()) {
        window.activate_window();
    }
}

/// GPUI meminta atas nama aplikasi, yang ditolak KWin selagi jendela lain dipakai.
fn activate_x11(window: u32) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    /// Asal permintaan menurut EWMH: tindakan langsung pengguna.
    const FROM_USER: u32 = 2;

    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let active = connection.intern_atom(false, b"_NET_ACTIVE_WINDOW")?;
    let active = active.reply()?.atom;
    let message = ClientMessageEvent::new(32, window, active, [FROM_USER, 0, 0, 0, 0]);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    connection.send_event(false, root, mask, message)?.check()?;
    Ok(())
}

/// Di Wayland, jendela hanya bisa muncul dengan token milik panel yang diklik.
/// GPUI tidak menerima token itu, jadi permintaannya dikirim lewat koneksi GPUI.
mod wayland {
    use gpui_kit::Window;
    use raw_window_handle::{
        HasDisplayHandle as _, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy as _, QueueHandle, delegate_noop};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

    struct State;

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(State: ignore XdgActivationV1);

    /// `None` bila compositor tidak mendukungnya.
    pub fn activate(window: &Window, token: String) -> Option<()> {
        let display = window.display_handle().ok()?;
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) =
            (display.as_raw(), handle.as_raw())
        else {
            return None;
        };
        // SAFETY: koneksi dan surface milik GPUI hidup selama `window` dipinjam.
        let (backend, surface) = unsafe {
            (
                Backend::from_foreign_display(display.display.as_ptr().cast()),
                ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()).ok()?,
            )
        };
        let connection = Connection::from_backend(backend);
        let surface = WlSurface::from_id(&connection, surface).ok()?;
        let (globals, queue) = registry_queue_init::<State>(&connection).ok()?;
        let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        activation.activate(token, &surface);
        activation.destroy();
        connection.flush().ok()
    }
}

pub fn open_path(path: &Path) {
    xdg_open(path.as_os_str());
}

pub fn open_https_url_in_browser(url: &str) {
    if url.starts_with("https://") {
        xdg_open(url.as_ref());
    }
}

/// Menunggu di thread lain, supaya proses yang selesai tidak menjadi zombie.
fn xdg_open(target: &OsStr) {
    let target = target.to_owned();
    std::thread::spawn(
        move || match Command::new("xdg-open").arg(&target).status() {
            Ok(status) if status.success() => {}
            result => warn!(?result, "xdg-open failed"),
        },
    );
}

pub fn apply_launch_at_startup(enabled: bool) -> Result<(), String> {
    set_autostart(&xdg_home("XDG_CONFIG_HOME", ".config"), enabled).map_err(|err| err.to_string())
}

/// Menambahkan NusaDisk beserta ikonnya ke menu aplikasi milik pengguna ini.
pub fn install_app_menu_entry() -> Result<(), String> {
    install_menu_entry(&xdg_home("XDG_DATA_HOME", ".local/share")).map_err(|err| err.to_string())
}

/// AppImage tetap terpasang selama pipa bawaannya dipegang proses mana pun. Tanpa ini,
/// browser yang dibuka dari sini, atau versi baru setelah pembaruan, ikut memegangnya.
pub fn keep_open_files_from_children() {
    use rustix::io::{FdFlags, fcntl_setfd};
    use std::os::fd::BorrowedFd;

    let Ok(entries) = fs::read_dir("/proc/self/fd") else {
        return;
    };
    for entry in entries.flatten() {
        if let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
            && fd > 2
        {
            // SAFETY: hanya dipinjam selama panggilan ini; bila sudah ditutup, hasilnya galat.
            let _ = fcntl_setfd(unsafe { BorrowedFd::borrow_raw(fd) }, FdFlags::CLOEXEC);
        }
    }
}

/// Nama AppImage memuat versi dan bisa diganti pengguna, jadi entri mulai otomatis dan
/// menu aplikasi diarahkan ke berkas yang sedang berjalan setiap kali aplikasi dibuka.
pub fn refresh_desktop_entries() {
    let Some(program) = appimage_path() else {
        return;
    };
    for entry in [
        autostart_entry(&xdg_home("XDG_CONFIG_HOME", ".config")),
        menu_entry(&xdg_home("XDG_DATA_HOME", ".local/share")),
    ] {
        match point_entry_to(&entry, &program) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                warn!(%err, entry = %entry.display(), "failed to refresh a desktop entry");
            }
            _ => {}
        }
    }
}

/// Hanya mengganti baris `Exec`; perubahan lain dari pengguna dipertahankan.
fn point_entry_to(entry: &Path, program: &Path) -> io::Result<()> {
    let old = fs::read_to_string(entry)?;
    let exec = exec_line(program);
    let new: String = old
        .split_inclusive('\n')
        .map(|line| match line.starts_with("Exec=") {
            true if !line.starts_with(&exec) => format!("{exec}\n"),
            _ => line.to_owned(),
        })
        .collect();
    if new != old {
        fs::write(entry, new)?;
    }
    Ok(())
}

fn autostart_entry(config_home: &Path) -> PathBuf {
    config_home.join(format!("autostart/{APP_ID}.desktop"))
}

fn menu_entry(data_home: &Path) -> PathBuf {
    data_home.join(format!("applications/{APP_ID}.desktop"))
}

fn set_autostart(config_home: &Path, enabled: bool) -> io::Result<()> {
    let entry = autostart_entry(config_home);
    if enabled {
        return write_file(&entry, desktop_entry(&program()?).as_bytes());
    }
    match fs::remove_file(&entry) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn install_menu_entry(data_home: &Path) -> io::Result<()> {
    let icon = data_home.join(format!("icons/hicolor/256x256/apps/{APP_ID}.png"));
    write_file(&icon, ICON_PNG)?;
    write_file(
        &menu_entry(data_home),
        desktop_entry(&program()?).as_bytes(),
    )
}

fn write_file(path: &Path, content: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("path has a parent"))?;
    fs::write(path, content)
}

/// AppImage berjalan dari folder sementara, jadi yang dipakai berkas aslinya.
fn program() -> io::Result<PathBuf> {
    appimage_path().map_or_else(std::env::current_exe, Ok)
}

/// `Exec` di-escape dua kali: untuk tanda kutip, lalu untuk isi berkas `.desktop`.
fn exec_line(program: &Path) -> String {
    let mut quoted = String::new();
    for ch in program.to_string_lossy().chars() {
        match ch {
            '"' | '`' | '$' => quoted.extend([r"\\", &ch.to_string()]),
            '\\' => quoted.push_str(r"\\\\"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    // GLib mencari programnya sebelum `%%` dikembalikan menjadi `%`, lalu menolak
    // berkasnya; dengan `env`, yang dicari adalah `env`.
    let launcher = if quoted.contains('%') { "env " } else { "" };
    format!("Exec={launcher}\"{quoted}\"")
}

fn desktop_entry(program: &Path) -> String {
    let exec = exec_line(program);
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=NusaDisk\n\
         {exec}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Network;FileTransfer;\n\
         StartupWMClass={APP_ID}\n"
    )
}

#[cfg(test)]
#[path = "tests/linux.rs"]
mod tests;
