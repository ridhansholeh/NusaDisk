use super::*;

#[cfg(windows)]
#[test]
fn dpapi_round_trip_with_and_without_entropy() {
    let secret = b"nusadisk-dpapi-test-secret-payload";

    let ct = protect_secret(secret, None).expect("protect without entropy");
    assert_ne!(ct.as_slice(), secret);
    let pt = unprotect_secret(&ct, None).expect("unprotect without entropy");
    assert_eq!(pt.as_slice(), secret);

    let entropy = b"nusadisk-session-v1";
    let ct_e = protect_secret(secret, Some(entropy)).expect("protect with entropy");
    let pt_e = unprotect_secret(&ct_e, Some(entropy)).expect("unprotect with entropy");
    assert_eq!(pt_e.as_slice(), secret);

    assert!(matches!(
        unprotect_secret(&ct_e, Some(b"wrong-entropy")),
        Err(SecurityError::DpapiUnprotectFailed(_))
    ));
}

#[test]
fn sealed_secrets_open_only_with_the_same_key_and_purpose() {
    let sealed = seal(&[7; 32], b"rahasia", b"sesi");
    assert_eq!(
        open(&[7; 32], &sealed, b"sesi").unwrap().as_slice(),
        b"rahasia"
    );
    assert_ne!(
        sealed,
        seal(&[7; 32], b"rahasia", b"sesi"),
        "nonce harus acak"
    );
    for (key, aad) in [([8; 32], &b"sesi"[..]), ([7; 32], b"bot")] {
        assert_eq!(
            open(&key, &sealed, aad),
            Err(SecurityError::SecretUnreadable)
        );
    }
    assert_eq!(
        open(&[7; 32], &sealed[..10], b"sesi"),
        Err(SecurityError::SecretUnreadable)
    );
}

#[test]
fn only_a_lost_key_asks_for_a_new_login() {
    assert!(SecurityError::SecretKeyMissing.needs_new_login());
    assert!(SecurityError::SecretUnreadable.needs_new_login());
    assert!(!SecurityError::SecretStoreUnavailable("x".into()).needs_new_login());
}
