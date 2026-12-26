//! Tab Bot Pool.

use gpui_kit::component::input::Input;
use gpui_kit::component::switch::Switch;

use crate::*;

impl SettingsDialogView {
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
            let detail = localized_error(current_locale(cx), detail);
            BotFeedback::Error(format!("{name}: {detail}"))
        });
        cx.notify();
    }

    pub fn on_bot_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.bot_adding = false;
        self.bot_feedback = Some(BotFeedback::Error(localized_error(
            current_locale(cx),
            message,
        )));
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

    pub(crate) fn render_bots_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    let err = localized_error(current_locale(cx), err.clone());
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

pub(crate) fn validate_bot_add_inputs(token: &str, api_hash: &str) -> Result<(), TextKey> {
    if token.trim().is_empty() {
        return Err(TextKey::SettingsBotTokenRequired);
    }
    if api_hash.trim().is_empty() {
        return Err(TextKey::SettingsBotApiHashRequired);
    }
    Ok(())
}
