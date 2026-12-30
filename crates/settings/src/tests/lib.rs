use super::tabs::bots::validate_bot_add_inputs;
use super::tabs::security::validate_passphrase_change;
use super::tabs::updates::truncate_release_notes;
use super::*;
use nusadisk_shared::{Locale, set_locale};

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

fn settings_view(window: &mut Window, cx: &mut Context<SettingsDialogView>) -> SettingsDialogView {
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
}

#[gpui_kit::test]
fn locking_forgets_typed_passphrases_and_the_recovery_key(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(settings_view);
    let inputs = view.read_with(cx, |v, _| {
        [
            &v.old_passphrase_input,
            &v.new_passphrase_input,
            &v.confirm_passphrase_input,
            &v.export_passphrase_input,
        ]
        .map(Clone::clone)
    });
    cx.update(|window, cx| {
        for input in &inputs {
            input.update(cx, |input, cx| input.set_value("rahasia", window, cx));
        }
        view.update(cx, |v, cx| {
            v.on_recovery_key_exported(Zeroizing::new("KUNCI".to_owned()), cx);
            v.on_vault_locked(window, cx);
        });
    });
    for input in &inputs {
        assert_eq!(
            input.read_with(cx, |input, _| input.value().to_string()),
            ""
        );
    }
    assert!(view.read_with(cx, |v, _| v.revealed_recovery_key.is_none()));
}

#[gpui_kit::test]
fn placeholders_follow_the_locale_and_keep_typed_text(cx: &mut gpui_kit::TestAppContext) {
    use nusadisk_shared::t;

    cx.update(gpui_kit::init);
    let (view, cx) = cx.add_window_view(settings_view);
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

#[test]
fn password_manager_error_is_translated_wherever_it_is_wrapped() {
    use nusadisk_core::security::SecurityError;
    use nusadisk_core::telegram::TelegramError;

    let error = SecurityError::SecretStoreUnavailable("no bus".into());
    let wrapped = TelegramError::Security(error.clone());
    for message in [error.to_string(), wrapped.to_string()] {
        assert_eq!(
            localized_error(Locale::Id, message),
            t(Locale::Id, TextKey::ErrorSecretStoreUnavailable)
        );
    }
    assert_eq!(localized_error(Locale::Id, "lain".into()), "lain");
}

#[gpui_kit::test]
fn enabling_sync_needs_a_confirmation(cx: &mut gpui_kit::TestAppContext) {
    use std::cell::Cell;

    cx.update(gpui_kit::init);
    let sent = Rc::new(Cell::new(0));
    let counter = Rc::clone(&sent);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut view = SettingsDialogView::new(
            VfsSettings::default(),
            Rc::new(move |command| {
                assert_eq!(command, EngineCommand::EnableSync);
                counter.set(counter.get() + 1);
            }),
            Rc::new(|| {}),
            Rc::new(|_| {}),
            Rc::new(|_| {}),
            Rc::new(|_, _| {}),
            window,
            cx,
        );
        view.active_tab = SettingsTab::Security;
        view
    });
    let click = |id: &'static str, cx: &mut gpui_kit::VisualTestContext| {
        let bounds = cx.debug_bounds(id).expect(id);
        cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
    };
    click("settings-sync-enable", cx);
    assert_eq!(sent.get(), 0);
    assert!(view.read_with(cx, |view, _| view.sync_confirming));
    click("settings-sync-confirm", cx);
    assert_eq!(sent.get(), 1);
}
