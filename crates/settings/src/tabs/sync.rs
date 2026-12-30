//! Kartu sync beberapa perangkat di tab Keamanan.

use gpui_kit::InteractiveElement as _;
use nusadisk_core::sync::{SyncActivation, SyncFailure, SyncStatus};
use nusadisk_shared::format_unix_timestamp;

use crate::*;

impl SettingsDialogView {
    pub fn set_sync_status(&mut self, status: SyncStatus, cx: &mut Context<Self>) {
        self.sync_status = status;
        cx.notify();
    }

    pub fn on_sync_activated(&mut self, activation: SyncActivation, cx: &mut Context<Self>) {
        self.sync_activation = Some(activation);
        cx.notify();
    }

    pub(crate) fn render_sync_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        let SyncStatus {
            enabled,
            available,
            working,
            ..
        } = self.sync_status;
        let summary = if enabled {
            let last = self.sync_status.last_synced_at;
            match last.map(|time| format_unix_timestamp(time, locale)) {
                Some(time) => format!("{} · {time}", tr(cx, TextKey::SyncActive)),
                None => tr(cx, TextKey::SyncActive).to_owned(),
            }
        } else if available {
            tr(cx, TextKey::SyncAvailableBody).to_owned()
        } else {
            tr(cx, TextKey::SyncIntro).to_owned()
        };
        let action = tr(
            cx,
            if available {
                TextKey::ActionJoinSync
            } else {
                TextKey::ActionEnableSync
            },
        );
        let confirm_body = tr(
            cx,
            if available {
                TextKey::SyncJoinConfirm
            } else {
                TextKey::SyncEnableConfirm
            },
        );
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let note = |color, text: String| div().text_xs().text_color(color).child(text);

        settings_section_card(tr(cx, TextKey::SyncTitle), cx)
            .child(note(muted, summary))
            .when_some(self.sync_status.error.as_ref(), |this, failure| {
                this.child(settings_feedback_box(
                    false,
                    sync_failure_text(locale, failure),
                    cx,
                ))
            })
            .when_some(self.sync_activation, |this, activation| {
                this.child(settings_feedback_box(
                    true,
                    sync_activation_text(locale, activation),
                    cx,
                ))
            })
            .when(enabled && self.sync_status.old_version_seen, |this| {
                this.child(note(
                    warning,
                    tr(cx, TextKey::SyncOldVersionSeen).to_owned(),
                ))
            })
            .when(!enabled && self.sync_confirming && !working, |this| {
                this.child(note(warning, confirm_body.to_owned())).child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("settings-sync-cancel")
                                .small()
                                .ghost()
                                .cursor_pointer()
                                .label(tr(cx, TextKey::ActionCancel))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sync_confirming = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("settings-sync-confirm")
                                .debug_selector(|| "settings-sync-confirm".to_owned())
                                .small()
                                .primary()
                                .cursor_pointer()
                                .label(action)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sync_confirming = false;
                                    (this.send_command)(EngineCommand::EnableSync);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(!enabled && (!self.sync_confirming || working), |this| {
                this.child(
                    h_flex().w_full().justify_end().child(
                        Button::new("settings-sync-enable")
                            .debug_selector(|| "settings-sync-enable".to_owned())
                            .small()
                            .primary()
                            .loading(working)
                            .disabled(working)
                            .when(!working, |button| button.cursor_pointer())
                            .icon(LucideIcon::RefreshCw)
                            .label(action)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_confirming = true;
                                cx.notify();
                            })),
                    ),
                )
            })
    }
}

fn sync_failure_text(locale: Locale, failure: &SyncFailure) -> String {
    let key = match failure {
        SyncFailure::NotConnected => TextKey::SyncNotConnected,
        SyncFailure::NeedsUpdate => TextKey::SyncNeedsUpdate,
        SyncFailure::OtherVault => TextKey::SyncOtherVault,
        SyncFailure::Other(message) => {
            return format!("{}: {message}", t(locale, TextKey::SyncDelayed));
        }
    };
    t(locale, key).to_owned()
}

pub(crate) fn sync_activation_text(locale: Locale, activation: SyncActivation) -> String {
    let key = if activation.joined {
        TextKey::SyncJoined
    } else {
        TextKey::SyncEnabled
    };
    let mut text = t(locale, key).to_owned();
    if activation.unavailable > 0 {
        text += &format!(
            " {}: {}.",
            t(locale, TextKey::SyncUnavailableFiles),
            activation.unavailable
        );
    }
    text
}
