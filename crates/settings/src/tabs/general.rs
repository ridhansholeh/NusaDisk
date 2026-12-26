//! Tab Umum.

use gpui_kit::component::ThemeMode;
use gpui_kit::component::switch::Switch;
use nusadisk_shared::{Locale, apply_nusadisk_theme, current_locale, set_locale};

use crate::*;

impl SettingsDialogView {
    fn render_app_menu_row(
        &self,
        add: fn() -> Result<(), String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let added = matches!(self.app_menu_result, Some(Ok(())));
        let label = if added {
            TextKey::SettingsAppMenuAdded
        } else {
            TextKey::ActionAddToAppMenu
        };
        let error = self.app_menu_result.clone().and_then(Result::err);
        v_flex()
            .gap_1p5()
            .child(settings_row(
                tr(cx, TextKey::SettingsAppMenuLabel),
                Button::new("settings-add-to-app-menu")
                    .small()
                    .outline()
                    .cursor_pointer()
                    .disabled(added)
                    .label(tr(cx, label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.app_menu_result = Some(add());
                        cx.notify();
                    })),
                cx,
            ))
            .children(error.map(|error| {
                div().text_xs().text_color(cx.theme().danger).child(format!(
                    "{} {error}",
                    tr(cx, TextKey::SettingsAppMenuFailed)
                ))
            }))
    }

    pub(crate) fn render_general_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        let is_dark = cx.theme().is_dark();
        let tray_on = self.vfs_settings.minimize_to_tray;
        let startup_on = self.vfs_settings.launch_at_startup;
        let current_upload_conns = self.vfs_settings.normalized_upload_connections();

        let mut upload_conn_row = h_flex().gap_1().flex_wrap();
        for &count in UPLOAD_CONN_PRESETS {
            upload_conn_row = upload_conn_row.child(
                Button::new(SharedString::from(format!("settings-upload-conn-{count}")))
                    .xsmall()
                    .outline()
                    .cursor_pointer()
                    .selected(current_upload_conns == count)
                    .label(format!("{count}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.vfs_settings.upload_connections = count;
                        this.save_vfs(cx);
                    })),
            );
        }

        v_flex()
            .w_full()
            .gap_3()
            .pt_3()
            .child(
                settings_section_card(tr(cx, TextKey::SettingsGroupAppearance), cx)
                    .child(settings_row(
                        tr(cx, TextKey::SettingsLanguageLabel),
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("settings-lang-id")
                                    .small()
                                    .cursor_pointer()
                                    .selected(locale == Locale::Id)
                                    .label(Locale::Id.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::Id, cx)),
                            )
                            .child(
                                Button::new("settings-lang-en")
                                    .small()
                                    .cursor_pointer()
                                    .selected(locale == Locale::En)
                                    .label(Locale::En.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::En, cx)),
                            ),
                        cx,
                    ))
                    .child(settings_divider(cx))
                    .child(settings_row(
                        tr(cx, TextKey::SettingsThemeLabel),
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("settings-theme-dark")
                                    .small()
                                    .cursor_pointer()
                                    .selected(is_dark)
                                    .icon(LucideIcon::Moon)
                                    .label(tr(cx, TextKey::SettingsThemeDark))
                                    .on_click(|_, _, cx| apply_nusadisk_theme(ThemeMode::Dark, cx)),
                            )
                            .child(
                                Button::new("settings-theme-light")
                                    .small()
                                    .cursor_pointer()
                                    .selected(!is_dark)
                                    .icon(LucideIcon::Sun)
                                    .label(tr(cx, TextKey::SettingsThemeLight))
                                    .on_click(|_, _, cx| {
                                        apply_nusadisk_theme(ThemeMode::Light, cx)
                                    }),
                            ),
                        cx,
                    )),
            )
            .child(
                settings_section_card(tr(cx, TextKey::SettingsGroupSystem), cx)
                    .child(settings_row(
                        tr(cx, TextKey::SettingsMinimizeToTrayLabel),
                        Switch::new("settings-toggle-tray")
                            .checked(tray_on)
                            .accessibility_label(tr(cx, TextKey::SettingsMinimizeToTrayLabel))
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.vfs_settings.minimize_to_tray = *checked;
                                this.save_vfs(cx);
                            })),
                        cx,
                    ))
                    .child(settings_divider(cx))
                    .child(settings_row(
                        tr(cx, TextKey::SettingsLaunchAtStartupLabel),
                        Switch::new("settings-toggle-startup")
                            .checked(startup_on)
                            .accessibility_label(tr(cx, TextKey::SettingsLaunchAtStartupLabel))
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.vfs_settings.launch_at_startup = *checked;
                                this.save_vfs(cx);
                            })),
                        cx,
                    ))
                    .when_some(self.on_add_to_app_menu, |this, add| {
                        this.child(settings_divider(cx))
                            .child(self.render_app_menu_row(add, cx))
                    })
                    .child(settings_divider(cx))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(settings_row(
                                tr(cx, TextKey::SettingsUploadConnectionsLabel),
                                upload_conn_row,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::SettingsUploadConnectionsHint)),
                            ),
                    ),
            )
    }
}
