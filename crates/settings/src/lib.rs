//! Dialog pengaturan dasar dan informasi sistem untuk NusaDisk.
//!
//! Fase 0 menyediakan pengaturan bahasa (`ID` / `EN`), tema Warm Amber/Gold
//! (Gelap / Terang), status deteksi driver WinFsp, dan informasi lisensi
//! `MIT OR Apache-2.0`. Onboarding Wizard, Unlock Screen, dan Bot Worker Pool
//! ditambahkan pada Fase 1–3.

use gpui_kit::{
    App, IntoElement, ParentElement as _, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, ThemeMode, WindowExt as _,
        button::Button,
        dialog::{DialogClose, DialogFooter},
        h_flex, v_flex,
    },
    div,
};
use nusadisk_shared::{Locale, TextKey, apply_nusadisk_theme, current_locale, set_locale, tr};
use nusadisk_vfs::is_winfsp_installed;

/// Membuka dialog Pengaturan NusaDisk pada `window` aktif.
pub fn open_settings_dialog(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _, cx| {
        let locale = current_locale(cx);
        let is_dark = cx.theme().is_dark();
        let winfsp_ready = is_winfsp_installed();

        let title = tr(cx, TextKey::SettingsDialogTitle);
        let description = tr(cx, TextKey::SettingsDescription);
        let lang_label = tr(cx, TextKey::SettingsLanguageLabel);
        let theme_label = tr(cx, TextKey::SettingsThemeLabel);
        let theme_dark = tr(cx, TextKey::SettingsThemeDark);
        let theme_light = tr(cx, TextKey::SettingsThemeLight);
        let driver_label = tr(cx, TextKey::SettingsDriverLabel);
        let driver_status = if winfsp_ready {
            tr(cx, TextKey::DriveStatusReady)
        } else {
            tr(cx, TextKey::DriveStatusDriverMissing)
        };
        let license_label = tr(cx, TextKey::SettingsLicenseLabel);
        let repo_note = tr(cx, TextKey::SettingsRepoNote);
        let warning_note = tr(cx, TextKey::SettingsWarningNote);
        let close_label = tr(cx, TextKey::ActionClose);

        dialog
            .title(title)
            .child(
                v_flex()
                    .gap_4()
                    .py_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(description),
                    )
                    .child(settings_row(
                        lang_label,
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("settings-lang-id")
                                    .small()
                                    .selected(locale == Locale::Id)
                                    .label(Locale::Id.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::Id, cx)),
                            )
                            .child(
                                Button::new("settings-lang-en")
                                    .small()
                                    .selected(locale == Locale::En)
                                    .label(Locale::En.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::En, cx)),
                            ),
                        cx,
                    ))
                    .child(settings_row(
                        theme_label,
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("settings-theme-dark")
                                    .small()
                                    .selected(is_dark)
                                    .icon(LucideIcon::Moon)
                                    .label(theme_dark)
                                    .on_click(|_, _, cx| apply_nusadisk_theme(ThemeMode::Dark, cx)),
                            )
                            .child(
                                Button::new("settings-theme-light")
                                    .small()
                                    .selected(!is_dark)
                                    .icon(LucideIcon::Sun)
                                    .label(theme_light)
                                    .on_click(|_, _, cx| {
                                        apply_nusadisk_theme(ThemeMode::Light, cx)
                                    }),
                            ),
                        cx,
                    ))
                    .child(settings_row(
                        driver_label,
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(if winfsp_ready {
                                    LucideIcon::Check
                                } else {
                                    LucideIcon::Info
                                })
                                .small()
                                .text_color(if winfsp_ready {
                                    cx.theme().success
                                } else {
                                    cx.theme().warning
                                }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().foreground)
                                    .child(driver_status),
                            ),
                        cx,
                    ))
                    .child(settings_row(
                        license_label,
                        div()
                            .text_sm()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().foreground)
                            .child("MIT OR Apache-2.0"),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .gap_1()
                            .p_3()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(repo_note),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(warning_note),
                            ),
                    ),
            )
            .footer(
                DialogFooter::new().child(
                    DialogClose::new().child(Button::new("settings-close").label(close_label)),
                ),
            )
    });
}

fn settings_row(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .gap_4()
        .child(
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(control)
}
