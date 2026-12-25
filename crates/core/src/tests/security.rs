use super::*;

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
