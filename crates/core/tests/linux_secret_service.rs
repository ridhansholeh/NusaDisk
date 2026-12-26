//! Butuh D-Bus dan pengelola sandi sungguhan, jadi tidak ikut tes biasa:
//! `cargo test -p nusadisk-core --test linux_secret_service -- --ignored`.
#![cfg(target_os = "linux")]

use nusadisk_core::security::{ensure_secret_store, protect_secret, unprotect_secret};

#[test]
#[ignore = "butuh Secret Service"]
fn secrets_survive_through_the_password_manager() {
    ensure_secret_store().expect("password manager is unlocked");
    let sealed = protect_secret(b"rahasia", Some(b"sesi")).unwrap();
    let opened = unprotect_secret(&sealed, Some(b"sesi")).unwrap();
    assert_eq!(opened.as_slice(), b"rahasia");
}
