//! Sidebar: filter, ringkasan vault, dan status drive.

use std::path::MAIN_SEPARATOR;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button;
use gpui_kit::{FontWeight, div};
use nusadisk_shared::{ExplorerFilter, current_locale, format_bytes};
use nusadisk_vfs::MountState;

use super::drive::mount_error_text;
use super::*;

impl NusaDiskShell {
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
            ExplorerFilter::Trash => LucideIcon::Trash,
        }
    }

    /// Kartu ringkasan vault di sidebar (hanya saat vault terbuka).
    fn render_vault_summary(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let VaultState::Unlocked { stats, .. } = &self.vault_state else {
            return None;
        };
        let row = |label: &'static str, value: String| {
            h_flex()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(div().text_color(cx.theme().muted_foreground).child(label))
                .child(div().text_color(cx.theme().foreground).child(value))
        };
        let count_and_size =
            |count: usize, bytes: u64| format!("{count} · {}", format_bytes(bytes));

        Some(
            v_flex()
                .gap_1()
                .p_3()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr(cx, TextKey::VaultSummaryTitle)),
                )
                .child(row(
                    tr(cx, TextKey::VaultStatActiveFiles),
                    count_and_size(stats.active_file_count, stats.active_logical_bytes),
                ))
                .child(row(
                    tr(cx, TextKey::VaultStatFolders),
                    stats.active_folder_count.to_string(),
                ))
                .child(row(
                    tr(cx, TextKey::VaultStatTelegramStored),
                    format_bytes(stats.telegram_stored_bytes),
                ))
                .when(stats.dedup_saved_bytes > 0, |this| {
                    this.child(div().pl_2().text_xs().text_color(cx.theme().success).child(
                        format!(
                            "{} {} (dedup)",
                            tr(cx, TextKey::VaultStatDedupSaved),
                            format_bytes(stats.dedup_saved_bytes)
                        ),
                    ))
                })
                .when(stats.trash_file_count > 0, |this| {
                    this.child(row(
                        tr(cx, TextKey::VaultStatTrash),
                        count_and_size(stats.trash_file_count, stats.trash_logical_bytes),
                    ))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr(cx, TextKey::VaultStatCloudNote)),
                ),
        )
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_filter = self.explorer.read(cx).filter();
        let nav_title = tr(cx, TextKey::NavSectionTitle);
        let drive_title = tr(cx, TextKey::DrivePanelTitle);
        let drive_letter_label = tr(cx, TextKey::DriveLetterLabel);
        let (mount_state, cache_stats) = self
            .vfs
            .lock()
            .map(|v| (v.state().clone(), v.cache_stats()))
            .unwrap_or_default();
        let is_mounted = matches!(mount_state, MountState::Mounted { .. });
        let has_channel = matches!(
            &self.vault_state,
            VaultState::Unlocked {
                channel: Some(_),
                ..
            }
        );
        let can_mount = self.drive_available && has_channel;
        let drive_root = match &mount_state {
            MountState::Mounted { root, .. } => root.clone(),
            _ => default_root(self.vfs_settings.drive_letter),
        };
        let drive_name = drive_label(&drive_root);
        let drive_state_label = match &mount_state {
            MountState::Mounted { .. } => tr(cx, TextKey::DriveStatusMounted).to_owned(),
            MountState::Mounting => tr(cx, TextKey::DriveStatusMounting).to_owned(),
            MountState::Unmounted => tr(cx, TextKey::DriveStatusUnmounted).to_owned(),
            MountState::Error(err) => mount_error_text(current_locale(cx), err),
        };
        let driver_label = if self.drive_available {
            tr(cx, TextKey::DriveStatusReady)
        } else {
            tr(cx, TextKey::DriveStatusDriverMissing)
        };
        let cache_label = tr(cx, TextKey::DriveCacheUsed);
        let cache_value = format!(
            "{} / {}",
            format_bytes(cache_stats.used_bytes),
            format_bytes(
                cache_stats
                    .max_bytes
                    .max(self.vfs_settings.cache_limit_bytes)
            ),
        );
        let mount_note = if !self.drive_available {
            tr(cx, TextKey::DriveDriverInstallHint)
        } else if !has_channel {
            tr(cx, TextKey::DriveNeedsUnlockNote)
        } else {
            // Mode drive yang terpasang, atau mode yang akan dipakai nanti.
            let read_only = match &mount_state {
                MountState::Mounted { read_only, .. } => *read_only,
                _ => self.vfs_settings.read_only_mount,
            };
            tr(
                cx,
                if read_only {
                    TextKey::DriveReadonlyBadge
                } else {
                    TextKey::DriveReadWriteBadge
                },
            )
        };
        let mount_button = if is_mounted {
            tr(cx, TextKey::ActionUnmountDrive)
        } else {
            tr(cx, TextKey::ActionMountDrive)
        };

        let mut nav_list = v_flex().gap_1();
        for &filter in ExplorerFilter::ALL {
            if filter == ExplorerFilter::Trash {
                nav_list =
                    nav_list.child(div().my_1().mx_2().h(px(1.0)).bg(cx.theme().sidebar_border));
            }
            let selected = active_filter == filter;
            let label = if filter == ExplorerFilter::Trash && self.trash_count > 0 {
                format!("{} ({})", tr(cx, filter.label_key()), self.trash_count)
            } else {
                tr(cx, filter.label_key()).to_owned()
            };
            nav_list = nav_list.child(
                Button::new(filter.element_id())
                    .w_full()
                    .justify_start()
                    .ghost()
                    .cursor_pointer()
                    .selected(selected)
                    .icon(Self::filter_icon(filter))
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.select_filter(filter, cx))),
            );
        }

        v_flex()
            .w(px(236.0))
            .flex_shrink_0()
            .h_full()
            .gap_3()
            .p_3()
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .child(
                // Bagian ini yang di-scroll saat jendela pendek, agar kartu
                // Virtual Drive di bawahnya selalu terlihat.
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .gap_2()
                        .child(
                            div()
                                .px_2()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(nav_title),
                        )
                        .child(nav_list)
                        .children(self.render_vault_summary(cx))
                        .overflow_y_scrollbar(),
                ),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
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
                                    .child(drive_name.clone()),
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
                                Icon::new(if self.drive_available {
                                    LucideIcon::Check
                                } else {
                                    LucideIcon::Info
                                })
                                .xsmall()
                                .text_color(
                                    if self.drive_available {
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
                            .when(is_mounted, |b| b.outline())
                            .when(!is_mounted, |b| b.primary())
                            .disabled(!is_mounted && !can_mount)
                            .when(is_mounted || can_mount, |b| b.cursor_pointer())
                            .icon(if is_mounted {
                                LucideIcon::Unplug
                            } else {
                                LucideIcon::HardDrive
                            })
                            .label(mount_button)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.press_mount_button(window, cx);
                            })),
                    )
                    .when(is_mounted, |this| {
                        this.child(
                            Button::new("sidebar-open-drive")
                                .xsmall()
                                .w_full()
                                .ghost()
                                .cursor_pointer()
                                .icon(LucideIcon::ExternalLink)
                                .label(format!(
                                    "{} {drive_name}{MAIN_SEPARATOR}",
                                    tr(cx, TextKey::ActionOpenDrive)
                                ))
                                .on_click(move |_, _, _| {
                                    open_path(&drive_root);
                                }),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(mount_note),
                    )
                    .children(self.render_drive_backlog(cx)),
            )
    }
}
