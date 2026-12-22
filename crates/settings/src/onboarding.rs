//! Layar **Onboarding Wizard** 4 langkah untuk NusaDisk:
//! 1. Bahasa (`id`/`en`) + disclaimer risiko Telegram & backup 3-2-1
//! 2. Login Telegram MTProto (`api_id`, `api_hash`, pilihan Kode QR atau Nomor HP + OTP/2FA)
//! 3. Pilih atau buat 1 Private Channel Telegram (foto profil otomatis ikon NusaDisk)
//! 4. Buat Master Passphrase & simpan Recovery Key (sekali tampil)

use std::fmt::Write as _;
use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, Render, Styled as _, Window,
    assets::IconName as LucideIcon,
    black,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState},
        spinner::Spinner,
        stepper::{Stepper, StepperItem},
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px, svg, white,
};
use nusadisk_core::{
    EngineCommand,
    telegram::{AuthChallenge, TelegramChannelInfo},
};
use nusadisk_shared::{Locale, TextKey, current_locale, set_locale, tr};
use qrcodegen::{QrCode, QrCodeEcc};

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
        self.error_message = Some(message);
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

    fn render_step_language(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = current_locale(cx);
        v_flex()
            .gap_4()
            .child(
                Alert::warning(
                    "onboarding-disclaimer",
                    tr(cx, TextKey::OnboardingDisclaimerBody),
                )
                .title(tr(cx, TextKey::OnboardingDisclaimerTitle)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::SettingsLanguageLabel)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("onboard-lang-id")
                                    .selected(locale == Locale::Id)
                                    .label(Locale::Id.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::Id, cx)),
                            )
                            .child(
                                Button::new("onboard-lang-en")
                                    .selected(locale == Locale::En)
                                    .label(Locale::En.display_name())
                                    .on_click(|_, _, cx| set_locale(Locale::En, cx)),
                            ),
                    ),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("onboard-step0-next")
                        .primary()
                        .label(tr(cx, TextKey::ActionNext))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step = 1;
                            this.error_message = None;
                            cx.notify();
                        })),
                ),
            )
    }

    fn render_step_telegram(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.pending_action.is_some();
        let mut content = v_flex().gap_3().child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr(cx, TextKey::OnboardingTelegramHint)),
        );

        match self.auth_stage {
            AuthStage::Credentials => {
                let is_qr = self.login_method == LoginMethod::QrCode;
                content =
                    content
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("onboard-login-mode-qr")
                                        .flex_1()
                                        .outline()
                                        .disabled(busy)
                                        .selected(is_qr)
                                        .icon(LucideIcon::QrCode)
                                        .label(tr(cx, TextKey::OnboardingLoginMethodQr))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.login_method = LoginMethod::QrCode;
                                            this.error_message = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("onboard-login-mode-phone")
                                        .flex_1()
                                        .outline()
                                        .disabled(busy)
                                        .selected(!is_qr)
                                        .icon(LucideIcon::Smartphone)
                                        .label(tr(cx, TextKey::OnboardingLoginMethodPhone))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.login_method = LoginMethod::Phone;
                                            this.error_message = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(field_row(
                            tr(cx, TextKey::OnboardingApiIdLabel),
                            Input::new(&self.api_id_input),
                            cx,
                        ))
                        .child(field_row(
                            tr(cx, TextKey::OnboardingApiHashLabel),
                            Input::new(&self.api_hash_input).mask_toggle(),
                            cx,
                        ))
                        .when(!is_qr, |this| {
                            this.child(field_row(
                                tr(cx, TextKey::OnboardingPhoneLabel),
                                Input::new(&self.phone_input),
                                cx,
                            ))
                        })
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .child(if self.reconnect_mode {
                                    div().into_any_element()
                                } else {
                                    Button::new("onboard-skip-telegram")
                                        .ghost()
                                        .disabled(busy)
                                        .label(tr(cx, TextKey::OnboardingSkipTelegram))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.step = 3;
                                            this.error_message = None;
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                })
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(if self.reconnect_mode {
                                            Button::new("onboard-reconnect-cancel")
                                                .outline()
                                                .disabled(busy)
                                                .label(tr(cx, TextKey::OnboardingCancelQr))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    (this.send_command)(
                                                        EngineCommand::TelegramCancelQrLogin,
                                                    );
                                                    this.reconnect_mode = false;
                                                    this.error_message = None;
                                                    (this.on_complete)(cx);
                                                    cx.notify();
                                                }))
                                        } else {
                                            Button::new("onboard-step1-back")
                                                .outline()
                                                .disabled(busy)
                                                .label(tr(cx, TextKey::ActionBack))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.step = 0;
                                                    cx.notify();
                                                }))
                                        })
                                        .child(if is_qr {
                                            Button::new("onboard-start-qr")
                                                .primary()
                                                .icon(LucideIcon::QrCode)
                                                .loading(
                                                    self.pending_action
                                                        == Some(PendingAction::StartingQr),
                                                )
                                                .label(tr(cx, TextKey::OnboardingShowQr))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_qr_login(cx)
                                                }))
                                        } else {
                                            Button::new("onboard-send-code")
                                                .primary()
                                                .loading(
                                                    self.pending_action
                                                        == Some(PendingAction::SendingCode),
                                                )
                                                .label(tr(cx, TextKey::OnboardingSendCode))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.request_code(cx)
                                                }))
                                        }),
                                ),
                        );
            }
            AuthStage::QrPending => {
                content = content
                    .when_some(self.qr_svg_bytes.as_ref(), |this, qr_bytes| {
                        this.child(
                            v_flex().w_full().items_center().py_1().child(
                                div()
                                    .p_3()
                                    .rounded(cx.theme().radius_lg)
                                    .bg(white())
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        svg().data(qr_bytes).size(px(208.0)).text_color(black()),
                                    ),
                            ),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(tr(cx, TextKey::OnboardingQrInstructions)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .justify_center()
                            .py_1()
                            .child(Spinner::new().small().color(cx.theme().primary))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::OnboardingQrWaiting)),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(
                                Button::new("onboard-cancel-qr")
                                    .outline()
                                    .label(tr(cx, TextKey::OnboardingCancelQr))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_qr_login(false, cx);
                                    })),
                            )
                            .child(
                                Button::new("onboard-qr-switch-phone")
                                    .ghost()
                                    .icon(LucideIcon::Smartphone)
                                    .label(tr(cx, TextKey::OnboardingSwitchToPhone))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_qr_login(true, cx);
                                    })),
                            ),
                    );
            }
            AuthStage::CodeSent => {
                content = content
                    .child(field_row(
                        tr(cx, TextKey::OnboardingCodeLabel),
                        Input::new(&self.code_input),
                        cx,
                    ))
                    .child(
                        h_flex().justify_end().gap_2().child(
                            Button::new("onboard-verify-code")
                                .primary()
                                .loading(self.pending_action == Some(PendingAction::VerifyingCode))
                                .label(tr(cx, TextKey::OnboardingVerifyCode))
                                .on_click(cx.listener(|this, _, _, cx| this.submit_code(cx))),
                        ),
                    );
            }
            AuthStage::NeedsPassword2fa => {
                let hint_text = self
                    .password_hint
                    .as_deref()
                    .map(|h| format!("{} ({h})", tr(cx, TextKey::OnboardingPassword2faLabel)))
                    .unwrap_or_else(|| tr(cx, TextKey::OnboardingPassword2faLabel).to_owned());
                content = content
                    .child(field_row(
                        hint_text,
                        Input::new(&self.password_2fa_input).mask_toggle(),
                        cx,
                    ))
                    .child(
                        h_flex().justify_end().gap_2().child(
                            Button::new("onboard-verify-2fa")
                                .primary()
                                .loading(self.pending_action == Some(PendingAction::Verifying2fa))
                                .label(tr(cx, TextKey::OnboardingVerify2fa))
                                .on_click(cx.listener(|this, _, _, cx| this.submit_2fa(cx))),
                        ),
                    );
            }
            AuthStage::Authorized => {
                let user = self.authorized_user.as_deref().unwrap_or("Telegram");
                content = content
                    .child(Alert::success("onboard-auth-ok", format!("{user} ✓")))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("onboard-auth-next")
                                .primary()
                                .disabled(busy)
                                .label(tr(cx, TextKey::ActionNext))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step = 2;
                                    cx.notify();
                                })),
                        ),
                    );
            }
        }
        content
    }

    fn render_step_channel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.pending_action.is_some();
        let mut list = v_flex().gap_1p5();
        if self.channels.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::OnboardingNoChannelsYet)),
            );
        } else {
            for ch in &self.channels {
                let is_selected = self
                    .selected_channel
                    .as_ref()
                    .is_some_and(|sel| sel.channel_id == ch.channel_id);
                let ch_clone = ch.clone();
                let id_str = format!("onboard-ch-{}", ch.channel_id);
                list = list.child(
                    Button::new(gpui_kit::SharedString::from(id_str))
                        .w_full()
                        .justify_start()
                        .outline()
                        .disabled(busy)
                        .selected(is_selected)
                        .icon(LucideIcon::HardDrive)
                        .label(ch.title.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_channel = Some(ch_clone.clone());
                            this.found_snapshot = None;
                            this.show_restore_form = false;
                            (this.send_command)(EngineCommand::TelegramSelectChannel {
                                channel: ch_clone.clone(),
                            });
                            (this.send_command)(EngineCommand::CheckChannelSnapshot {
                                channel: ch_clone.clone(),
                            });
                            cx.notify();
                        })),
                );
            }
        }

        v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::OnboardingChannelHint)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().flex_1().child(field_row(
                        tr(cx, TextKey::OnboardingChannelTitleLabel),
                        Input::new(&self.channel_title_input),
                        cx,
                    )))
                    .child(
                        Button::new("onboard-create-channel")
                            .primary()
                            .loading(self.pending_action == Some(PendingAction::CreatingChannel))
                            .label(tr(cx, TextKey::OnboardingCreateChannel))
                            .on_click(cx.listener(|this, _, _, cx| this.create_channel(cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::OnboardingChannelAvatarNote)),
            )
            .child(list)
            .when_some(self.found_snapshot.as_ref(), |this, (_, _, _caption)| {
                let restore_label = if self.restore_use_recovery_key {
                    tr(cx, TextKey::UnlockRecoveryLabel)
                } else {
                    tr(cx, TextKey::UnlockPassphraseLabel)
                };
                let toggle_label = if self.restore_use_recovery_key {
                    tr(cx, TextKey::UnlockUsePassphrase)
                } else {
                    tr(cx, TextKey::UnlockUseRecoveryKey)
                };
                this.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().primary)
                        .bg(cx.theme().muted)
                        .child(
                            Alert::info(
                                "onboard-snapshot-found",
                                tr(cx, TextKey::OnboardingSnapshotFoundBody),
                            )
                            .title(tr(cx, TextKey::OnboardingSnapshotFoundTitle)),
                        )
                        .when(!self.show_restore_form, |box_el| {
                            box_el.child(
                                h_flex().justify_end().child(
                                    Button::new("onboard-open-restore")
                                        .small()
                                        .primary()
                                        .disabled(busy)
                                        .label(tr(cx, TextKey::OnboardingRestoreVault))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_restore_form = true;
                                            cx.notify();
                                        })),
                                ),
                            )
                        })
                        .when(self.show_restore_form, |box_el| {
                            box_el
                                .child(field_row(
                                    restore_label,
                                    Input::new(&self.restore_credential_input).mask_toggle(),
                                    cx,
                                ))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .child(
                                            Button::new("onboard-restore-toggle")
                                                .xsmall()
                                                .ghost()
                                                .disabled(busy)
                                                .label(toggle_label)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.restore_use_recovery_key =
                                                        !this.restore_use_recovery_key;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("onboard-restore-submit")
                                                .small()
                                                .primary()
                                                .loading(
                                                    self.pending_action
                                                        == Some(PendingAction::RestoringVault),
                                                )
                                                .label(tr(cx, TextKey::OnboardingRestoreSubmit))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_restore(cx)
                                                })),
                                        ),
                                )
                        }),
                )
            })
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("onboard-refresh-channels")
                            .ghost()
                            .icon(LucideIcon::RefreshCw)
                            .loading(self.pending_action == Some(PendingAction::ListingChannels))
                            .label(tr(cx, TextKey::OnboardingRefreshChannels))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_channels(cx))),
                    )
                    .child(
                        Button::new("onboard-step2-next")
                            .primary()
                            .disabled(busy)
                            .label(if self.reconnect_mode {
                                tr(cx, TextKey::ActionEnterWorkspace)
                            } else {
                                tr(cx, TextKey::ActionNext)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.reconnect_mode {
                                    this.reconnect_mode = false;
                                    this.reconnect_needs_channel = false;
                                    this.error_message = None;
                                    (this.on_complete)(cx);
                                } else {
                                    this.step = 3;
                                    this.error_message = None;
                                }
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_step_security(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(recovery_key) = &self.recovery_key {
            let rk_copy = recovery_key.clone();
            let copy_label = if self.recovery_copied {
                tr(cx, TextKey::ActionCopied)
            } else {
                tr(cx, TextKey::ActionCopyRecoveryKey)
            };
            let on_complete = self.on_complete.clone();
            return v_flex()
                .gap_3()
                .child(
                    Alert::warning(
                        "onboard-recovery-warning",
                        tr(cx, TextKey::OnboardingRecoveryBody),
                    )
                    .title(tr(cx, TextKey::OnboardingRecoveryTitle)),
                )
                .child(
                    div()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(recovery_key.clone()),
                )
                .child(
                    h_flex().gap_2().child(
                        Button::new("onboard-copy-rk")
                            .outline()
                            .icon(LucideIcon::Copy)
                            .label(copy_label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(rk_copy.clone()));
                                this.recovery_copied = true;
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    Checkbox::new("onboard-rk-confirm")
                        .label(tr(cx, TextKey::OnboardingRecoveryConfirm))
                        .checked(self.recovery_saved)
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.recovery_saved = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    h_flex().justify_end().child(
                        Button::new("onboard-enter-workspace")
                            .primary()
                            .disabled(!self.recovery_saved)
                            .label(tr(cx, TextKey::ActionEnterWorkspace))
                            .on_click(move |_, _, cx| (on_complete)(cx)),
                    ),
                );
        }

        let busy = self.pending_action.is_some();
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(cx, TextKey::OnboardingPassphraseHint)),
            )
            .child(field_row(
                tr(cx, TextKey::OnboardingPassphraseLabel),
                Input::new(&self.passphrase_input).mask_toggle(),
                cx,
            ))
            .child(field_row(
                tr(cx, TextKey::OnboardingPassphraseConfirmLabel),
                Input::new(&self.passphrase_confirm_input).mask_toggle(),
                cx,
            ))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("onboard-step3-back")
                            .outline()
                            .disabled(busy)
                            .label(tr(cx, TextKey::ActionBack))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.step = 1;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("onboard-create-vault")
                            .primary()
                            .loading(self.pending_action == Some(PendingAction::CreatingVault))
                            .label(tr(cx, TextKey::OnboardingCreateVault))
                            .on_click(cx.listener(|this, _, _, cx| this.initialize_vault(cx))),
                    ),
            )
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

fn field_row(
    label: impl Into<gpui_kit::SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .w_full()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label.into()),
        )
        .child(control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_qr_svg_produces_valid_svg_path() {
        let bytes = build_qr_svg("tg://login?token=TEST_TOKEN_URL_SAFE")
            .expect("QR SVG generation should succeed");
        let svg_text = String::from_utf8(bytes).expect("QR SVG should be valid UTF-8");
        assert!(svg_text.starts_with("<svg "));
        assert!(svg_text.contains("viewBox=\"0 0 "));
        assert!(svg_text.contains("<path d=\"M"));
        assert!(svg_text.ends_with("</svg>"));
    }
}
