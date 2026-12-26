//! Layar **Onboarding Wizard** 4 langkah untuk NusaDisk:
//! 1. Bahasa (`id`/`en`) + disclaimer risiko Telegram & backup 3-2-1
//! 2. Login Telegram MTProto (`api_id`, `api_hash`, pilihan Kode QR atau Nomor HP + OTP/2FA)
//! 3. Pilih atau buat 1 Private Channel Telegram (foto profil otomatis ikon NusaDisk)
//! 4. Buat Master Passphrase & simpan Recovery Key (sekali tampil)

mod steps;

use std::fmt::Write as _;
use std::rc::Rc;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::stepper::{Stepper, StepperItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, img, px, svg,
};
use nusadisk_core::EngineCommand;
use nusadisk_core::telegram::{AuthChallenge, TelegramChannelInfo};
use nusadisk_shared::{TextKey, current_locale, tr};
use qrcodegen::{QrCode, QrCodeEcc};

use crate::localized_error;

const BRAND_MARK_DARK: &str = "brand/nusadisk-mark-dark.svg";
const BRAND_MARK_LIGHT: &str = "brand/nusadisk-mark-light.svg";

type CommandSink = Rc<dyn Fn(EngineCommand)>;
type CompleteCallback = Rc<dyn Fn(&mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginMethod {
    QrCode,
    Phone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthStage {
    Credentials,
    QrPending,
    CodeSent,
    NeedsPassword2fa,
    Authorized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    StartingQr,
    SendingCode,
    VerifyingCode,
    Verifying2fa,
    ListingChannels,
    CreatingChannel,
    CreatingVault,
    RestoringVault,
}

impl PendingAction {
    fn label_key(self) -> TextKey {
        match self {
            Self::StartingQr => TextKey::LoadingStartingQr,
            Self::SendingCode => TextKey::LoadingSendingCode,
            Self::VerifyingCode => TextKey::LoadingVerifyingCode,
            Self::Verifying2fa => TextKey::LoadingVerifying2fa,
            Self::ListingChannels => TextKey::LoadingListingChannels,
            Self::CreatingChannel => TextKey::LoadingCreatingChannel,
            Self::CreatingVault => TextKey::LoadingCreatingVault,
            Self::RestoringVault => TextKey::LoadingRestoringVault,
        }
    }
}

/// Menghasilkan SVG vektor kompak untuk kode QR dengan quiet zone 4 modul.
///
/// Seluruh modul gelap digabung menjadi satu `<path>` agar GPUI dapat
/// merendernya tajam menggunakan `.text_color(gpui_kit::black())`.
fn build_qr_svg(content: &str) -> Result<Vec<u8>, String> {
    let qr = QrCode::encode_text(content, QrCodeEcc::Medium)
        .map_err(|err| format!("failed to encode QR code: {err}"))?;
    let size = qr.size();
    let border = 4;
    let total = size + border * 2;
    let mut path = String::new();
    for y in 0..size {
        for x in 0..size {
            if qr.get_module(x, y) {
                let _ = write!(path, "M{},{}h1v1h-1z", x + border, y + border);
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\"><path d=\"{path}\" fill=\"#000000\"/></svg>"
    )
    .into_bytes())
}

/// View wizard Onboarding 4 langkah yang dikelola sebagai `Entity<OnboardingView>`.
pub struct OnboardingView {
    step: usize,
    reconnect_mode: bool,
    reconnect_needs_channel: bool,
    login_method: LoginMethod,
    auth_stage: AuthStage,
    pending_action: Option<PendingAction>,
    qr_svg_bytes: Option<Vec<u8>>,
    authorized_user: Option<String>,
    password_hint: Option<String>,
    channels: Vec<TelegramChannelInfo>,
    selected_channel: Option<TelegramChannelInfo>,
    found_snapshot: Option<(i64, i64, String)>,
    show_restore_form: bool,
    restore_use_recovery_key: bool,
    recovery_key: Option<String>,
    recovery_saved: bool,
    recovery_copied: bool,
    error_message: Option<String>,

    api_id_input: Entity<InputState>,
    api_hash_input: Entity<InputState>,
    phone_input: Entity<InputState>,
    code_input: Entity<InputState>,
    password_2fa_input: Entity<InputState>,
    channel_title_input: Entity<InputState>,
    passphrase_input: Entity<InputState>,
    passphrase_confirm_input: Entity<InputState>,
    restore_credential_input: Entity<InputState>,

    send_command: CommandSink,
    on_complete: CompleteCallback,
}

impl OnboardingView {
    pub fn new(
        send_command: CommandSink,
        on_complete: CompleteCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let api_id_input = cx.new(|cx| InputState::new(window, cx).placeholder("12345678"));
        let api_hash_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0123456789abcdef…")
                .masked(true)
        });
        let phone_input = cx.new(|cx| InputState::new(window, cx).placeholder("+6281234567890"));
        let code_input = cx.new(|cx| InputState::new(window, cx).placeholder("12345"));
        let password_2fa_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let channel_title_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("NusaDisk Vault")
                .default_value("NusaDisk Vault")
        });
        let passphrase_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let passphrase_confirm_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let restore_credential_input = cx.new(|cx| InputState::new(window, cx).masked(true));

        Self {
            step: 0,
            reconnect_mode: false,
            reconnect_needs_channel: false,
            login_method: LoginMethod::QrCode,
            auth_stage: AuthStage::Credentials,
            pending_action: None,
            qr_svg_bytes: None,
            authorized_user: None,
            password_hint: None,
            channels: Vec::new(),
            selected_channel: None,
            found_snapshot: None,
            show_restore_form: false,
            restore_use_recovery_key: false,
            recovery_key: None,
            recovery_saved: false,
            recovery_copied: false,
            error_message: None,
            api_id_input,
            api_hash_input,
            phone_input,
            code_input,
            password_2fa_input,
            channel_title_input,
            passphrase_input,
            passphrase_confirm_input,
            restore_credential_input,
            send_command,
            on_complete,
        }
    }

    pub fn enter_reconnect_mode(
        &mut self,
        saved_api_id: Option<i32>,
        needs_channel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconnect_mode = true;
        self.reconnect_needs_channel = needs_channel;
        self.step = 1;
        self.login_method = LoginMethod::QrCode;
        self.auth_stage = AuthStage::Credentials;
        self.pending_action = None;
        self.qr_svg_bytes = None;
        self.password_hint = None;
        self.error_message = None;
        self.code_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.password_2fa_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(id) = saved_api_id {
            self.api_id_input
                .update(cx, |s, cx| s.set_value(id.to_string(), window, cx));
        }
        cx.notify();
    }

    pub fn on_auth_updated(&mut self, challenge: AuthChallenge, cx: &mut Context<Self>) -> bool {
        self.error_message = None;
        match challenge {
            AuthChallenge::QrCodeReady { login_url, .. } => {
                self.pending_action = None;
                match build_qr_svg(&login_url) {
                    Ok(svg_bytes) => {
                        self.qr_svg_bytes = Some(svg_bytes);
                        self.auth_stage = AuthStage::QrPending;
                    }
                    Err(err) => {
                        self.qr_svg_bytes = None;
                        self.auth_stage = AuthStage::Credentials;
                        self.error_message = Some(err);
                    }
                }
            }
            AuthChallenge::CodeSent { .. } => {
                self.pending_action = None;
                self.qr_svg_bytes = None;
                self.auth_stage = AuthStage::CodeSent;
            }
            AuthChallenge::PasswordRequired { hint } => {
                self.pending_action = None;
                self.qr_svg_bytes = None;
                self.auth_stage = AuthStage::NeedsPassword2fa;
                self.password_hint = hint;
            }
            AuthChallenge::Authorized { user_display } => {
                self.qr_svg_bytes = None;
                self.auth_stage = AuthStage::Authorized;
                self.authorized_user = Some(user_display);
                if self.reconnect_mode && !self.reconnect_needs_channel {
                    self.pending_action = None;
                    self.reconnect_mode = false;
                    cx.notify();
                    return true;
                }
                self.step = 2;
                self.pending_action = Some(PendingAction::ListingChannels);
                (self.send_command)(EngineCommand::TelegramListChannels);
            }
        }
        cx.notify();
        false
    }

    pub fn on_channels_listed(
        &mut self,
        channels: Vec<TelegramChannelInfo>,
        cx: &mut Context<Self>,
    ) {
        self.pending_action = None;
        self.error_message = None;
        if let Some(first) = channels.first()
            && (self.selected_channel.is_none() || channels.len() == 1)
        {
            self.selected_channel = Some(first.clone());
        }
        self.channels = channels;
        cx.notify();
    }

    pub fn on_vault_initialized(&mut self, recovery_key: String, cx: &mut Context<Self>) {
        self.pending_action = None;
        self.error_message = None;
        self.recovery_key = Some(recovery_key);
        self.recovery_saved = false;
        self.recovery_copied = false;
        self.step = 3;
        cx.notify();
    }

    pub fn on_channel_snapshot_found(
        &mut self,
        channel_id: i64,
        message_id: i64,
        caption: String,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_channel
            .as_ref()
            .is_some_and(|ch| ch.channel_id == channel_id)
        {
            self.found_snapshot = Some((channel_id, message_id, caption));
            cx.notify();
        }
    }

    pub fn on_snapshot_restored(&mut self, cx: &mut Context<Self>) {
        self.pending_action = None;
        self.found_snapshot = None;
        self.show_restore_form = false;
        self.reconnect_mode = false;
        cx.notify();
    }

    fn submit_restore(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let (Some(channel), Some((_, message_id, _))) =
            (self.selected_channel.clone(), self.found_snapshot.as_ref())
        else {
            return;
        };
        let cred = self.restore_credential_input.read(cx).value().to_string();
        if cred.trim().is_empty() {
            self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::RestoringVault);
        let (passphrase, recovery_key) = if self.restore_use_recovery_key {
            (None, Some(cred))
        } else {
            (Some(cred), None)
        };
        (self.send_command)(EngineCommand::RestoreFromSnapshot {
            channel,
            message_id: *message_id,
            passphrase,
            recovery_key,
        });
        cx.notify();
    }

    pub fn on_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.pending_action = None;
        self.error_message = Some(localized_error(current_locale(cx), message));
        cx.notify();
    }

    fn start_qr_login(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let api_id_raw = self.api_id_input.read(cx).value().to_string();
        let api_hash = self.api_hash_input.read(cx).value().to_string();

        let Ok(api_id) = api_id_raw.trim().parse::<i32>() else {
            self.error_message = Some(tr(cx, TextKey::ErrorInvalidApiId).to_owned());
            cx.notify();
            return;
        };
        if api_id <= 0 {
            self.error_message = Some(tr(cx, TextKey::ErrorInvalidApiId).to_owned());
            cx.notify();
            return;
        }
        if api_hash.trim().is_empty() {
            self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.qr_svg_bytes = None;
        self.pending_action = Some(PendingAction::StartingQr);
        (self.send_command)(EngineCommand::TelegramStartQrLogin { api_id, api_hash });
        cx.notify();
    }

    fn cancel_qr_login(&mut self, switch_to_phone: bool, cx: &mut Context<Self>) {
        (self.send_command)(EngineCommand::TelegramCancelQrLogin);
        self.qr_svg_bytes = None;
        self.pending_action = None;
        self.error_message = None;
        self.auth_stage = AuthStage::Credentials;
        if switch_to_phone {
            self.login_method = LoginMethod::Phone;
        }
        cx.notify();
    }

    fn request_code(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let api_id_raw = self.api_id_input.read(cx).value().to_string();
        let api_hash = self.api_hash_input.read(cx).value().to_string();
        let phone = self.phone_input.read(cx).value().to_string();

        let Ok(api_id) = api_id_raw.trim().parse::<i32>() else {
            self.error_message = Some(tr(cx, TextKey::ErrorInvalidApiId).to_owned());
            cx.notify();
            return;
        };
        if api_id <= 0 {
            self.error_message = Some(tr(cx, TextKey::ErrorInvalidApiId).to_owned());
            cx.notify();
            return;
        }
        if api_hash.trim().is_empty() || phone.trim().is_empty() {
            self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::SendingCode);
        (self.send_command)(EngineCommand::TelegramRequestCode {
            api_id,
            api_hash,
            phone,
        });
        cx.notify();
    }

    fn submit_code(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let code = self.code_input.read(cx).value().to_string();
        if code.trim().is_empty() {
            self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::VerifyingCode);
        (self.send_command)(EngineCommand::TelegramSubmitCode { code });
        cx.notify();
    }

    fn submit_2fa(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let password = self.password_2fa_input.read(cx).value().to_string();
        if password.is_empty() {
            self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::Verifying2fa);
        (self.send_command)(EngineCommand::TelegramSubmitPassword { password });
        cx.notify();
    }

    fn refresh_channels(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::ListingChannels);
        (self.send_command)(EngineCommand::TelegramListChannels);
        cx.notify();
    }

    fn create_channel(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let title = self.channel_title_input.read(cx).value().to_string();
        self.error_message = None;
        self.pending_action = Some(PendingAction::CreatingChannel);
        (self.send_command)(EngineCommand::TelegramCreateChannel { title });
        cx.notify();
    }

    fn initialize_vault(&mut self, cx: &mut Context<Self>) {
        if self.pending_action.is_some() {
            return;
        }
        let pass = self.passphrase_input.read(cx).value().to_string();
        let confirm = self.passphrase_confirm_input.read(cx).value().to_string();
        if pass.chars().count() < 8 {
            self.error_message = Some(tr(cx, TextKey::ErrorPassphraseTooShort).to_owned());
            cx.notify();
            return;
        }
        if pass != confirm {
            self.error_message = Some(tr(cx, TextKey::ErrorPassphraseMismatch).to_owned());
            cx.notify();
            return;
        }
        self.error_message = None;
        self.pending_action = Some(PendingAction::CreatingVault);
        (self.send_command)(EngineCommand::InitializeVault {
            passphrase: pass,
            channel: self.selected_channel.clone(),
        });
        cx.notify();
    }
}

impl Render for OnboardingView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let brand_mark = if cx.theme().is_dark() {
            BRAND_MARK_DARK
        } else {
            BRAND_MARK_LIGHT
        };

        let body = match self.step {
            0 => self.render_step_language(cx).into_any_element(),
            1 => self.render_step_telegram(cx).into_any_element(),
            2 => self.render_step_channel(cx).into_any_element(),
            _ => self.render_step_security(cx).into_any_element(),
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .w(px(620.0))
                    .gap_5()
                    .p_6()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .child(
                        h_flex()
                            .gap_3()
                            .child(img(brand_mark).size(px(36.0)))
                            .child(
                                v_flex()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(if self.reconnect_mode {
                                                tr(cx, TextKey::ReconnectTitle)
                                            } else {
                                                tr(cx, TextKey::OnboardingTitle)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(if self.reconnect_mode {
                                                tr(cx, TextKey::ReconnectSubtitle)
                                            } else {
                                                tr(cx, TextKey::OnboardingSubtitle)
                                            }),
                                    ),
                            ),
                    )
                    .when(!self.reconnect_mode, |this| {
                        this.child(
                            Stepper::new("onboarding-stepper")
                                .selected_index(self.step)
                                .item(
                                    StepperItem::new()
                                        .child(tr(cx, TextKey::OnboardingStepLanguage)),
                                )
                                .item(
                                    StepperItem::new()
                                        .child(tr(cx, TextKey::OnboardingStepTelegram)),
                                )
                                .item(
                                    StepperItem::new()
                                        .child(tr(cx, TextKey::OnboardingStepChannel)),
                                )
                                .item(
                                    StepperItem::new()
                                        .child(tr(cx, TextKey::OnboardingStepSecurity)),
                                ),
                        )
                    })
                    .when_some(self.error_message.as_ref(), |this, err| {
                        this.child(Alert::error("onboarding-error", err.clone()))
                    })
                    .when_some(self.pending_action, |this, action| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().muted)
                                .child(Spinner::new().small().color(cx.theme().primary))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().foreground)
                                        .child(tr(cx, action.label_key())),
                                ),
                        )
                    })
                    .child(body),
            )
    }
}

#[cfg(test)]
#[path = "tests/onboarding.rs"]
mod tests;
