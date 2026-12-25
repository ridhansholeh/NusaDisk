//! Dialog pengaturan bertab (Umum, Drive & Cache, Bot Pool, Keamanan, Tentang),
//! Onboarding Wizard, dan Unlock Screen untuk NusaDisk.

pub mod onboarding;
pub mod unlock;

pub use onboarding::OnboardingView;
pub use unlock::UnlockView;

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, ThemeMode,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputState},
        progress::Progress,
        scroll::ScrollableElement as _,
        switch::Switch,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::{
    APP_VERSION, BotWorkerView, EngineCommand, InstallMode, UpdateState, VfsSettings, Zeroizing,
    detect_install_mode,
};
use nusadisk_shared::{
    Locale, TextKey, apply_nusadisk_theme, current_locale, format_bytes, format_unix_timestamp,
    set_locale, tr, with_placeholder,
};
use nusadisk_vfs::{available_drive_letters, is_winfsp_installed};

const MAX_BOT_WORKERS: usize = 8;
const CACHE_PRESETS_GIB: &[u64] = &[1, 2, 5, 10, 20];
const UPLOAD_CONN_PRESETS: &[usize] = &[1, 2, 3, 4, 6];

type InstallUpdateCallback = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Drive,
    Bots,
    Security,
    About,
}

#[derive(Debug, Clone)]
enum BotFeedback {
    Success(String),
    Warning(String),
    Error(String),
}

/// View stateful untuk dialog Pengaturan bertab sehingga status Bot Pool,
/// cache LRU, backup indeks, pembaruan aplikasi, keamanan, dan pengaturan VFS
/// selalu terbarui secara langsung.
pub struct SettingsDialogView {
    active_tab: SettingsTab,
    vfs_settings: VfsSettings,
    available_drives: Vec<char>,
    cache_used_bytes: u64,
    cache_max_bytes: u64,
    bot_workers: Vec<BotWorkerView>,
    bot_adding: bool,
    pending_clear_bot_form: bool,
    testing_bot_ids: HashSet<String>,
    bot_feedback: Option<BotFeedback>,
    last_snapshot_at: Option<i64>,
    backup_in_progress: bool,
    install_mode: InstallMode,
    update_state: UpdateState,
    volume_label_input: Entity<InputState>,
    bot_name_input: Entity<InputState>,
    bot_token_input: Entity<InputState>,
    bot_api_hash_input: Entity<InputState>,
    old_passphrase_input: Entity<InputState>,
    new_passphrase_input: Entity<InputState>,
    confirm_passphrase_input: Entity<InputState>,
    export_passphrase_input: Entity<InputState>,
    security_feedback: Option<(bool, String)>,
    security_busy: bool,
    revealed_recovery_key: Option<Zeroizing<String>>,
    recovery_copied: bool,
    send_command: Rc<dyn Fn(EngineCommand)>,
    on_clear_cache: Rc<dyn Fn()>,
    on_save_vfs: Rc<dyn Fn(VfsSettings)>,
    on_open_url: Rc<dyn Fn(String)>,
    on_install_ready_update: InstallUpdateCallback,
}

impl SettingsDialogView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        initial_vfs: VfsSettings,
        send_command: Rc<dyn Fn(EngineCommand)>,
        on_clear_cache: Rc<dyn Fn()>,
        on_save_vfs: Rc<dyn Fn(VfsSettings)>,
        on_open_url: Rc<dyn Fn(String)>,
        on_install_ready_update: InstallUpdateCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vol_label = initial_vfs.volume_label.clone();
        let cache_max_bytes = initial_vfs.cache_limit_bytes;
        let volume_label_input = cx.new(|cx| InputState::new(window, cx).default_value(vol_label));
        let mut translated_input = |key, masked| {
            cx.new(|cx| {
                let input = InputState::new(window, cx).masked(masked);
                with_placeholder(input, key, window, cx)
            })
        };
        let bot_name_input = translated_input(TextKey::SettingsBotNamePlaceholder, false);
        let bot_token_input = translated_input(TextKey::SettingsBotTokenPlaceholder, true);
        let bot_api_hash_input = translated_input(TextKey::SettingsBotApiHashPlaceholder, true);
        let old_passphrase_input = translated_input(TextKey::SecurityOldPassphraseLabel, true);
        let new_passphrase_input = translated_input(TextKey::SecurityNewPassphraseLabel, true);
        let confirm_passphrase_input =
            translated_input(TextKey::SecurityConfirmPassphraseLabel, true);
        let export_passphrase_input =
            translated_input(TextKey::SecurityExportRecoveryPassphraseLabel, true);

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
            bot_adding: false,
            pending_clear_bot_form: false,
            testing_bot_ids: HashSet::new(),
            bot_feedback: None,
            last_snapshot_at: None,
            backup_in_progress: false,
            install_mode: detect_install_mode(),
            update_state: UpdateState::Idle,
            volume_label_input,
            bot_name_input,
            bot_token_input,
            bot_api_hash_input,
            old_passphrase_input,
            new_passphrase_input,
            confirm_passphrase_input,
            export_passphrase_input,
            security_feedback: None,
            security_busy: false,
            revealed_recovery_key: None,
            recovery_copied: false,
            send_command,
            on_clear_cache,
            on_save_vfs,
            on_open_url,
            on_install_ready_update,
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

    pub fn set_update_state(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.update_state = state;
        cx.notify();
    }

    pub fn select_about_tab(&mut self, cx: &mut Context<Self>) {
        if self.active_tab == SettingsTab::Security {
            self.revealed_recovery_key = None;
            self.recovery_copied = false;
            self.security_feedback = None;
        }
        self.active_tab = SettingsTab::About;
        cx.notify();
    }

    pub fn clear_sensitive_state(&mut self, cx: &mut Context<Self>) {
        self.revealed_recovery_key = None;
        self.recovery_copied = false;
        self.security_feedback = None;
        self.security_busy = false;
        self.bot_feedback = None;
        cx.notify();
    }

    pub fn on_bot_added(
        &mut self,
        display_name: String,
        warning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.bot_adding = false;
        self.pending_clear_bot_form = true;
        self.bot_feedback = Some(match warning {
            Some(warn_msg) => BotFeedback::Warning(format!(
                "{} ({display_name}): {warn_msg}",
                tr(cx, TextKey::SettingsBotAddedChannelWarning)
            )),
            None => BotFeedback::Success(format!(
                "{} ({display_name}).",
                tr(cx, TextKey::SettingsBotAddedSuccess)
            )),
        });
        cx.notify();
    }

    pub fn on_bot_tested(
        &mut self,
        worker_id: String,
        ok: bool,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.testing_bot_ids.remove(&worker_id);
        let name = self
            .bot_workers
            .iter()
            .find(|b| b.id == worker_id)
            .map(|b| b.display_name.clone())
            .unwrap_or_else(|| "Bot".to_owned());
        self.bot_feedback = Some(if ok {
            BotFeedback::Success(format!(
                "{} ({name}).",
                tr(cx, TextKey::SettingsBotTestSuccess)
            ))
        } else {
            let detail =
                message.unwrap_or_else(|| tr(cx, TextKey::SettingsBotStatusError).to_owned());
            BotFeedback::Error(format!("{name}: {detail}"))
        });
        cx.notify();
    }

    pub fn on_bot_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.bot_adding = false;
        self.bot_feedback = Some(BotFeedback::Error(message));
        cx.notify();
    }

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

    fn save_vfs(&mut self, cx: &mut Context<Self>) {
        let label = self.volume_label_input.read(cx).value().trim().to_owned();
        if !label.is_empty() {
            self.vfs_settings.volume_label = label;
        }
        (self.on_save_vfs)(self.vfs_settings.clone());
        cx.notify();
    }

    fn add_bot(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_adding {
            return;
        }
        let display_name = self.bot_name_input.read(cx).value().trim().to_owned();
        let token = self.bot_token_input.read(cx).value().trim().to_owned();
        let api_hash = self.bot_api_hash_input.read(cx).value().trim().to_owned();
        if let Err(err_key) = validate_bot_add_inputs(&token, &api_hash) {
            self.bot_feedback = Some(BotFeedback::Error(tr(cx, err_key).to_owned()));
            cx.notify();
            return;
        }
        self.bot_adding = true;
        self.bot_feedback = None;
        (self.send_command)(EngineCommand::AddBotWorker {
            display_name,
            token,
            api_hash,
        });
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
            (
                SettingsTab::About,
                LucideIcon::Info,
                tr(cx, TextKey::SettingsTabAbout),
            ),
        ];
        let mut row = h_flex()
            .w_full()
            .flex_none()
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
                        if this.active_tab == SettingsTab::Security && tab != SettingsTab::Security
                        {
                            this.revealed_recovery_key = None;
                            this.recovery_copied = false;
                            this.security_feedback = None;
                        }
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

    fn render_about_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                            .disabled(is_checking)
                            .when(!is_checking, |b| b.cursor_pointer())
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
                                .child(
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
            UpdateState::Error { message } => {
                card = card.child(settings_feedback_box(
                    false,
                    format!("{}: {message}", tr(cx, TextKey::UpdateErrorPrefix)),
                    cx,
                ));
            }
        }

        card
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
                Switch::new("settings-toggle-automount")
                    .checked(auto_mount)
                    .accessibility_label(tr(cx, TextKey::SettingsAutoMountLabel))
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.vfs_settings.auto_mount = *checked;
                        cx.notify();
                    })),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(settings_row(
                        tr(cx, TextKey::SettingsReadOnlyMountLabel),
                        Switch::new("settings-toggle-read-only")
                            .checked(self.vfs_settings.read_only_mount)
                            .accessibility_label(tr(cx, TextKey::SettingsReadOnlyMountLabel))
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.vfs_settings.read_only_mount = *checked;
                                cx.notify();
                            })),
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsReadOnlyMountHint)),
                    ),
            )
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
        let adding = self.bot_adding;
        let active_count = self
            .bot_workers
            .iter()
            .filter(|b| {
                b.enabled && b.connected && b.flood_until.is_none() && b.last_error.is_none()
            })
            .count();
        let total_count = self.bot_workers.len();
        let counter_label = format!(
            "{active_count} {} · {total_count}/{MAX_BOT_WORKERS}",
            tr(cx, TextKey::SettingsBotStatusActive).to_lowercase()
        );

        let mut registered_card = v_flex()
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
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsBotsRegisteredTitle)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(counter_label),
                    ),
            );

        if self.bot_workers.is_empty() {
            registered_card = registered_card.child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .py_2()
                    .child(
                        Icon::new(LucideIcon::Bot)
                            .small()
                            .text_color(cx.theme().muted_foreground)
                            .flex_none(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr(cx, TextKey::SettingsBotsEmpty)),
                    ),
            );
        } else {
            let mut rows = v_flex().w_full();
            for (idx, bot) in self.bot_workers.iter().enumerate() {
                if idx > 0 {
                    rows = rows.child(settings_divider(cx));
                }
                let id_toggle = bot.id.clone();
                let id_test = bot.id.clone();
                let id_remove = bot.id.clone();
                let enabled = bot.enabled;
                let is_testing = self.testing_bot_ids.contains(&bot.id);

                let (dot_color, status_color, status_text) = if is_testing {
                    (
                        cx.theme().primary,
                        cx.theme().primary,
                        tr(cx, TextKey::SettingsBotTestingStatus).to_owned(),
                    )
                } else if !bot.enabled {
                    (
                        cx.theme().muted_foreground,
                        cx.theme().muted_foreground,
                        tr(cx, TextKey::SettingsBotStatusDisabled).to_owned(),
                    )
                } else if bot.flood_until.is_some() {
                    (
                        cx.theme().warning,
                        cx.theme().warning,
                        tr(cx, TextKey::SettingsBotStatusFloodWait).to_owned(),
                    )
                } else if let Some(ref err) = bot.last_error {
                    (
                        cx.theme().danger,
                        cx.theme().danger,
                        format!("{}: {err}", tr(cx, TextKey::SettingsBotStatusError)),
                    )
                } else if bot.connected {
                    if bot.in_flight > 0 {
                        (
                            cx.theme().success,
                            cx.theme().success,
                            format!(
                                "{} · {} {}",
                                tr(cx, TextKey::SettingsBotStatusActive),
                                bot.in_flight,
                                tr(cx, TextKey::SettingsBotActiveDownloads)
                            ),
                        )
                    } else {
                        (
                            cx.theme().success,
                            cx.theme().muted_foreground,
                            tr(cx, TextKey::SettingsBotStatusConnected).to_owned(),
                        )
                    }
                } else {
                    (
                        cx.theme().danger,
                        cx.theme().danger,
                        tr(cx, TextKey::SettingsBotStatusDisconnected).to_owned(),
                    )
                };

                rows = rows.child(
                    h_flex()
                        .w_full()
                        .py_2()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2p5()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().foreground)
                                                .truncate()
                                                .child(bot.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(status_color)
                                                .truncate()
                                                .child(status_text),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .child(
                                    Switch::new(SharedString::from(format!("bot-tog-{}", bot.id)))
                                        .checked(enabled)
                                        .accessibility_label(tr(cx, TextKey::SettingsEnabled))
                                        .on_change(cx.listener(move |this, checked, _, _| {
                                            (this.send_command)(EngineCommand::ToggleBotWorker {
                                                worker_id: id_toggle.clone(),
                                                enabled: *checked,
                                            });
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("bot-test-{}", bot.id)))
                                        .xsmall()
                                        .ghost()
                                        .loading(is_testing)
                                        .disabled(is_testing || adding)
                                        .when(!is_testing && !adding, |b| b.cursor_pointer())
                                        .icon(LucideIcon::RefreshCw)
                                        .tooltip(tr(cx, TextKey::ActionTestBot))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.testing_bot_ids.insert(id_test.clone());
                                            this.bot_feedback = None;
                                            cx.notify();
                                            (this.send_command)(EngineCommand::TestBotWorker {
                                                worker_id: id_test.clone(),
                                            });
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("bot-del-{}", bot.id)))
                                        .xsmall()
                                        .ghost()
                                        .disabled(is_testing)
                                        .when(!is_testing, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Trash)
                                        .tooltip(tr(cx, TextKey::ActionRemoveBot))
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.testing_bot_ids.remove(&id_remove);
                                            (this.send_command)(EngineCommand::RemoveBotWorker {
                                                worker_id: id_remove.clone(),
                                            });
                                        })),
                                ),
                        ),
                );
            }
            registered_card = registered_card.child(rows);
        }

        v_flex()
            .w_full()
            .gap_3()
            .pt_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::SettingsBotsHint)),
            )
            .when_some(self.bot_feedback.as_ref(), |this, feedback| {
                this.child(bot_feedback_box(feedback, cx))
            })
            .child(registered_card)
            .when(can_add, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .p_3p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(cx, TextKey::SettingsBotAddCardTitle)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(tr(cx, TextKey::SettingsBotNameLabel)),
                                        )
                                        .child(Input::new(&self.bot_name_input).small()),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(tr(cx, TextKey::SettingsBotApiHashLabel)),
                                        )
                                        .child(
                                            Input::new(&self.bot_api_hash_input)
                                                .small()
                                                .mask_toggle(),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr(cx, TextKey::SettingsBotTokenLabel)),
                                )
                                .child(Input::new(&self.bot_token_input).small().mask_toggle()),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .pt_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(if adding {
                                            cx.theme().primary
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .child(if adding {
                                            tr(cx, TextKey::SettingsBotAddingHint)
                                        } else {
                                            tr(cx, TextKey::SettingsBotAddAdminNote)
                                        }),
                                )
                                .child(
                                    Button::new("settings-add-bot")
                                        .small()
                                        .primary()
                                        .loading(adding)
                                        .disabled(adding)
                                        .when(!adding, |b| b.cursor_pointer())
                                        .icon(LucideIcon::Plus)
                                        .label(if adding {
                                            tr(cx, TextKey::SettingsBotAddingStatus)
                                        } else {
                                            tr(cx, TextKey::ActionAddBot)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_bot(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .when(!can_add, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .p_2p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().warning)
                        .bg(cx.theme().background)
                        .child(
                            Icon::new(LucideIcon::Info)
                                .small()
                                .text_color(cx.theme().warning)
                                .flex_none(),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(tr(cx, TextKey::SettingsBotLimitReached)),
                        ),
                )
            })
    }

    fn render_security_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

impl Render for SettingsDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_clear_bot_form {
            self.pending_clear_bot_form = false;
            self.bot_name_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.bot_token_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let body = match self.active_tab {
            SettingsTab::General => self.render_general_tab(cx).into_any_element(),
            SettingsTab::Drive => self.render_drive_tab(cx).into_any_element(),
            SettingsTab::Bots => self.render_bots_tab(cx).into_any_element(),
            SettingsTab::Security => self.render_security_tab(cx).into_any_element(),
            SettingsTab::About => self.render_about_tab(cx).into_any_element(),
        };

        v_flex().w_full().gap_1().child(self.render_tabs(cx)).child(
            v_flex()
                .w_full()
                .max_h(px(460.0))
                .overflow_y_scrollbar()
                .pr_4()
                .pb_1()
                .child(body),
        )
    }
}

/// Membuka dialog Pengaturan NusaDisk bertab pada `window` aktif.
pub fn open_settings_dialog(view: Entity<SettingsDialogView>, window: &mut Window, cx: &mut App) {
    let view_on_close = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = tr(cx, TextKey::SettingsDialogTitle);
        let close_label = tr(cx, TextKey::ActionClose);
        let view = view.clone();
        let view_close = view_on_close.clone();

        dialog.w(px(640.0)).title(title).child(view).footer(
            DialogFooter::new().child(
                Button::new("settings-close")
                    .cursor_pointer()
                    .label(close_label)
                    .on_click(move |_, window, cx| {
                        view_close.update(cx, |v, cx| v.clear_sensitive_state(cx));
                        window.close_dialog(cx);
                    }),
            ),
        )
    });
}

fn settings_section_card(title: &'static str, cx: &App) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .gap_3()
        .p_3p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(title),
        )
}

fn settings_divider(cx: &App) -> impl IntoElement {
    div().w_full().h(px(1.0)).bg(cx.theme().border)
}

fn settings_feedback_box(is_success: bool, message: String, cx: &App) -> impl IntoElement {
    let (accent, icon) = if is_success {
        (cx.theme().success, LucideIcon::Check)
    } else {
        (cx.theme().danger, LucideIcon::Info)
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .p_2p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(accent)
        .bg(cx.theme().background)
        .child(Icon::new(icon).small().text_color(accent).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(accent)
                .child(message),
        )
}

fn bot_feedback_box(feedback: &BotFeedback, cx: &App) -> impl IntoElement {
    let (accent, icon, message) = match feedback {
        BotFeedback::Success(msg) => (cx.theme().success, LucideIcon::Check, msg.clone()),
        BotFeedback::Warning(msg) => (cx.theme().warning, LucideIcon::Info, msg.clone()),
        BotFeedback::Error(msg) => (cx.theme().danger, LucideIcon::Info, msg.clone()),
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .p_2p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(accent)
        .bg(cx.theme().background)
        .child(Icon::new(icon).small().text_color(accent).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(accent)
                .child(message),
        )
}

fn validate_bot_add_inputs(token: &str, api_hash: &str) -> Result<(), TextKey> {
    if token.trim().is_empty() {
        return Err(TextKey::SettingsBotTokenRequired);
    }
    if api_hash.trim().is_empty() {
        return Err(TextKey::SettingsBotApiHashRequired);
    }
    Ok(())
}

fn settings_row(label: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(div().flex_none().child(control))
}

fn validate_passphrase_change(old: &str, new: &str, confirm: &str) -> Result<(), TextKey> {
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

fn truncate_release_notes(notes: &str, max_chars: usize) -> String {
    let mut preview: String = notes.chars().take(max_chars).collect();
    if notes.chars().count() > max_chars {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_bot_add_inputs() {
        assert_eq!(
            validate_bot_add_inputs("", "abc123"),
            Err(TextKey::SettingsBotTokenRequired)
        );
        assert_eq!(
            validate_bot_add_inputs("   ", "abc123"),
            Err(TextKey::SettingsBotTokenRequired)
        );
        assert_eq!(
            validate_bot_add_inputs("123:token", ""),
            Err(TextKey::SettingsBotApiHashRequired)
        );
        assert_eq!(
            validate_bot_add_inputs("123:token", "   "),
            Err(TextKey::SettingsBotApiHashRequired)
        );
        assert_eq!(validate_bot_add_inputs("123:token", "abc123"), Ok(()));
    }

    #[gpui_kit::test]
    fn placeholders_follow_the_locale_and_keep_typed_text(cx: &mut gpui_kit::TestAppContext) {
        use nusadisk_shared::t;

        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(
                VfsSettings::default(),
                Rc::new(|_| {}),
                Rc::new(|| {}),
                Rc::new(|_| {}),
                Rc::new(|_| {}),
                Rc::new(|_, _| {}),
                window,
                cx,
            )
        });
        let inputs = view.read_with(cx, |v, _| {
            [
                (&v.bot_name_input, TextKey::SettingsBotNamePlaceholder),
                (&v.bot_token_input, TextKey::SettingsBotTokenPlaceholder),
                (
                    &v.bot_api_hash_input,
                    TextKey::SettingsBotApiHashPlaceholder,
                ),
                (&v.old_passphrase_input, TextKey::SecurityOldPassphraseLabel),
                (&v.new_passphrase_input, TextKey::SecurityNewPassphraseLabel),
                (
                    &v.confirm_passphrase_input,
                    TextKey::SecurityConfirmPassphraseLabel,
                ),
                (
                    &v.export_passphrase_input,
                    TextKey::SecurityExportRecoveryPassphraseLabel,
                ),
            ]
            .map(|(input, key)| (input.clone(), key))
        });
        cx.update(|window, cx| {
            for (input, _) in &inputs {
                input.update(cx, |input, cx| input.set_value("isian", window, cx));
            }
        });

        for locale in [Locale::En, Locale::Id] {
            cx.update(|_, cx| set_locale(locale, cx));
            for (input, key) in &inputs {
                input.read_with(cx, |input, _| {
                    let expected = t(locale, *key);
                    assert_eq!(input.presentation().placeholder().as_ref(), expected);
                    assert_eq!(input.value().as_ref(), "isian");
                });
            }
        }
    }

    #[test]
    fn validates_change_passphrase_inputs() {
        assert_eq!(
            validate_passphrase_change("", "newpass123", "newpass123"),
            Err(TextKey::SecurityPassphraseRequired)
        );
        assert_eq!(
            validate_passphrase_change("oldpass123", "short", "short"),
            Err(TextKey::SecurityPassphraseTooShort)
        );
        assert_eq!(
            validate_passphrase_change("oldpass123", "newpass123", "different123"),
            Err(TextKey::SecurityPassphraseMismatch)
        );
        assert_eq!(
            validate_passphrase_change("oldpass123", "newpass123", "newpass123"),
            Ok(())
        );
    }

    #[test]
    fn truncates_release_notes_with_unicode_ellipsis() {
        assert_eq!(truncate_release_notes("Short note", 20), "Short note");
        let long = "a".repeat(250);
        let truncated = truncate_release_notes(&long, 240);
        assert_eq!(truncated.chars().count(), 241);
        assert!(truncated.ends_with('…'));
        assert!(!truncated.contains("..."));
    }
}
