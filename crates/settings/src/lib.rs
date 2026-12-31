//! Dialog pengaturan bertab (Umum, Drive & Cache, Backup, Bot Pool, Keamanan, Tentang),
//! Onboarding Wizard, dan Unlock Screen untuk NusaDisk.

pub mod onboarding;
mod tabs;
pub mod unlock;

pub use onboarding::OnboardingView;
pub use unlock::UnlockView;

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div, px,
};
use nusadisk_core::db::BackupFolder;
use nusadisk_core::security::SECRET_STORE_UNAVAILABLE;
use nusadisk_core::sync::{SyncActivation, SyncStatus};
use nusadisk_core::{
    BotWorkerView, EngineCommand, InstallMode, UpdateFailure, UpdateState, VfsSettings, Zeroizing,
    detect_install_mode,
};
use nusadisk_shared::{Locale, TextKey, current_locale, t, tr, with_placeholder};
use nusadisk_vfs::available_drive_letters;

const MAX_BOT_WORKERS: usize = 8;
const CACHE_PRESETS_GIB: &[u64] = &[1, 2, 5, 10, 20];
const UPLOAD_CONN_PRESETS: &[usize] = &[1, 2, 3, 4, 6];

/// Menerjemahkan galat engine yang harus ditindaklanjuti pengguna; lainnya apa adanya.
fn localized_error(locale: Locale, message: String) -> String {
    if message.contains(SECRET_STORE_UNAVAILABLE) {
        return t(locale, TextKey::ErrorSecretStoreUnavailable).to_owned();
    }
    message
}

/// Penyebab pembaruan gagal, beserta awalannya, dalam bahasa pengguna.
pub fn update_failure_text(locale: Locale, failure: UpdateFailure) -> String {
    let reason = match failure {
        UpdateFailure::Network => TextKey::UpdateFailureNetwork,
        UpdateFailure::IncompleteRelease => TextKey::UpdateFailureIncompleteRelease,
        UpdateFailure::Unverified => TextKey::UpdateFailureUnverified,
        UpdateFailure::Storage => TextKey::UpdateFailureStorage,
        UpdateFailure::Unsupported => TextKey::UpdateFailureUnsupported,
    };
    let prefix = t(locale, TextKey::UpdateErrorPrefix);
    format!("{prefix}: {}", t(locale, reason))
}

type InstallUpdateCallback = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Drive,
    Backup,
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
    backup_folders: Vec<BackupFolder>,
    backup_scanning: bool,
    backup_error: Option<TextKey>,
    /// Folder yang menunggu persetujuan sebelum berhenti dicadangkan.
    backup_stopping: Option<String>,
    mounted_drive: Rc<dyn Fn() -> Option<PathBuf>>,
    sync_status: SyncStatus,
    sync_activation: Option<SyncActivation>,
    /// Menunggu persetujuan sebelum mengaktifkan atau bergabung.
    sync_confirming: bool,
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
    /// Hanya di Linux: tanpa penginstal, menunya ditambahkan dari sini.
    on_add_to_app_menu: Option<fn() -> Result<(), String>>,
    app_menu_result: Option<Result<(), String>>,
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
            backup_folders: Vec::new(),
            backup_scanning: false,
            backup_error: None,
            backup_stopping: None,
            mounted_drive: Rc::new(|| None),
            sync_status: SyncStatus::default(),
            sync_activation: None,
            sync_confirming: false,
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
            on_add_to_app_menu: None,
            app_menu_result: None,
        }
    }

    pub fn on_add_to_app_menu(mut self, handler: fn() -> Result<(), String>) -> Self {
        self.on_add_to_app_menu = Some(handler);
        self
    }

    /// Cara mengetahui letak drive NusaDisk, yang tidak boleh dicadangkan.
    pub fn mounted_drive(mut self, drive: Rc<dyn Fn() -> Option<PathBuf>>) -> Self {
        self.mounted_drive = drive;
        self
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
        self.sync_activation = None;
        self.sync_confirming = false;
        self.backup_error = None;
        self.backup_stopping = None;
        cx.notify();
    }

    /// Pengaturan tetap bisa dibuka dari layar kunci, termasuk untuk menampilkan
    /// Recovery Key; passphrase yang sudah diketik tidak boleh tertinggal.
    pub fn on_vault_locked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [
            &self.old_passphrase_input,
            &self.new_passphrase_input,
            &self.confirm_passphrase_input,
            &self.export_passphrase_input,
        ] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.clear_sensitive_state(cx);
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
                SettingsTab::Backup,
                LucideIcon::FolderSync,
                tr(cx, TextKey::SettingsTabBackup),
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
            SettingsTab::Backup => self.render_backup_tab(cx).into_any_element(),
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

#[cfg(test)]
#[path = "tests/lib.rs"]
mod tests;
