//! Tab Drive & Cache.

use gpui_kit::component::input::Input;
use gpui_kit::component::switch::Switch;
use nusadisk_shared::format_bytes;
use nusadisk_vfs::is_drive_available;

use crate::*;

impl SettingsDialogView {
    pub(crate) fn save_vfs(&mut self, cx: &mut Context<Self>) {
        let label = self.volume_label_input.read(cx).value().trim().to_owned();
        if !label.is_empty() {
            self.vfs_settings.volume_label = label;
        }
        (self.on_save_vfs)(self.vfs_settings.clone());
        cx.notify();
    }

    pub(crate) fn render_drive_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let drive_ready = is_drive_available();
        let driver_status = if drive_ready {
            tr(cx, TextKey::DriveStatusReady)
        } else {
            tr(cx, TextKey::DriveStatusDriverMissing)
        };
        let auto_mount = self.vfs_settings.auto_mount;
        let current_letter = self.vfs_settings.drive_letter;
        let current_limit_gib = self.vfs_settings.cache_limit_bytes / (1024 * 1024 * 1024);

        let mut letter_row = h_flex().gap_1().flex_wrap().max_w(px(300.0)).justify_end();
        for &letter in self.available_drives.iter().take(10) {
            let selected = letter == current_letter;
            letter_row = letter_row.child(
                Button::new(SharedString::from(format!("settings-drive-{letter}")))
                    .xsmall()
                    .outline()
                    .cursor_pointer()
                    .selected(selected)
                    .label(format!("{letter}:"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.vfs_settings.drive_letter = letter;
                        cx.notify();
                    })),
            );
        }

        let mut preset_row = h_flex().gap_1().flex_wrap();
        for &gib in CACHE_PRESETS_GIB {
            preset_row = preset_row.child(
                Button::new(SharedString::from(format!("settings-cache-{gib}")))
                    .xsmall()
                    .outline()
                    .cursor_pointer()
                    .selected(current_limit_gib == gib)
                    .label(format!("{gib} GiB"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.vfs_settings.cache_limit_bytes = gib * 1024 * 1024 * 1024;
                        this.cache_max_bytes = this.vfs_settings.cache_limit_bytes;
                        cx.notify();
                    })),
            );
        }

        let cache_usage = format!(
            "{} / {}",
            format_bytes(self.cache_used_bytes),
            format_bytes(self.cache_max_bytes),
        );

        v_flex()
            .gap_3p5()
            .pt_3()
            .child(settings_row(
                tr(cx, TextKey::SettingsDriverLabel),
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(if drive_ready {
                            LucideIcon::Check
                        } else {
                            LucideIcon::Info
                        })
                        .small()
                        .text_color(if drive_ready {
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
            .when(cfg!(windows), |this| {
                this.child(settings_row(
                    tr(cx, TextKey::SettingsDriveLetterLabel),
                    letter_row,
                    cx,
                ))
            })
            .child(settings_row(
                tr(cx, TextKey::SettingsVolumeLabel),
                div()
                    .w(px(260.0))
                    .child(Input::new(&self.volume_label_input)),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::SettingsCacheLimitLabel),
                preset_row,
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::DriveCacheUsed),
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(cache_usage),
                    )
                    .child(
                        Button::new("settings-clear-cache")
                            .xsmall()
                            .outline()
                            .cursor_pointer()
                            .icon(LucideIcon::Trash)
                            .label(tr(cx, TextKey::ActionClearCache))
                            .on_click(cx.listener(|this, _, _, cx| {
                                (this.on_clear_cache)();
                                this.cache_used_bytes = 0;
                                cx.notify();
                            })),
                    ),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::SettingsAutoMountLabel),
                Switch::new("settings-toggle-automount")
                    .checked(auto_mount)
                    .accessibility_label(tr(cx, TextKey::SettingsAutoMountLabel))
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.vfs_settings.auto_mount = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(settings_row(
                        tr(cx, TextKey::SettingsReadOnlyMountLabel),
                        Switch::new("settings-toggle-read-only")
                            .checked(self.vfs_settings.read_only_mount)
                            .accessibility_label(tr(cx, TextKey::SettingsReadOnlyMountLabel))
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.vfs_settings.read_only_mount = *checked;
                                cx.notify();
                            })),
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsReadOnlyMountHint)),
                    ),
            )
            .child(
                h_flex().w_full().justify_end().pt_1().child(
                    Button::new("settings-save-drive")
                        .small()
                        .primary()
                        .cursor_pointer()
                        .icon(LucideIcon::Check)
                        .label(tr(cx, TextKey::SettingsSaveDrive))
                        .on_click(cx.listener(|this, _, _, cx| this.save_vfs(cx))),
                ),
            )
    }
}
