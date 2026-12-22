//! Dialog pengaturan bertab (Umum, Drive & Cache, Bot Pool, Keamanan),
//! Onboarding Wizard, dan Unlock Screen untuk NusaDisk.

pub mod onboarding;
pub mod unlock;

pub use onboarding::OnboardingView;
pub use unlock::UnlockView;

use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, ThemeMode,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{BotWorkerView, EngineCommand, VfsSettings};
use nusadisk_shared::{
    Locale, TextKey, apply_nusadisk_theme, current_locale, format_bytes, set_locale, tr,
};
use nusadisk_vfs::{available_drive_letters, is_winfsp_installed};

const MAX_BOT_WORKERS: usize = 8;
const CACHE_PRESETS_GIB: &[u64] = &[1, 2, 5, 10, 20];
const UPLOAD_CONN_PRESETS: &[usize] = &[1, 2, 3, 4, 6];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Drive,
    Bots,
    Security,
}

/// View stateful untuk dialog Pengaturan bertab sehingga status Bot Pool,
/// cache LRU, backup indeks, dan pengaturan VFS selalu terbarui secara langsung.
pub struct SettingsDialogView {
    active_tab: SettingsTab,
    vfs_settings: VfsSettings,
    available_drives: Vec<char>,
    cache_used_bytes: u64,
    cache_max_bytes: u64,
    bot_workers: Vec<BotWorkerView>,
    last_snapshot_at: Option<i64>,
    backup_in_progress: bool,
    volume_label_input: Entity<InputState>,
    bot_name_input: Entity<InputState>,
    bot_token_input: Entity<InputState>,
    bot_api_hash_input: Entity<InputState>,
    send_command: Rc<dyn Fn(EngineCommand)>,
    on_clear_cache: Rc<dyn Fn()>,
    on_save_vfs: Rc<dyn Fn(VfsSettings)>,
}

impl SettingsDialogView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        initial_vfs: VfsSettings,
        send_command: Rc<dyn Fn(EngineCommand)>,
        on_clear_cache: Rc<dyn Fn()>,
        on_save_vfs: Rc<dyn Fn(VfsSettings)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vol_label = initial_vfs.volume_label.clone();
        let cache_max_bytes = initial_vfs.cache_limit_bytes;
        let volume_label_input = cx.new(|cx| InputState::new(window, cx).default_value(vol_label));
        let bot_name_ph = tr(cx, TextKey::SettingsBotNamePlaceholder);
        let bot_token_ph = tr(cx, TextKey::SettingsBotTokenPlaceholder);
        let bot_hash_ph = tr(cx, TextKey::SettingsBotApiHashPlaceholder);
        let bot_name_input = cx.new(|cx| InputState::new(window, cx).placeholder(bot_name_ph));
        let bot_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(bot_token_ph)
        });
        let bot_api_hash_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(bot_hash_ph)
        });

        let mut drives = available_drive_letters();
        if !drives.contains(&initial_vfs.drive_letter) {
            drives.insert(0, initial_vfs.drive_letter);
        }

        Self {
            active_tab: SettingsTab::General,
            vfs_settings: initial_vfs,
            available_drives: drives,
            cache_used_bytes: 0,
            cache_max_bytes,
            bot_workers: Vec::new(),
            last_snapshot_at: None,
            backup_in_progress: false,
            volume_label_input,
            bot_name_input,
            bot_token_input,
            bot_api_hash_input,
            send_command,
            on_clear_cache,
            on_save_vfs,
        }
    }

    pub fn set_vfs_settings(&mut self, settings: VfsSettings, cx: &mut Context<Self>) {
        self.cache_max_bytes = settings.cache_limit_bytes;
        if !self.available_drives.contains(&settings.drive_letter) {
            self.available_drives.insert(0, settings.drive_letter);
        }
        self.vfs_settings = settings;
        cx.notify();
    }

    pub fn set_cache_stats(&mut self, used_bytes: u64, max_bytes: u64, cx: &mut Context<Self>) {
        self.cache_used_bytes = used_bytes;
        self.cache_max_bytes = max_bytes;
        cx.notify();
    }

    pub fn set_bot_workers(&mut self, workers: Vec<BotWorkerView>, cx: &mut Context<Self>) {
        self.bot_workers = workers;
        cx.notify();
    }

    pub fn set_backup_status(
        &mut self,
        last_snapshot_at: Option<i64>,
        in_progress: bool,
        cx: &mut Context<Self>,
    ) {
        self.last_snapshot_at = last_snapshot_at;
        self.backup_in_progress = in_progress;
        cx.notify();
    }

    fn save_vfs(&mut self, cx: &mut Context<Self>) {
        let label = self.volume_label_input.read(cx).value().trim().to_owned();
        if !label.is_empty() {
            self.vfs_settings.volume_label = label;
        }
        (self.on_save_vfs)(self.vfs_settings.clone());
        cx.notify();
    }

    fn add_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let display_name = self.bot_name_input.read(cx).value().trim().to_owned();
        let token = self.bot_token_input.read(cx).value().trim().to_owned();
        let api_hash = self.bot_api_hash_input.read(cx).value().trim().to_owned();
        if token.is_empty() || api_hash.is_empty() {
            return;
        }
        (self.send_command)(EngineCommand::AddBotWorker {
            display_name,
            token,
            api_hash,
        });
        self.bot_name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.bot_token_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.bot_api_hash_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = [
            (
                SettingsTab::General,
                LucideIcon::SlidersHorizontal,
                tr(cx, TextKey::SettingsTabGeneral),
            ),
            (
                SettingsTab::Drive,
                LucideIcon::HardDrive,
                tr(cx, TextKey::SettingsTabDrive),
            ),
            (
                SettingsTab::Bots,
                LucideIcon::Bot,
                tr(cx, TextKey::SettingsTabBots),
            ),
            (
                SettingsTab::Security,
                LucideIcon::ShieldCheck,
                tr(cx, TextKey::SettingsTabSecurity),
            ),
        ];
        let mut row = h_flex()
            .w_full()
            .gap_1p5()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().border);
        for (tab, icon, label) in tabs {
            row = row.child(
                Button::new(SharedString::from(format!("settings-tab-{tab:?}")))
                    .small()
                    .ghost()
                    .cursor_pointer()
                    .selected(self.active_tab == tab)
                    .icon(icon)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = tab;
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn render_general_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
            .gap_3p5()
            .pt_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::SettingsDescription)),
            )
            .child(settings_row(
                tr(cx, TextKey::SettingsLanguageLabel),
                h_flex()
                    .gap_2()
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
            .child(settings_row(
                tr(cx, TextKey::SettingsThemeLabel),
                h_flex()
                    .gap_2()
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
                            .on_click(|_, _, cx| apply_nusadisk_theme(ThemeMode::Light, cx)),
                    ),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::SettingsMinimizeToTrayLabel),
                Button::new("settings-toggle-tray")
                    .small()
                    .cursor_pointer()
                    .selected(tray_on)
                    .label(if tray_on {
                        tr(cx, TextKey::SettingsEnabled)
                    } else {
                        tr(cx, TextKey::SettingsDisabled)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.vfs_settings.minimize_to_tray = !this.vfs_settings.minimize_to_tray;
                        this.save_vfs(cx);
                    })),
                cx,
            ))
            .child(settings_row(
                tr(cx, TextKey::SettingsLaunchAtStartupLabel),
                Button::new("settings-toggle-startup")
                    .small()
                    .cursor_pointer()
                    .selected(startup_on)
                    .label(if startup_on {
                        tr(cx, TextKey::SettingsEnabled)
                    } else {
                        tr(cx, TextKey::SettingsDisabled)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.vfs_settings.launch_at_startup = !this.vfs_settings.launch_at_startup;
                        this.save_vfs(cx);
                    })),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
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
            )
    }

    fn render_drive_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let winfsp_ready = is_winfsp_installed();
        let driver_status = if winfsp_ready {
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
                        Icon::new(if winfsp_ready {
                            LucideIcon::Check
                        } else {
                            LucideIcon::Info
                        })
                        .small()
                        .text_color(if winfsp_ready {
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
            .child(settings_row(
                tr(cx, TextKey::SettingsDriveLetterLabel),
                letter_row,
                cx,
            ))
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
                Button::new("settings-toggle-automount")
                    .small()
                    .cursor_pointer()
                    .selected(auto_mount)
                    .label(if auto_mount {
                        tr(cx, TextKey::SettingsEnabled)
                    } else {
                        tr(cx, TextKey::SettingsDisabled)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.vfs_settings.auto_mount = !this.vfs_settings.auto_mount;
                        cx.notify();
                    })),
                cx,
            ))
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

    fn render_bots_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_add = self.bot_workers.len() < MAX_BOT_WORKERS;
        let mut list = v_flex().gap_2();
        if self.bot_workers.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::SettingsBotsEmpty)),
            );
        } else {
            for bot in &self.bot_workers {
                let id_toggle = bot.id.clone();
                let id_test = bot.id.clone();
                let id_remove = bot.id.clone();
                let enabled = bot.enabled;
                let status_text = if !bot.enabled {
                    tr(cx, TextKey::SettingsBotStatusDisabled).to_owned()
                } else if bot.flood_until.is_some() {
                    tr(cx, TextKey::SettingsBotStatusFloodWait).to_owned()
                } else if let Some(ref err) = bot.last_error {
                    format!("{}: {err}", tr(cx, TextKey::SettingsBotStatusError))
                } else if bot.connected {
                    format!(
                        "{} ({})",
                        tr(cx, TextKey::SettingsBotStatusActive),
                        bot.in_flight
                    )
                } else {
                    tr(cx, TextKey::SettingsBotStatusError).to_owned()
                };

                list = list.child(
                    h_flex()
                        .w_full()
                        .p_2p5()
                        .gap_2()
                        .justify_between()
                        .items_center()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .truncate()
                                        .child(bot.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if bot.flood_until.is_some() {
                                            cx.theme().warning
                                        } else if bot.last_error.is_some() {
                                            cx.theme().danger
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .truncate()
                                        .child(status_text),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!("bot-tog-{}", bot.id)))
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .selected(enabled)
                                        .label(if enabled {
                                            tr(cx, TextKey::SettingsEnabled)
                                        } else {
                                            tr(cx, TextKey::SettingsDisabled)
                                        })
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            (this.send_command)(EngineCommand::ToggleBotWorker {
                                                worker_id: id_toggle.clone(),
                                                enabled: !enabled,
                                            });
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("bot-test-{}", bot.id)))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::RefreshCw)
                                        .tooltip(tr(cx, TextKey::ActionTestBot))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            (this.send_command)(EngineCommand::TestBotWorker {
                                                worker_id: id_test.clone(),
                                            });
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("bot-del-{}", bot.id)))
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .icon(LucideIcon::Trash)
                                        .tooltip(tr(cx, TextKey::ActionRemoveBot))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            (this.send_command)(EngineCommand::RemoveBotWorker {
                                                worker_id: id_remove.clone(),
                                            });
                                        })),
                                ),
                        ),
                );
            }
        }

        v_flex()
            .gap_3()
            .pt_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::SettingsBotsHint)),
            )
            .child(div().max_h(px(170.0)).overflow_y_scrollbar().child(list))
            .when(can_add, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(Input::new(&self.bot_name_input))
                        .child(Input::new(&self.bot_token_input))
                        .child(Input::new(&self.bot_api_hash_input))
                        .child(
                            h_flex().w_full().justify_end().child(
                                Button::new("settings-add-bot")
                                    .small()
                                    .primary()
                                    .cursor_pointer()
                                    .icon(LucideIcon::Plus)
                                    .label(tr(cx, TextKey::ActionAddBot))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_bot(window, cx);
                                    })),
                            ),
                        ),
                )
            })
            .when(!can_add, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(tr(cx, TextKey::SettingsBotLimitReached)),
                )
            })
    }

    fn render_security_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let backup_status = if self.backup_in_progress {
            tr(cx, TextKey::SettingsBackupInProgress).to_owned()
        } else if let Some(ts) = self.last_snapshot_at {
            format!("Unix {ts}")
        } else {
            tr(cx, TextKey::SettingsBackupNever).to_owned()
        };
        let send_cmd = self.send_command.clone();
        let backup_in_progress = self.backup_in_progress;

        v_flex()
            .gap_3p5()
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
            .child(settings_row(
                tr(cx, TextKey::SettingsLicenseLabel),
                div()
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().foreground)
                    .child("MIT OR Apache-2.0"),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::SettingsRepoNote)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsWarningNote)),
                    ),
            )
    }
}

impl Render for SettingsDialogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.active_tab {
            SettingsTab::General => self.render_general_tab(cx).into_any_element(),
            SettingsTab::Drive => self.render_drive_tab(cx).into_any_element(),
            SettingsTab::Bots => self.render_bots_tab(cx).into_any_element(),
            SettingsTab::Security => self.render_security_tab(cx).into_any_element(),
        };

        v_flex()
            .w_full()
            .gap_1()
            .child(self.render_tabs(cx))
            .child(body)
    }
}

/// Membuka dialog Pengaturan NusaDisk bertab pada `window` aktif.
pub fn open_settings_dialog(view: Entity<SettingsDialogView>, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = tr(cx, TextKey::SettingsDialogTitle);
        let close_label = tr(cx, TextKey::ActionClose);
        let view = view.clone();

        dialog.w(px(560.0)).title(title).child(view).footer(
            DialogFooter::new().child(
                Button::new("settings-close")
                    .cursor_pointer()
                    .label(close_label)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            ),
        )
    });
}

fn settings_row(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_4()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(control)
}
