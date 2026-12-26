//! Layar **Unlock Screen** untuk membuka kunci vault NusaDisk memakai
//! Master Passphrase atau fallback Recovery Key Base32.

use std::rc::Rc;

use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        spinner::Spinner,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};
use nusadisk_core::EngineCommand;
use nusadisk_shared::{TextKey, current_locale, tr};

use crate::localized_error;

const BRAND_MARK_DARK: &str = "brand/nusadisk-mark-dark.svg";
const BRAND_MARK_LIGHT: &str = "brand/nusadisk-mark-light.svg";

/// View layar kunci vault yang dikelola sebagai `Entity<UnlockView>`.
pub struct UnlockView {
    channel_title: Option<String>,
    session_revoked: bool,
    use_recovery_key: bool,
    is_unlocking: bool,
    error_message: Option<String>,
    passphrase_input: Entity<InputState>,
    recovery_input: Entity<InputState>,
    send_command: Rc<dyn Fn(EngineCommand)>,
}

impl UnlockView {
    pub fn new(
        send_command: Rc<dyn Fn(EngineCommand)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let passphrase_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let recovery_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("XXXX-XXXX-XXXX-…"));

        Self {
            channel_title: None,
            session_revoked: false,
            use_recovery_key: false,
            is_unlocking: false,
            error_message: None,
            passphrase_input,
            recovery_input,
            send_command,
        }
    }

    pub fn set_channel_title(&mut self, title: Option<String>, cx: &mut Context<Self>) {
        self.channel_title = title;
        cx.notify();
    }

    pub fn set_session_revoked(&mut self, revoked: bool, cx: &mut Context<Self>) {
        if self.session_revoked != revoked {
            self.session_revoked = revoked;
            cx.notify();
        }
    }

    pub fn on_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.is_unlocking = false;
        self.error_message = Some(localized_error(current_locale(cx), message));
        cx.notify();
    }

    pub fn clear_loading(&mut self, cx: &mut Context<Self>) {
        self.is_unlocking = false;
        cx.notify();
    }

    pub fn clear_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_unlocking = false;
        self.error_message = None;
        self.passphrase_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.recovery_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_unlocking {
            return;
        }
        if self.use_recovery_key {
            let rk = self.recovery_input.read(cx).value().to_string();
            if rk.trim().is_empty() {
                self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
                cx.notify();
                return;
            }
            self.error_message = None;
            self.is_unlocking = true;
            (self.send_command)(EngineCommand::UnlockWithRecoveryKey { recovery_key: rk });
        } else {
            let pass = self.passphrase_input.read(cx).value().to_string();
            if pass.is_empty() {
                self.error_message = Some(tr(cx, TextKey::ErrorEmptyField).to_owned());
                cx.notify();
                return;
            }
            self.error_message = None;
            self.is_unlocking = true;
            (self.send_command)(EngineCommand::UnlockWithPassphrase { passphrase: pass });
        }
        cx.notify();
    }
}

impl Render for UnlockView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let brand_mark = if cx.theme().is_dark() {
            BRAND_MARK_DARK
        } else {
            BRAND_MARK_LIGHT
        };

        let input_label = if self.use_recovery_key {
            tr(cx, TextKey::UnlockRecoveryLabel)
        } else {
            tr(cx, TextKey::UnlockPassphraseLabel)
        };
        let toggle_label = if self.use_recovery_key {
            tr(cx, TextKey::UnlockUsePassphrase)
        } else {
            tr(cx, TextKey::UnlockUseRecoveryKey)
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .w(px(440.0))
                    .gap_4()
                    .p_6()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .child(
                        v_flex()
                            .items_center()
                            .gap_2()
                            .child(img(brand_mark).size(px(48.0)))
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(tr(cx, TextKey::UnlockTitle)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_center()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr(cx, TextKey::UnlockSubtitle)),
                            )
                            .when_some(self.channel_title.as_ref(), |this, title| {
                                this.child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .rounded(cx.theme().radius)
                                        .bg(cx.theme().muted)
                                        .text_xs()
                                        .text_color(cx.theme().foreground)
                                        .child(format!(
                                            "{}: {title}",
                                            tr(cx, TextKey::UnlockChannelLabel)
                                        )),
                                )
                            }),
                    )
                    .when(self.session_revoked, |this| {
                        this.child(Alert::warning(
                            "unlock-session-revoked",
                            tr(cx, TextKey::UnlockSessionRevokedNote),
                        ))
                    })
                    .when_some(self.error_message.as_ref(), |this, err| {
                        this.child(Alert::error("unlock-error", err.clone()))
                    })
                    .when(self.is_unlocking, |this| {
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
                                        .child(tr(cx, TextKey::LoadingUnlockingVault)),
                                ),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(input_label),
                            )
                            .child(if self.use_recovery_key {
                                Input::new(&self.recovery_input).into_any_element()
                            } else {
                                Input::new(&self.passphrase_input)
                                    .mask_toggle()
                                    .into_any_element()
                            }),
                    )
                    .child(
                        Button::new("unlock-submit")
                            .w_full()
                            .primary()
                            .loading(self.is_unlocking)
                            .when(!self.is_unlocking, |b| b.cursor_pointer())
                            .icon(LucideIcon::LockOpen)
                            .label(tr(cx, TextKey::ActionUnlockVault))
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    )
                    .child(
                        h_flex().justify_center().child(
                            Button::new("unlock-toggle-mode")
                                .ghost()
                                .disabled(self.is_unlocking)
                                .when(!self.is_unlocking, |b| b.cursor_pointer())
                                .label(toggle_label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.use_recovery_key = !this.use_recovery_key;
                                    this.error_message = None;
                                    cx.notify();
                                })),
                        ),
                    ),
            )
    }
}
