//! Shell desktop utama NusaDisk yang menyusun seluruh panel fitur dan
//! menjembatani event asinkron dari `nusadisk-core` (Tokio) ke GPUI.

use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, ThemeMode,
        button::{Button, ButtonVariants as _},
        h_flex,
        status_bar::StatusBar,
        v_flex,
    },
    div, px,
};
use nusadisk_core::{EngineCommand, EngineEvent, EngineHandle, EngineStatus};
use nusadisk_explorer::ExplorerPanel;
use nusadisk_settings::open_settings_dialog;
use nusadisk_shared::{
    ExplorerFilter, TextKey, apply_nusadisk_theme, current_locale, format_bytes, set_locale, tr,
};
use nusadisk_transfers::TransferPanel;
use nusadisk_vfs::{DEFAULT_DRIVE_LETTER, is_winfsp_installed};
use tracing::{error, info};

/// Ukuran cache LRU default (5 GiB).
const DEFAULT_CACHE_LIMIT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Root view aplikasi desktop NusaDisk (dibungkus otomatis oleh `Root` lewat
/// `gpui_kit::open_window`).
pub struct NusaDiskShell {
    engine: EngineHandle,
    explorer: Entity<ExplorerPanel>,
    transfers: Entity<TransferPanel>,
    engine_status: Option<EngineStatus>,
    ping_seq: u64,
    winfsp_available: bool,
    _event_task: Task<()>,
}

impl NusaDiskShell {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let engine = EngineHandle::start().expect("nusadisk-core Tokio engine must start");
        let events = engine.events();
        let explorer = cx.new(ExplorerPanel::new);
        let transfers = cx.new(TransferPanel::new);
        let winfsp_available = is_winfsp_installed();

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
                    .child(
                        div()
                            .p_1p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().primary)
                            .child(
                                Icon::new(LucideIcon::HardDrive)
                                    .small()
                                    .text_color(cx.theme().primary_foreground),
                            ),
                    )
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
                    .child(
                        Button::new("topbar-ping-engine")
                            .small()
                            .icon(LucideIcon::RefreshCw)
                            .label(tr(cx, TextKey::ActionTestEngine))
                            .on_click(cx.listener(|this, _, _, cx| this.send_ping(cx))),
                    )
                    .child(
                        Button::new("topbar-toggle-locale")
                            .small()
                            .ghost()
                            .icon(LucideIcon::Globe)
                            .label(locale.code())
                            .tooltip(tr(cx, TextKey::ActionSwitchLanguage))
                            .on_click(move |_, _, cx| set_locale(locale.toggle(), cx)),
                    )
                    .child(
                        Button::new("topbar-toggle-theme")
                            .small()
                            .ghost()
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
                            .icon(LucideIcon::Settings)
                            .tooltip(tr(cx, TextKey::ActionSettings))
                            .on_click(|_, window, cx| open_settings_dialog(window, cx)),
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

        StatusBar::new()
            .left(tr(cx, TextKey::StatusChannelDisconnected))
            .left(format!(
                "{}: {bot_count}",
                tr(cx, TextKey::StatusBotPoolCount)
            ))
            .left(tr(cx, TextKey::StatusIndexPending))
            .right(engine_text)
    }
}

impl Render for NusaDiskShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_top_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.render_sidebar(cx))
                    .child(self.explorer.clone()),
            )
            .child(self.transfers.clone())
            .child(self.render_status_bar(cx))
    }
}
