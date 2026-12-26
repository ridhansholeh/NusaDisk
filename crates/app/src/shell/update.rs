//! Pemasangan pembaruan yang sudah terverifikasi dan spanduknya.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::notification::Notification;
use gpui_kit::{FontWeight, div};
use nusadisk_core::{InstallMode, launch_verified_update};
use nusadisk_settings::{open_settings_dialog, update_failure_text};
use nusadisk_shared::current_locale;

use super::*;

impl NusaDiskShell {
    fn release_drive_for_update(&mut self, cx: &mut Context<Self>) {
        let _ = self.engine.send(EngineCommand::PauseAllTransfers);
        if let Ok(mut v) = self.vfs.lock() {
            v.unmount();
        }
        self.explorer.update(cx, |panel, cx| {
            panel.set_mounted_drive(None, cx);
        });
        std::thread::sleep(Duration::from_millis(250));
    }

    fn execute_verified_update_install(
        &mut self,
        verified_path: PathBuf,
        mode: InstallMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Pemasang Windows butuh drive dilepas lebih dulu. Di Linux berkasnya bisa diganti
        // selagi drive dipakai, jadi kegagalan tidak memutus drive dan transfer.
        let release_first = !cfg!(target_os = "linux");
        if release_first {
            self.release_drive_for_update(cx);
        }
        match launch_verified_update(&verified_path, mode) {
            Ok(()) => {
                if !release_first {
                    self.release_drive_for_update(cx);
                }
                self.quitting_flag.store(true, Ordering::Release);
                let _ = self.engine.send(EngineCommand::Shutdown);
                cx.quit();
            }
            Err(err) => {
                error!(?err, "failed to launch verified update");
                let failure = err.failure();
                let message = update_failure_text(current_locale(cx), failure);
                window.push_notification(Notification::error(message).autohide(false), cx);
                let err_state = UpdateState::Error {
                    failure,
                    release: None,
                };
                self.update_state = err_state.clone();
                self.settings_view.update(cx, |view, cx| {
                    view.set_update_state(err_state, cx);
                });
                cx.notify();
            }
        }
    }

    pub(super) fn prompt_or_install_ready_update(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let UpdateState::ReadyToInstall {
            version,
            mode,
            verified_path,
        } = self.update_state.clone()
        else {
            return;
        };

        let writing = self.read_drive_backlog().writing;
        if self.active_transfer_count == 0 && writing == 0 {
            self.execute_verified_update_install(verified_path, mode, window, cx);
            return;
        }

        let shell_entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let title = format!(
                "{} (v{version})",
                tr(cx, TextKey::UpdateConfirmInstallTitle)
            );
            let transfers = tr(cx, TextKey::UpdateActiveTransfersWarning);
            let body = if writing > 0 {
                format!("{writing} {} {transfers}", tr(cx, TextKey::LeaveWriting))
            } else {
                transfers.to_owned()
            };
            let confirm = tr(cx, TextKey::UpdateConfirmInstallAction);
            let cancel = tr(cx, TextKey::UpdateCancelAction);
            let shell = shell_entity.clone();
            let path = verified_path.clone();

            dialog
                .w(px(460.0))
                .title(title)
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("update-confirm-cancel")
                                .ghost()
                                .cursor_pointer()
                                .label(cancel)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("update-confirm-proceed")
                                .primary()
                                .cursor_pointer()
                                .label(confirm)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let shell = shell.clone();
                                    let path = path.clone();
                                    shell.update(cx, |s, cx| {
                                        s.execute_verified_update_install(path, mode, window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    pub(super) fn render_update_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        if self.update_banner_dismissed {
            return None;
        }
        match &self.update_state {
            UpdateState::Available(release) => {
                let rel_dl = release.clone();
                let link_only = release.install_mode == InstallMode::LinkOnly;
                let title = format!(
                    "{}: {}",
                    tr(cx, TextKey::UpdateAvailableTitle),
                    release.tag_name
                );
                Some(
                    h_flex()
                        .w_full()
                        .px_4()
                        .py_1p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Icon::new(LucideIcon::Download)
                                        .small()
                                        .text_color(cx.theme().primary),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child(title),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Button::new("banner-update-install")
                                        .xsmall()
                                        .primary()
                                        .cursor_pointer()
                                        .label(tr(
                                            cx,
                                            if link_only {
                                                TextKey::UpdateOpenReleaseAction
                                            } else {
                                                TextKey::UpdateDownloadInstallAction
                                            },
                                        ))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            if link_only {
                                                open_https_url_in_browser(&rel_dl.html_url);
                                                return;
                                            }
                                            let _ = this.engine.send(
                                                EngineCommand::DownloadAndVerifyUpdate {
                                                    release: rel_dl.clone(),
                                                },
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("banner-update-details")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateBannerViewDetails))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let stats = this
                                                .vfs
                                                .lock()
                                                .map(|v| v.cache_stats())
                                                .unwrap_or_default();
                                            this.settings_view.update(cx, |view, cx| {
                                                view.clear_sensitive_state(cx);
                                                view.select_about_tab(cx);
                                                view.set_cache_stats(
                                                    stats.used_bytes,
                                                    stats.max_bytes,
                                                    cx,
                                                );
                                                view.set_backup_status(
                                                    this.last_snapshot_at,
                                                    this.backup_in_progress,
                                                    cx,
                                                );
                                                view.set_update_state(
                                                    this.update_state.clone(),
                                                    cx,
                                                );
                                            });
                                            open_settings_dialog(
                                                this.settings_view.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("banner-update-dismiss")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateDismissAction))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_banner_dismissed = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element(),
                )
            }
            // Tanpa rilis berarti pemeriksaan otomatis yang gagal; itu tidak perlu
            // mengganggu dan cukup tampil di Pengaturan.
            UpdateState::Error {
                failure,
                release: Some(release),
            } => {
                let release = release.clone();
                Some(
                    h_flex()
                        .w_full()
                        .px_4()
                        .py_1p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().danger)
                                .child(update_failure_text(current_locale(cx), *failure)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .child(
                                    Button::new("banner-update-retry")
                                        .xsmall()
                                        .primary()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::ActionRetryUploads))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            let _ = this.engine.send(
                                                EngineCommand::DownloadAndVerifyUpdate {
                                                    release: release.clone(),
                                                },
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("banner-update-error-dismiss")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(tr(cx, TextKey::UpdateDismissAction))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_banner_dismissed = true;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element(),
                )
            }
            UpdateState::ReadyToInstall { version, .. } => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().success)
                            .child(format!(
                                "v{version} · {}",
                                tr(cx, TextKey::UpdateReadyRestartAction)
                            )),
                    )
                    .child(
                        Button::new("banner-update-restart")
                            .xsmall()
                            .primary()
                            .cursor_pointer()
                            .label(tr(cx, TextKey::UpdateReadyRestartAction))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_or_install_ready_update(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            _ => None,
        }
    }
}
