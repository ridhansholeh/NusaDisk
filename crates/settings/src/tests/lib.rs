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
