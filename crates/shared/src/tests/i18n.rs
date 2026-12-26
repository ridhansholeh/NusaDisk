use super::*;

#[test]
fn all_translation_keys_are_populated_and_clean() {
    for &key in TextKey::ALL {
        let id = t(Locale::Id, key);
        let en = t(Locale::En, key);
        assert!(!id.trim().is_empty(), "empty Indonesian text for {key:?}");
        assert!(!en.trim().is_empty(), "empty English text for {key:?}");
        assert!(
            !id.contains("..."),
            "use Unicode ellipsis '…' instead of '...' in ID for {key:?}"
        );
        assert!(
            !en.contains("..."),
            "use Unicode ellipsis '…' instead of '...' in EN for {key:?}"
        );
    }
    assert!(!t(Locale::Id, TextKey::SettingsRepoNote).contains("v0.1.0"));
    assert!(!t(Locale::En, TextKey::SettingsRepoNote).contains("v0.1.0"));
    assert!(!t(Locale::Id, TextKey::SettingsRepoNote).contains("Fase"));
    assert!(!t(Locale::En, TextKey::SettingsRepoNote).contains("Phase"));
}

#[test]
fn default_locale_is_indonesian_and_toggles() {
    assert_eq!(Locale::default(), Locale::Id);
    assert_eq!(Locale::Id.toggle(), Locale::En);
    assert_eq!(Locale::En.toggle(), Locale::Id);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_texts_do_not_mention_windows() {
    for &key in TextKey::ALL {
        for locale in [Locale::Id, Locale::En] {
            let text = t(locale, key);
            for word in [
                "Windows",
                "WinFsp",
                "DPAPI",
                "dari Explorer",
                "from Explorer",
            ] {
                assert!(!text.contains(word), "{key:?} says {word}: {text}");
            }
        }
    }
}
