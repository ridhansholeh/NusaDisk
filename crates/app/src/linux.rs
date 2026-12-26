//! Padanan Linux untuk `tray.rs`: tray, jendela, membuka file, dan mulai otomatis.

use std::path::Path;

use async_channel::Receiver;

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

pub fn open_path(_path: &Path) {}

pub fn open_https_url_in_browser(_url: &str) {}

pub fn apply_launch_at_startup(_enabled: bool) -> Result<(), String> {
    Ok(())
}
