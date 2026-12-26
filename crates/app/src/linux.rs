//! Padanan Linux untuk `tray.rs`: tray, jendela, membuka file, dan mulai otomatis.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use async_channel::Receiver;
use tracing::warn;

use crate::shell::TrayAction;

/// Tray belum ada di Linux, jadi menutup jendela berarti keluar.
pub struct TrayController;

impl TrayController {
    pub fn new(
        _open_label: &str,
        _mount_label: &str,
        _pause_label: &str,
        _quit_label: &str,
    ) -> Option<(Self, Receiver<TrayAction>)> {
        None
    }

    pub fn update_labels(&self, _open_label: &str, _mount_label: &str, _pause_label: &str) {}
}

/// `None` membuat jendela ditutup, bukan disembunyikan ke tray.
pub fn extract_hwnd(_window: &gpui_kit::Window) -> Option<isize> {
    None
}

pub fn hide_window_hwnd(_hwnd: isize) -> bool {
    false
}

pub fn show_window_hwnd(_hwnd: isize, _was_maximized: bool) {}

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

pub fn apply_launch_at_startup(_enabled: bool) -> Result<(), String> {
    Ok(())
}
