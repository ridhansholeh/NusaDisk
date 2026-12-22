//! Definisi tema **Warm Amber / Gold** untuk NusaDisk (Dark & Light mode).
//!
//! File ini adalah **satu-satunya** tempat nilai warna mentah (`hsla`)
//! diperbolehkan berada. Seluruh crate UI lain wajib membaca token semantik
//! melalui `cx.theme()`.

use gpui_kit::{
    App,
    component::{Theme, ThemeMode},
    hsla, px,
};

/// Menerapkan tema NusaDisk beraksen Warm Amber / Gold untuk `mode` yang dipilih.
///
/// Sesuai kontrak `gpui-component`, pergantian mode dan penimpaan token warna
/// dilakukan dalam dua langkah terpisah agar warna kustom tidak tertimpa saat
/// konfigurasi mode dimuat ulang.
pub fn apply_nusadisk_theme(mode: ThemeMode, cx: &mut App) {
    Theme::change(mode, None, cx);

    Theme::update(cx, |theme| {
        theme.radius = px(6.0);
        theme.radius_lg = px(10.0);

        if mode.is_dark() {
            apply_dark_amber_palette(theme);
        } else {
            apply_light_amber_palette(theme);
        }
    });
}

fn apply_dark_amber_palette(theme: &mut Theme) {
    // Charcoal / warm zinc surfaces (nyaman untuk sesi desktop panjang).
    let background = hsla(0.08, 0.08, 0.08, 1.0);
    let foreground = hsla(0.10, 0.14, 0.93, 1.0);
    let sidebar = hsla(0.08, 0.08, 0.10, 1.0);
    let title_bar = hsla(0.08, 0.09, 0.09, 1.0);
    let status_bar = hsla(0.08, 0.09, 0.07, 1.0);
    let border = hsla(0.08, 0.07, 0.20, 1.0);
    let muted = hsla(0.08, 0.08, 0.15, 1.0);
    let muted_foreground = hsla(0.09, 0.08, 0.65, 1.0);
    let popover = hsla(0.08, 0.08, 0.12, 1.0);

    // Warm Amber / Gold accent.
    let primary = hsla(0.105, 0.92, 0.56, 1.0);
    let primary_hover = hsla(0.108, 0.94, 0.62, 1.0);
    let primary_active = hsla(0.102, 0.90, 0.50, 1.0);
    let primary_foreground = hsla(0.08, 0.28, 0.09, 1.0);
    let accent = hsla(0.10, 0.35, 0.18, 1.0);
    let accent_foreground = hsla(0.11, 0.85, 0.78, 1.0);

    theme.colors.background = background;
    theme.colors.foreground = foreground;
    theme.colors.sidebar = sidebar;
    theme.colors.sidebar_foreground = foreground;
    theme.colors.sidebar_border = border;
    theme.colors.sidebar_accent = accent;
    theme.colors.sidebar_accent_foreground = accent_foreground;
    theme.colors.sidebar_primary = primary;
    theme.colors.sidebar_primary_foreground = primary_foreground;

    theme.colors.title_bar = title_bar;
    theme.colors.title_bar_border = border;
    theme.colors.status_bar = status_bar;
    theme.colors.status_bar_border = border;

    theme.colors.border = border;
    theme.colors.input = border;
    theme.colors.muted = muted;
    theme.colors.muted_foreground = muted_foreground;
    theme.colors.popover = popover;
    theme.colors.popover_foreground = foreground;
    theme.colors.group_box = sidebar;
    theme.colors.group_box_foreground = foreground;

    theme.colors.primary = primary;
    theme.colors.primary_hover = primary_hover;
    theme.colors.primary_active = primary_active;
    theme.colors.primary_foreground = primary_foreground;
    theme.colors.button_primary = primary;
    theme.colors.button_primary_hover = primary_hover;
    theme.colors.button_primary_active = primary_active;
    theme.colors.button_primary_foreground = primary_foreground;

    theme.colors.accent = accent;
    theme.colors.accent_foreground = accent_foreground;
    theme.colors.ring = primary;
    theme.colors.progress_bar = primary;
    theme.colors.link = primary;
    theme.colors.link_hover = primary_hover;
    theme.colors.link_active = primary_active;
}

fn apply_light_amber_palette(theme: &mut Theme) {
    // Warm stone / off-white surfaces.
    let background = hsla(0.11, 0.25, 0.97, 1.0);
    let foreground = hsla(0.08, 0.22, 0.12, 1.0);
    let sidebar = hsla(0.11, 0.22, 0.94, 1.0);
    let title_bar = hsla(0.11, 0.20, 0.95, 1.0);
    let status_bar = hsla(0.11, 0.20, 0.93, 1.0);
    let border = hsla(0.10, 0.15, 0.84, 1.0);
    let muted = hsla(0.11, 0.20, 0.91, 1.0);
    let muted_foreground = hsla(0.09, 0.12, 0.38, 1.0);
    let popover = hsla(0.11, 0.30, 0.99, 1.0);

    // Deep Amber / Bronze Gold agar rasio kontras teks putih tetap tajam (WCAG AA).
    let primary = hsla(0.088, 0.88, 0.34, 1.0);
    let primary_hover = hsla(0.088, 0.90, 0.29, 1.0);
    let primary_active = hsla(0.088, 0.92, 0.25, 1.0);
    let primary_foreground = hsla(0.11, 0.35, 0.98, 1.0);
    let accent = hsla(0.11, 0.55, 0.89, 1.0);
    let accent_foreground = hsla(0.085, 0.80, 0.22, 1.0);

    theme.colors.background = background;
    theme.colors.foreground = foreground;
    theme.colors.sidebar = sidebar;
    theme.colors.sidebar_foreground = foreground;
    theme.colors.sidebar_border = border;
    theme.colors.sidebar_accent = accent;
    theme.colors.sidebar_accent_foreground = accent_foreground;
    theme.colors.sidebar_primary = primary;
    theme.colors.sidebar_primary_foreground = primary_foreground;

    theme.colors.title_bar = title_bar;
    theme.colors.title_bar_border = border;
    theme.colors.status_bar = status_bar;
    theme.colors.status_bar_border = border;

    theme.colors.border = border;
    theme.colors.input = border;
    theme.colors.muted = muted;
    theme.colors.muted_foreground = muted_foreground;
    theme.colors.popover = popover;
    theme.colors.popover_foreground = foreground;
    theme.colors.group_box = sidebar;
    theme.colors.group_box_foreground = foreground;

    theme.colors.primary = primary;
    theme.colors.primary_hover = primary_hover;
    theme.colors.primary_active = primary_active;
    theme.colors.primary_foreground = primary_foreground;
    theme.colors.button_primary = primary;
    theme.colors.button_primary_hover = primary_hover;
    theme.colors.button_primary_active = primary_active;
    theme.colors.button_primary_foreground = primary_foreground;

    theme.colors.accent = accent;
    theme.colors.accent_foreground = accent_foreground;
    theme.colors.ring = primary;
    theme.colors.progress_bar = primary;
    theme.colors.link = primary;
    theme.colors.link_hover = primary_hover;
    theme.colors.link_active = primary_active;
}
