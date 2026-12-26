//! Tab Tentang dan bagian pembaruan aplikasi.

use gpui_kit::component::progress::Progress;
use gpui_kit::component::switch::Switch;
use nusadisk_core::APP_VERSION;
use nusadisk_shared::{current_locale, format_bytes, format_unix_timestamp};

use crate::*;

impl SettingsDialogView {
    pub(crate) fn render_about_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_3()
            .child(self.render_updates_section(cx))
            .child(
                settings_section_card(tr(cx, TextKey::SettingsGroupAboutInfo), cx)
                    .child(settings_row(
                        tr(cx, TextKey::SettingsLicenseLabel),
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().foreground)
                            .child("MIT OR Apache-2.0"),
                        cx,
                    ))
                    .child(settings_divider(cx))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(format!(
                                "NusaDisk v{APP_VERSION} · {}",
                                tr(cx, TextKey::SettingsRepoNote)
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsWarningNote)),
                    ),
            )
    }

    fn render_updates_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let auto_check = self.vfs_settings.auto_check_updates;
        let is_checking = matches!(self.update_state, UpdateState::Checking);
        let is_busy = self.update_state.is_busy();
        let send_check = self.send_command.clone();

        let mut card = v_flex()
            .w_full()
            .gap_2p5()
            .p_3p5()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::UpdateSectionTitle)),
                    )
                    .child(
                        Button::new("settings-check-updates")
                            .xsmall()
                            .outline()
                            .loading(is_checking)
                            .disabled(is_busy)
                            .when(!is_busy, |b| b.cursor_pointer())
                            .icon(LucideIcon::RefreshCw)
                            .label(tr(cx, TextKey::UpdateCheckNowAction))
                            .on_click(move |_, _, _| {
                                (send_check)(EngineCommand::CheckForUpdates { force: true });
                            }),
                    ),
            )
            .child(settings_row(
                tr(cx, TextKey::UpdateCurrentVersionLabel),
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().foreground)
                    .child(format!("NusaDisk v{APP_VERSION}")),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::UpdateInstallModeLabel),
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(self.install_mode.as_label()),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::UpdateAutoCheckLabel),
                Switch::new("settings-toggle-autoupdate")
                    .checked(auto_check)
                    .accessibility_label(tr(cx, TextKey::UpdateAutoCheckLabel))
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.vfs_settings.auto_check_updates = *checked;
                        this.save_vfs(cx);
                    })),
                cx,
            ));

        match &self.update_state {
            UpdateState::Idle => {}
            UpdateState::Checking => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::UpdateCheckingStatus)),
                );
            }
            UpdateState::UpToDate { checked_at } => {
                let ts = format_unix_timestamp(*checked_at, current_locale(cx));
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().success)
                        .child(format!("{} ({ts})", tr(cx, TextKey::UpdateUpToDateStatus))),
                );
            }
            UpdateState::Available(release) => {
                let notes = if release.release_notes.is_empty() {
                    tr(cx, TextKey::UpdateNoReleaseNotes).to_owned()
                } else {
                    truncate_release_notes(&release.release_notes, 240)
                };
                let release_clone = release.clone();
                let skip_ver = release.version.clone();
                let html_url = release.html_url.clone();
                let send_dl = self.send_command.clone();
                let send_skip = self.send_command.clone();
                let open_url = self.on_open_url.clone();

                card = card.child(
                    v_flex()
                        .gap_2()
                        .p_2p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().primary)
                        .bg(cx.theme().background)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().primary)
                                .child(format!(
                                    "{}: {}",
                                    tr(cx, TextKey::UpdateAvailableTitle),
                                    release.tag_name
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(notes),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .when(release.install_mode != InstallMode::LinkOnly, |row| {
                                    row.child(
                                        Button::new("settings-update-install")
                                            .xsmall()
                                            .primary()
                                            .cursor_pointer()
                                            .icon(LucideIcon::Download)
                                            .label(tr(cx, TextKey::UpdateDownloadInstallAction))
                                            .on_click(move |_, _, _| {
                                                (send_dl)(EngineCommand::DownloadAndVerifyUpdate {
                                                    release: release_clone.clone(),
                                                });
                                            }),
                                    )
                                })
                                .child(
                                    Button::new("settings-update-notes")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .icon(LucideIcon::ExternalLink)
                                        .label(tr(cx, TextKey::UpdateOpenReleaseAction))
                                        .on_click(move |_, _, _| {
                                            (open_url)(html_url.clone());
                                        }),
                                )
                                .child(
                                    Button::new("settings-update-skip")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateSkipVersionAction))
                                        .on_click(move |_, _, _| {
                                            (send_skip)(EngineCommand::SkipUpdateVersion {
                                                version: skip_ver.clone(),
                                            });
                                        }),
                                ),
                        ),
                );
            }
            UpdateState::Downloading {
                version,
                bytes_done,
                bytes_total,
            } => {
                let pct = if *bytes_total > 0 {
                    ((*bytes_done as f64 / *bytes_total as f64) * 100.0) as f32
                } else {
                    0.0
                };
                card =
                    card.child(
                        v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(cx.theme().foreground).child(
                                format!(
                                    "{} v{version} ({} / {})",
                                    tr(cx, TextKey::UpdateDownloadingStatus),
                                    format_bytes(*bytes_done),
                                    format_bytes(*bytes_total)
                                ),
                            ))
                            .child(Progress::new("settings-update-progress").value(pct)),
                    );
            }
            UpdateState::Verifying { version } => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().primary)
                        .child(format!(
                            "{} (v{version})",
                            tr(cx, TextKey::UpdateVerifyingStatus)
                        )),
                );
            }
            UpdateState::ReadyToInstall { version, .. } => {
                let on_install = self.on_install_ready_update.clone();
                card = card.child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().success)
                                .child(format!("v{version} ✓")),
                        )
                        .child(
                            Button::new("settings-update-restart")
                                .xsmall()
                                .primary()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::UpdateReadyRestartAction))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    (on_install)(window, cx);
                                }),
                        ),
                );
            }
            UpdateState::Error { failure, release } => {
                let text = update_failure_text(current_locale(cx), *failure);
                card = card.child(settings_feedback_box(false, text, cx));
                if let Some(release) = release.clone() {
                    let send = self.send_command.clone();
                    card = card.child(
                        h_flex().child(
                            Button::new("settings-update-retry")
                                .xsmall()
                                .primary()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::ActionRetryUploads))
                                .on_click(move |_, _, _| {
                                    (send)(EngineCommand::DownloadAndVerifyUpdate {
                                        release: release.clone(),
                                    });
                                }),
                        ),
                    );
                }
            }
        }

        card
    }
}

pub(crate) fn truncate_release_notes(notes: &str, max_chars: usize) -> String {
    let mut preview: String = notes.chars().take(max_chars).collect();
    if notes.chars().count() > max_chars {
        preview.push('…');
    }
    preview
}
