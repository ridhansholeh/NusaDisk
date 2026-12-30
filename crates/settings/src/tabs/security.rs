//! Tab Keamanan.

use gpui_kit::ClipboardItem;
use gpui_kit::component::input::Input;
use nusadisk_shared::{current_locale, format_unix_timestamp};

use crate::*;

impl SettingsDialogView {
    pub fn on_passphrase_changed(&mut self, cx: &mut Context<Self>) {
        self.security_busy = false;
        let msg = tr(cx, TextKey::SecurityPassphraseChanged).to_owned();
        self.security_feedback = Some((true, msg));
        cx.notify();
    }

    pub fn on_recovery_key_exported(
        &mut self,
        recovery_key: Zeroizing<String>,
        cx: &mut Context<Self>,
    ) {
        self.security_busy = false;
        self.security_feedback = None;
        self.revealed_recovery_key = Some(recovery_key);
        self.recovery_copied = false;
        cx.notify();
    }

    pub fn on_security_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.security_busy = false;
        self.security_feedback = Some((false, message));
        cx.notify();
    }

    fn submit_change_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.old_passphrase_input.read(cx).value().to_string();
        let new = self.new_passphrase_input.read(cx).value().to_string();
        let confirm = self.confirm_passphrase_input.read(cx).value().to_string();
        if let Err(err_key) = validate_passphrase_change(&old, &new, &confirm) {
            self.security_feedback = Some((false, tr(cx, err_key).to_owned()));
            cx.notify();
            return;
        }
        self.security_busy = true;
        self.security_feedback = None;
        (self.send_command)(EngineCommand::ChangePassphrase {
            old_passphrase: Zeroizing::new(old),
            new_passphrase: Zeroizing::new(new),
        });
        self.old_passphrase_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.new_passphrase_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.confirm_passphrase_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn submit_export_recovery_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pw = self.export_passphrase_input.read(cx).value().to_string();
        if pw.is_empty() {
            self.security_feedback = Some((
                false,
                tr(cx, TextKey::SecurityPassphraseRequired).to_owned(),
            ));
            cx.notify();
            return;
        }
        self.security_busy = true;
        self.security_feedback = None;
        self.revealed_recovery_key = None;
        self.recovery_copied = false;
        (self.send_command)(EngineCommand::ExportRecoveryKey {
            passphrase: Zeroizing::new(pw),
        });
        self.export_passphrase_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub(crate) fn render_security_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        let backup_status = if self.backup_in_progress {
            tr(cx, TextKey::SettingsBackupInProgress).to_owned()
        } else if let Some(ts) = self.last_snapshot_at {
            format_unix_timestamp(ts, locale)
        } else {
            tr(cx, TextKey::SettingsBackupNever).to_owned()
        };
        let send_cmd = self.send_command.clone();
        let backup_in_progress = self.backup_in_progress;
        let busy = self.security_busy;

        v_flex()
            .gap_3()
            .pt_3()
            .child(settings_row(
                tr(cx, TextKey::SettingsBackupLabel),
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(backup_status),
                    )
                    .child(
                        Button::new("settings-backup-now")
                            .small()
                            .primary()
                            .loading(backup_in_progress)
                            .disabled(backup_in_progress)
                            .when(!backup_in_progress, |b| b.cursor_pointer())
                            .icon(LucideIcon::CloudUpload)
                            .label(tr(cx, TextKey::ActionBackupIndexNow))
                            .on_click(move |_, _, _| (send_cmd)(EngineCommand::BackupIndexNow)),
                    ),
                cx,
            ))
            .child(self.render_sync_card(cx))
            .when_some(self.security_feedback.as_ref(), |this, (ok, msg)| {
                this.child(settings_feedback_box(*ok, msg.clone(), cx))
            })
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::SecurityChangePassphraseTitle)),
                    )
                    .child(Input::new(&self.old_passphrase_input).small())
                    .child(Input::new(&self.new_passphrase_input).small())
                    .child(Input::new(&self.confirm_passphrase_input).small())
                    .child(
                        h_flex().w_full().justify_end().child(
                            Button::new("settings-change-passphrase")
                                .small()
                                .primary()
                                .loading(busy)
                                .disabled(busy)
                                .when(!busy, |b| b.cursor_pointer())
                                .icon(LucideIcon::KeyRound)
                                .label(tr(cx, TextKey::SecurityChangePassphraseAction))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_change_passphrase(window, cx);
                                })),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::SecurityExportRecoveryTitle)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SecurityExportRecoveryHint)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.export_passphrase_input).small()),
                            )
                            .child(
                                Button::new("settings-export-recovery")
                                    .small()
                                    .outline()
                                    .loading(busy)
                                    .disabled(busy)
                                    .when(!busy, |b| b.cursor_pointer())
                                    .icon(LucideIcon::Eye)
                                    .label(tr(cx, TextKey::SecurityRevealRecoveryAction))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_export_recovery_key(window, cx);
                                    })),
                            ),
                    )
                    .when_some(self.revealed_recovery_key.as_ref(), |this, rk| {
                        let rk_text = rk.as_str().to_owned();
                        let rk_for_copy = rk_text.clone();
                        let recovery_copied = self.recovery_copied;
                        this.child(
                            v_flex()
                                .gap_2()
                                .p_2p5()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().warning)
                                .bg(cx.theme().background)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().foreground)
                                        .child(rk_text),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr(cx, TextKey::SecurityRecoveryKeyWarning)),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("settings-copy-recovery")
                                                .xsmall()
                                                .primary()
                                                .cursor_pointer()
                                                .icon(if recovery_copied {
                                                    LucideIcon::Check
                                                } else {
                                                    LucideIcon::Copy
                                                })
                                                .label(if recovery_copied {
                                                    tr(cx, TextKey::ActionCopied)
                                                } else {
                                                    tr(cx, TextKey::ActionCopyRecoveryKey)
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            rk_for_copy.clone(),
                                                        ),
                                                    );
                                                    this.recovery_copied = true;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("settings-hide-recovery")
                                                .xsmall()
                                                .ghost()
                                                .cursor_pointer()
                                                .label(tr(cx, TextKey::SecurityHideRecoveryAction))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.revealed_recovery_key = None;
                                                    this.recovery_copied = false;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    }),
            )
    }
}

pub(crate) fn validate_passphrase_change(
    old: &str,
    new: &str,
    confirm: &str,
) -> Result<(), TextKey> {
    if old.is_empty() {
        return Err(TextKey::SecurityPassphraseRequired);
    }
    if new.chars().count() < 8 {
        return Err(TextKey::SecurityPassphraseTooShort);
    }
    if new != confirm {
        return Err(TextKey::SecurityPassphraseMismatch);
    }
    Ok(())
}
