#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Entry point aplikasi desktop native **NusaDisk**.

mod assets;
#[cfg(target_os = "linux")]
mod linux;
mod shell;
#[cfg(target_os = "windows")]
mod tray;

use gpui_kit::{
    AppContext as _, Bounds, Size, TaskExt as _, WindowBounds, WindowOptions, component::ThemeMode,
    px, size,
};
use nusadisk_shared::{AppLocale, Locale, TextKey, apply_nusadisk_theme, t};
use tracing_subscriber::EnvFilter;

#[cfg(target_os = "linux")]
use crate::linux as platform;
use crate::shell::NusaDiskShell;
#[cfg(target_os = "windows")]
use crate::tray as platform;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    #[cfg(target_os = "linux")]
    {
        platform::keep_open_files_from_children();
        platform::refresh_desktop_entries();
        nusadisk_core::updater::remove_leftover_download();
    }

    let window_title = t(Locale::Id, TextKey::AppWindowTitle);

    gpui_kit::application()
        // NusaDiskAssets menyajikan logo brand Origami Vault sekaligus katalog Lucide lengkap.
        .with_assets(assets::NusaDiskAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_global(AppLocale(Locale::Id));
            apply_nusadisk_theme(ThemeMode::Dark, cx);

            let bounds = Bounds::centered(None, size(px(1200.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Maximized(bounds)),
                window_min_size: Some(Size {
                    width: px(900.0),
                    height: px(600.0),
                }),
                titlebar: Some(gpui_kit::TitlebarOptions {
                    title: Some(window_title.into()),
                    ..Default::default()
                }),
                #[cfg(target_os = "linux")]
                app_id: Some(platform::APP_ID.to_owned()),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| NusaDiskShell::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
