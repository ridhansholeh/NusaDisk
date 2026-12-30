//! Bilah atas, bilah status, dan spanduk sesi Telegram.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::ThemeMode;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::{FontWeight, div, img};
use nusadisk_core::{APP_VERSION, VaultStats};
use nusadisk_settings::open_settings_dialog;
use nusadisk_shared::{apply_nusadisk_theme, current_locale, format_bytes, set_locale};

use crate::assets::{BRAND_MARK_DARK_PATH, BRAND_MARK_LIGHT_PATH};

use super::*;

impl NusaDiskShell {
    pub(super) fn render_session_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let has_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked {
                channel: Some(_),
                ..
            }
        );
        match &self.telegram_session {
            TelegramSessionState::SessionRevoked => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().flex_1().child(
                            Alert::warning(
                                "workspace-session-revoked",
                                tr(cx, TextKey::BannerSessionRevokedBody),
                            )
                            .title(tr(cx, TextKey::BannerSessionRevokedTitle)),
                        ),
                    )
                    // Di Linux sesi juga dianggap berakhir bila kuncinya tidak ditemukan
                    // di pengelola sandi, dan itu bisa pulih tanpa login ulang.
                    .when(cfg!(target_os = "linux"), |this| {
                        this.child(
                            Button::new("workspace-retry-revoked")
                                .small()
                                .outline()
                                .icon(LucideIcon::RefreshCw)
                                .label(tr(cx, TextKey::ActionRetryConnect))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.retry_telegram_connect(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("workspace-reconnect-telegram")
                            .small()
                            .primary()
                            .icon(LucideIcon::QrCode)
                            .label(tr(cx, TextKey::ActionReconnectTelegram))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_telegram_reconnect(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            TelegramSessionState::Disconnected if has_channel => Some(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().child(Alert::info(
                        "workspace-session-offline",
                        tr(cx, TextKey::BannerSessionOfflineBody),
                    )))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("workspace-retry-connect")
                                    .small()
                                    .outline()
                                    .icon(LucideIcon::RefreshCw)
                                    .label(tr(cx, TextKey::ActionRetryConnect))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.retry_telegram_connect(cx);
                                    })),
                            )
                            .child(
                                Button::new("workspace-offline-reconnect")
                                    .small()
                                    .primary()
                                    .icon(LucideIcon::QrCode)
                                    .label(tr(cx, TextKey::ActionReconnectTelegram))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_telegram_reconnect(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        let is_dark = cx.theme().is_dark();
        let is_unlocked =
            !self.onboarding_hold && matches!(self.vault_state, VaultState::Unlocked { .. });
        let brand_mark = if is_dark {
            BRAND_MARK_DARK_PATH
        } else {
            BRAND_MARK_LIGHT_PATH
        };

        h_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .bg(cx.theme().title_bar)
            .child(
                h_flex()
                    .gap_2p5()
                    .child(img(brand_mark).size(px(30.0)))
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(tr(cx, TextKey::AppTitle)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::AppTagline)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(is_unlocked, |this| {
                        this.child(
                            Button::new("topbar-lock-vault")
                                .small()
                                .ghost()
                                .cursor_pointer()
                                .icon(LucideIcon::Lock)
                                .label(tr(cx, TextKey::ActionLockVault))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.request_leave(Leave::Lock, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("topbar-toggle-locale")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(LucideIcon::Globe)
                            .label(locale.code())
                            .tooltip(tr(cx, TextKey::ActionSwitchLanguage))
                            .on_click(move |_, _, cx| set_locale(locale.toggle(), cx)),
                    )
                    .child(
                        Button::new("topbar-toggle-theme")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(if is_dark {
                                LucideIcon::Sun
                            } else {
                                LucideIcon::Moon
                            })
                            .tooltip(tr(cx, TextKey::ActionToggleTheme))
                            .on_click(move |_, _, cx| {
                                let next = if is_dark {
                                    ThemeMode::Light
                                } else {
                                    ThemeMode::Dark
                                };
                                apply_nusadisk_theme(next, cx);
                            }),
                    )
                    .child(
                        Button::new("topbar-open-settings")
                            .small()
                            .ghost()
                            .cursor_pointer()
                            .icon(LucideIcon::Settings)
                            .tooltip(tr(cx, TextKey::ActionSettings))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let stats =
                                    this.vfs.lock().map(|v| v.cache_stats()).unwrap_or_default();
                                this.settings_view.update(cx, |view, cx| {
                                    view.clear_sensitive_state(cx);
                                    view.set_cache_stats(stats.used_bytes, stats.max_bytes, cx);
                                    view.set_backup_status(
                                        this.last_snapshot_at,
                                        this.backup_in_progress,
                                        cx,
                                    );
                                    view.set_update_state(this.update_state.clone(), cx);
                                });
                                let _ = this.engine.send(EngineCommand::ListBotWorkers);
                                open_settings_dialog(this.settings_view.clone(), window, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let bot_count = self
            .engine_status
            .as_ref()
            .map_or(0, |status| status.active_bot_workers);
        let engine_text = if self
            .engine_status
            .as_ref()
            .is_some_and(|status| status.engine_ready)
        {
            tr(cx, TextKey::StatusEngineReady)
        } else {
            tr(cx, TextKey::StatusEngineStarting)
        };

        let index_summary = |prefix: TextKey, stats: &VaultStats| {
            format!(
                "{} ({} {} · {} {} · {})",
                tr(cx, prefix),
                stats.active_file_count,
                tr(cx, TextKey::StatusFileUnit),
                stats.active_folder_count,
                tr(cx, TextKey::StatusFolderUnit),
                format_bytes(stats.active_logical_bytes)
            )
        };
        let (channel_status, index_status) = match &self.vault_state {
            VaultState::Unlocked {
                channel: Some(ch),
                stats,
            } => {
                let channel_text = match &self.telegram_session {
                    TelegramSessionState::Connecting => {
                        tr(cx, TextKey::StatusTelegramConnecting).to_owned()
                    }
                    TelegramSessionState::SessionRevoked => {
                        tr(cx, TextKey::StatusTelegramRevoked).to_owned()
                    }
                    TelegramSessionState::Disconnected => {
                        tr(cx, TextKey::StatusTelegramOffline).to_owned()
                    }
                    TelegramSessionState::Connected { .. } => format!(
                        "{}: {}",
                        tr(cx, TextKey::StatusChannelConnectedPrefix),
                        ch.title
                    ),
                };
                let index_text = if self.backup_in_progress {
                    tr(cx, TextKey::LoadingBackingUpIndex).to_owned()
                } else if self.sync_status.available {
                    index_summary(TextKey::StatusSyncNotJoined, stats)
                } else if self.sync_status.enabled {
                    let prefix = if self.sync_status.error.is_some() {
                        TextKey::StatusSyncDelayed
                    } else {
                        TextKey::StatusSyncActive
                    };
                    index_summary(prefix, stats)
                } else if self.last_snapshot_at.is_some() {
                    index_summary(TextKey::StatusIndexSynced, stats)
                } else {
                    index_summary(TextKey::StatusIndexReady, stats)
                };
                (channel_text, index_text)
            }
            VaultState::Unlocked {
                channel: None,
                stats,
            } => (
                tr(cx, TextKey::StatusChannelLocalOnly).to_owned(),
                index_summary(TextKey::StatusIndexReady, stats),
            ),
            _ => {
                let channel_text = match &self.telegram_session {
                    TelegramSessionState::Connecting => {
                        tr(cx, TextKey::StatusTelegramConnecting).to_owned()
                    }
                    TelegramSessionState::SessionRevoked => {
                        tr(cx, TextKey::StatusTelegramRevoked).to_owned()
                    }
                    _ => tr(cx, TextKey::StatusChannelDisconnected).to_owned(),
                };
                (channel_text, tr(cx, TextKey::StatusIndexPending).to_owned())
            }
        };

        let version_text = match &self.update_state {
            UpdateState::Available(_) => {
                format!("v{APP_VERSION} · {}", tr(cx, TextKey::UpdateBadgeAvailable))
            }
            _ => format!("v{APP_VERSION}"),
        };

        StatusBar::new()
            .left(channel_status)
            .left(format!(
                "{}: {bot_count}",
                tr(cx, TextKey::StatusBotPoolCount)
            ))
            .left(index_status)
            .right(version_text)
            .right(engine_text)
    }
}
