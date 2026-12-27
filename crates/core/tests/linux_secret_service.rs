//! Butuh D-Bus, layar, dan pengelola sandi sungguhan, jadi tidak ikut tes biasa.
//! Keadaan pengelola sandinya berbeda per tes, jadi jalankan satu per satu:
//! `cargo test -p nusadisk-core --test linux_secret_service -- --ignored <nama>`.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use nusadisk_core::security::{
    SecurityError, ensure_secret_store, protect_secret, unprotect_secret,
};

/// Jalankan dua kali: proses kedua membaca kunci buatan proses pertama.
#[test]
#[ignore = "butuh Secret Service yang terbuka"]
fn secrets_survive_through_the_password_manager() {
    ensure_secret_store().expect("password manager is unlocked");
    let sealed = protect_secret(b"rahasia", Some(b"sesi")).unwrap();
    let opened = unprotect_secret(&sealed, Some(b"sesi")).unwrap();
    assert_eq!(opened.as_slice(), b"rahasia");
}

/// Jalankan dua kali, dan ganti keyring bawaan di antaranya.
#[test]
#[ignore = "butuh Secret Service dengan dua keyring yang terbuka"]
fn secrets_open_after_the_default_keyring_changes() {
    let file = std::env::temp_dir().join("nusadisk-sealed-secret");
    let Ok(sealed) = std::fs::read(&file) else {
        std::fs::write(&file, protect_secret(b"rahasia", None).unwrap()).unwrap();
        return;
    };
    std::fs::remove_file(&file).unwrap();
    let opened = unprotect_secret(&sealed, None).unwrap();
    assert_eq!(opened.as_slice(), b"rahasia");
}

#[test]
#[ignore = "butuh Secret Service yang belum punya penyimpanan"]
fn opening_a_secret_never_offers_to_create_a_password_store() {
    let started = Instant::now();
    let err = unprotect_secret(&[0; 40], None).unwrap_err();
    assert!(
        matches!(err, SecurityError::SecretStoreUnavailable(_)),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// Saat aplikasi dibuka, sesi dan tiap bot meminta kunci bersamaan.
#[test]
#[ignore = "butuh Secret Service terkunci yang permintaannya tidak dijawab"]
fn an_unanswered_unlock_prompt_does_not_wait_forever() {
    let started = Instant::now();
    let calls: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(|| unprotect_secret(&[0; 40], None).unwrap_err()))
        .collect();
    for call in calls {
        let err = call.join().unwrap();
        assert!(
            matches!(err, SecurityError::SecretStoreUnavailable(_)),
            "{err:?}"
        );
    }
    assert!(started.elapsed() < Duration::from_secs(90));
}
