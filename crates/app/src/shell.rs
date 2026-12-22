//! Shell desktop utama NusaDisk yang menyusun layar Onboarding, Unlock Screen,
//! atau Workspace utama berdasarkan `VaultState` dan menjembatani event
//! asinkron dari `nusadisk-core` (Tokio) ke GPUI.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, ThemeMode,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::{ResizableState, resizable_panel, v_resizable},
        status_bar::StatusBar,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    EngineCommand, EngineEvent, EngineHandle, EngineStatus, telegram::TelegramSessionState,
    vault::VaultState,
};
use nusadisk_explorer::ExplorerPanel;
use nusadisk_settings::{OnboardingView, UnlockView, open_settings_dialog};
use nusadisk_shared::{
    ExplorerFilter, TextKey, apply_nusadisk_theme, current_locale, format_bytes, set_locale, tr,
};
use nusadisk_transfers::TransferPanel;
use nusadisk_vfs::{DEFAULT_DRIVE_LETTER, is_winfsp_installed};
use tracing::{error, info};

use crate::assets::{BRAND_MARK_DARK_PATH, BRAND_MARK_LIGHT_PATH};

/// Ukuran cache LRU default (5 GiB).
const DEFAULT_CACHE_LIMIT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Root view aplikasi desktop NusaDisk (dibungkus otomatis oleh `Root` lewat
/// `gpui_kit::open_window`).
pub struct NusaDiskShell {
    engine: Arc<EngineHandle>,
    explorer: Entity<ExplorerPanel>,
    transfers: Entity<TransferPanel>,
    vertical_split: Entity<ResizableState>,
    onboarding: Entity<OnboardingView>,
    unlock: Entity<UnlockView>,
    vault_state: VaultState,
    telegram_session: TelegramSessionState,
    saved_api_id: Option<i32>,
    onboarding_hold: bool,
    reconnecting_telegram: bool,
    last_snapshot_at: Option<i64>,
    backup_in_progress: bool,
    engine_status: Option<EngineStatus>,
    ping_seq: u64,
    winfsp_available: bool,
    _event_task: Task<()>,
}

impl NusaDiskShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let engine =
            Arc::new(EngineHandle::start().expect("nusadisk-core Tokio engine must start"));
        let events = engine.events();
        let make_sender = |engine: &Arc<EngineHandle>, label: &'static str| {
            let engine = Arc::clone(engine);
            Rc::new(move |cmd: EngineCommand| {
                if let Err(err) = engine.send(cmd) {
                    error!(
                        ?err,
                        target = label,
                        "failed to send command to core engine"
                    );
                }
            })
        };

        let send_for_explorer = make_sender(&engine, "explorer");
        let send_for_transfers = make_sender(&engine, "transfers");
        let explorer = cx.new(|cx| ExplorerPanel::new(send_for_explorer, window, cx));
        let transfers = cx.new(|cx| TransferPanel::new(send_for_transfers, cx));
        let vertical_split = cx.new(|_| ResizableState::default());
        let winfsp_available = is_winfsp_installed();

        let send_for_onboarding = make_sender(&engine, "onboarding");
        let on_complete = {
            let shell_entity = cx.entity();
            Rc::new(move |cx: &mut gpui_kit::App| {
                let shell_entity = shell_entity.clone();
                cx.defer(move |cx| {
                    shell_entity.update(cx, |shell, cx| {
                        shell.onboarding_hold = false;
                        shell.reconnecting_telegram = false;
                        cx.notify();
                    });
                });
            })
        };
        let onboarding =
            cx.new(|cx| OnboardingView::new(send_for_onboarding, on_complete, window, cx));

        let send_for_unlock = make_sender(&engine, "unlock");
        let unlock = cx.new(|cx| UnlockView::new(send_for_unlock, window, cx));

        let event_task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let updated = this.update(cx, |shell, cx| {
                    shell.handle_engine_event(event, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        Self {
            engine,
            explorer,
            transfers,
            vertical_split,
            onboarding,
            unlock,
            vault_state: VaultState::NeedsOnboarding,
            telegram_session: TelegramSessionState::Disconnected,
            saved_api_id: None,
            onboarding_hold: false,
            reconnecting_telegram: false,
            last_snapshot_at: None,
            backup_in_progress: false,
            engine_status: None,
            ping_seq: 0,
            winfsp_available,
            _event_task: event_task,
        }
    }

    fn handle_engine_event(&mut self, event: EngineEvent, cx: &mut Context<Self>) {
        match event {
            EngineEvent::Status(status) => {
                self.engine_status = Some(status);
                cx.notify();
            }
            EngineEvent::Pong { seq, uptime_ms } => {
                info!(seq, uptime_ms, "Tokio <-> GPUI ping round-trip ok");
                self.transfers.update(cx, |panel, cx| {
                    panel.record_pong(seq, uptime_ms, cx);
                });
            }
            EngineEvent::VaultStateChanged(state) => {
                match &state {
                    VaultState::Locked { channel_title } => {
                        let title = channel_title.clone();
                        self.unlock.update(cx, |view, cx| {
                            view.set_channel_title(title, cx);
                        });
                    }
                    VaultState::Unlocked { .. } => {
                        self.unlock.update(cx, |view, cx| {
                            view.clear_loading(cx);
                        });
                        self.explorer.update(cx, |panel, cx| {
                            panel.refresh(cx);
                        });
                    }
                    VaultState::NeedsOnboarding => {}
                }
                self.vault_state = state;
                cx.notify();
            }
            EngineEvent::TelegramSessionChanged { state, api_id } => {
                let revoked = matches!(state, TelegramSessionState::SessionRevoked);
                let connected = matches!(state, TelegramSessionState::Connected { .. });
                self.telegram_session = state;
                self.saved_api_id = api_id;
                self.unlock.update(cx, |view, cx| {
                    view.set_session_revoked(revoked, cx);
                });
                self.explorer.update(cx, |panel, cx| {
                    panel.set_telegram_connected(connected, cx);
                });
                cx.notify();
            }
            EngineEvent::TelegramAuthUpdated(challenge) => {
                let finished_reconnect = self
                    .onboarding
                    .update(cx, |view, cx| view.on_auth_updated(challenge, cx));
                if finished_reconnect {
                    self.reconnecting_telegram = false;
                    cx.notify();
                }
            }
            EngineEvent::TelegramChannelsListed(channels) => {
                self.onboarding.update(cx, |view, cx| {
                    view.on_channels_listed(channels, cx);
                });
            }
            EngineEvent::VaultInitialized { recovery_key } => {
                self.onboarding_hold = true;
                self.onboarding.update(cx, |view, cx| {
                    view.on_vault_initialized(recovery_key, cx);
                });
                cx.notify();
            }
            EngineEvent::VaultError { message } => {
                if self.onboarding_hold
                    || self.reconnecting_telegram
                    || matches!(self.vault_state, VaultState::NeedsOnboarding)
                {
                    self.onboarding.update(cx, |view, cx| {
                        view.on_error(message, cx);
                    });
                } else {
                    self.unlock.update(cx, |view, cx| {
                        view.on_error(message, cx);
                    });
                }
            }
            EngineEvent::NodesListed { .. } | EngineEvent::TransferFinished { .. } => {
                cx.notify();
            }
            EngineEvent::ExplorerSnapshot {
                parent_id,
                breadcrumbs,
                nodes,
                total_active_nodes,
            } => {
                if let VaultState::Unlocked { channel, .. } = &self.vault_state {
                    self.vault_state = VaultState::Unlocked {
                        channel: channel.clone(),
                        node_count: total_active_nodes,
                    };
                }
                self.explorer.update(cx, |panel, cx| {
                    panel.on_explorer_snapshot(parent_id, breadcrumbs, nodes, cx);
                });
                cx.notify();
            }
            EngineEvent::ThumbnailsLoaded { items } => {
                self.explorer.update(cx, |panel, cx| {
                    panel.on_thumbnails_loaded(items, cx);
                });
            }
            EngineEvent::TransferQueueUpdated { jobs } => {
                self.transfers.update(cx, |panel, cx| {
                    panel.on_queue_updated(jobs, cx);
                });
            }
            EngineEvent::IndexBackupUpdated {
                last_snapshot_at,
                in_progress,
                ..
            } => {
                self.last_snapshot_at = last_snapshot_at;
                self.backup_in_progress = in_progress;
                cx.notify();
            }
            EngineEvent::ChannelSnapshotFound {
                channel_id,
                message_id,
                caption,
            } => {
                self.onboarding.update(cx, |view, cx| {
                    view.on_channel_snapshot_found(channel_id, message_id, caption, cx);
                });
            }
            EngineEvent::SnapshotRestored { .. } => {
                self.onboarding_hold = false;
                self.reconnecting_telegram = false;
                self.onboarding.update(cx, |view, cx| {
                    view.on_snapshot_restored(cx);
                });
                cx.notify();
            }
            EngineEvent::ShutdownComplete => {
                info!("engine shutdown event received by shell");
            }
        }
    }

    fn send_ping(&mut self, cx: &mut Context<Self>) {
        self.ping_seq += 1;
        if let Err(err) = self.engine.send(EngineCommand::Ping { seq: self.ping_seq }) {
            error!(?err, "failed to send ping to core engine");
        }
        cx.notify();
    }

    fn lock_vault(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.engine.send(EngineCommand::LockVault) {
            error!(?err, "failed to lock vault");
        }
        cx.notify();
    }

    fn open_telegram_reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needs_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked { channel: None, .. }
        );
        let saved_api_id = self.saved_api_id;
        self.reconnecting_telegram = true;
        self.onboarding.update(cx, |view, cx| {
            view.enter_reconnect_mode(saved_api_id, needs_channel, window, cx);
        });
        cx.notify();
    }

    fn retry_telegram_connect(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.engine.send(EngineCommand::TelegramReconnect) {
            error!(?err, "failed to trigger Telegram reconnect");
        }
        cx.notify();
    }

    fn render_session_banner(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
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

    fn select_filter(&mut self, filter: ExplorerFilter, cx: &mut Context<Self>) {
        self.explorer.update(cx, |panel, cx| {
            panel.set_filter(filter, cx);
        });
        cx.notify();
    }

    fn filter_icon(filter: ExplorerFilter) -> LucideIcon {
        match filter {
            ExplorerFilter::All => LucideIcon::FolderOpen,
            ExplorerFilter::Photos => LucideIcon::Image,
            ExplorerFilter::Videos => LucideIcon::Video,
            ExplorerFilter::IsoArchives => LucideIcon::Archive,
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                                .on_click(cx.listener(|this, _, _, cx| this.lock_vault(cx))),
                        )
                    })
                    .child(
                        Button::new("topbar-ping-engine")
                            .small()
                            .cursor_pointer()
                            .icon(LucideIcon::RefreshCw)
                            .label(tr(cx, TextKey::ActionTestEngine))
                            .on_click(cx.listener(|this, _, _, cx| this.send_ping(cx))),
                    )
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
                                let engine = Arc::clone(&this.engine);
                                let on_backup = Rc::new(move || {
                                    if let Err(err) = engine.send(EngineCommand::BackupIndexNow) {
                                        error!(?err, "failed to request index backup");
                                    }
                                });
                                open_settings_dialog(
                                    this.last_snapshot_at,
                                    this.backup_in_progress,
                                    on_backup,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_filter = self.explorer.read(cx).filter();
        let nav_title = tr(cx, TextKey::NavSectionTitle);
        let drive_title = tr(cx, TextKey::DrivePanelTitle);
        let drive_letter_label = tr(cx, TextKey::DriveLetterLabel);
        let drive_state_label = tr(cx, TextKey::DriveStatusUnmounted);
        let driver_label = if self.winfsp_available {
            tr(cx, TextKey::DriveStatusReady)
        } else {
            tr(cx, TextKey::DriveStatusDriverMissing)
        };
        let cache_label = tr(cx, TextKey::DriveCacheSummary);
        let cache_value = format_bytes(DEFAULT_CACHE_LIMIT_BYTES);
        let mount_note = tr(cx, TextKey::DriveMountScheduledNote);
        let mount_button = tr(cx, TextKey::ActionUnmountDisabled);

        let mut nav_list = v_flex().gap_1();
        for &filter in ExplorerFilter::ALL {
            let selected = active_filter == filter;
            nav_list = nav_list.child(
                Button::new(filter.element_id())
                    .w_full()
                    .justify_start()
                    .ghost()
                    .cursor_pointer()
                    .selected(selected)
                    .icon(Self::filter_icon(filter))
                    .label(tr(cx, filter.label_key()))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_filter(filter, cx))),
            );
        }

        v_flex()
            .w(px(236.0))
            .flex_shrink_0()
            .h_full()
            .justify_between()
            .p_3()
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child(nav_title),
                    )
                    .child(nav_list),
            )
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(LucideIcon::HardDrive)
                                            .small()
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(drive_title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().primary)
                                    .child(format!("{DEFAULT_DRIVE_LETTER}:")),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{drive_letter_label}: {drive_state_label}")),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Icon::new(if self.winfsp_available {
                                    LucideIcon::Check
                                } else {
                                    LucideIcon::Info
                                })
                                .xsmall()
                                .text_color(
                                    if self.winfsp_available {
                                        cx.theme().success
                                    } else {
                                        cx.theme().warning
                                    },
                                ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(driver_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{cache_label}: {cache_value}")),
                    )
                    .child(
                        Button::new("sidebar-mount-drive")
                            .small()
                            .w_full()
                            .disabled(true)
                            .label(mount_button),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(mount_note),
                    ),
            )
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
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

        let (channel_status, index_status) = match &self.vault_state {
            VaultState::Unlocked {
                channel: Some(ch),
                node_count,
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
                } else if self.last_snapshot_at.is_some() {
                    format!("{} ({node_count} item)", tr(cx, TextKey::StatusIndexSynced))
                } else {
                    format!("{} ({node_count} item)", tr(cx, TextKey::StatusIndexReady))
                };
                (channel_text, index_text)
            }
            VaultState::Unlocked {
                channel: None,
                node_count,
            } => (
                tr(cx, TextKey::StatusChannelLocalOnly).to_owned(),
                format!("{} ({node_count} item)", tr(cx, TextKey::StatusIndexReady)),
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

        StatusBar::new()
            .left(channel_status)
            .left(format!(
                "{}: {bot_count}",
                tr(cx, TextKey::StatusBotPoolCount)
            ))
            .left(index_status)
            .right(engine_text)
    }
}

impl Render for NusaDiskShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.onboarding_hold
            || self.reconnecting_telegram
            || matches!(self.vault_state, VaultState::NeedsOnboarding)
        {
            self.onboarding.clone().into_any_element()
        } else if matches!(self.vault_state, VaultState::Locked { .. }) {
            self.unlock.clone().into_any_element()
        } else {
            let banner = self.render_session_banner(cx);
            v_flex()
                .size_full()
                .min_h_0()
                .when_some(banner, |this, el| this.child(el))
                .child(
                    v_flex().flex_1().min_h_0().w_full().child(
                        v_resizable("workspace-vertical-split")
                            .with_state(&self.vertical_split)
                            .child(
                                resizable_panel().size_range(px(240.0)..px(4000.0)).child(
                                    h_flex()
                                        .size_full()
                                        .min_h_0()
                                        .items_stretch()
                                        .child(self.render_sidebar(cx))
                                        .child(self.explorer.clone()),
                                ),
                            )
                            .child(
                                resizable_panel()
                                    .size(px(140.0))
                                    .size_range(px(72.0)..px(420.0))
                                    .flex_none()
                                    .child(self.transfers.clone()),
                            ),
                    ),
                )
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_top_bar(cx))
            .child(v_flex().flex_1().min_h_0().w_full().child(content))
            .child(self.render_status_bar(cx))
    }
}
