use super::*;

#[test]
fn connection_params_use_nusadisk_identity() {
    let params = nusadisk_connection_params();
    assert_eq!(params.device_model, "NusaDisk Desktop");
    assert!(
        params.app_version.starts_with("NusaDisk "),
        "unexpected app_version: {}",
        params.app_version
    );
}

#[test]
fn qr_login_url_uses_base64url_without_padding() {
    let url = encode_qr_login_url(&[0xfb, 0xff, 0x00]);
    assert_eq!(url, "tg://login?token=-_8A");
}

#[test]
fn auth_challenge_debug_redacts_qr_token() {
    let challenge = AuthChallenge::QrCodeReady {
        login_url: "tg://login?token=SECRET123".to_owned(),
        expires_at: 99,
    };
    let dbg = format!("{challenge:?}");
    assert!(!dbg.contains("SECRET123"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(dbg.contains("expires_at: 99"));
}

#[test]
fn mtproto_download_chunk_limit_respects_4k_and_1mb_rules() {
    assert_eq!(mtproto_download_chunk_limit(0, 17), 4 * 1024);
    assert_eq!(mtproto_download_chunk_limit(0, 123_472), 128 * 1024);
    assert_eq!(mtproto_download_chunk_limit(0, 512 * 1024), 512 * 1024);
    assert_eq!(mtproto_download_chunk_limit(0, 1_048_576), 512 * 1024);
    assert_eq!(mtproto_download_chunk_limit(524_288, 75_712), 128 * 1024);
    // Pastikan semua hasil selalu membagi habis 1 MiB.
    for (off, rem) in [
        (0, 1),
        (0, 4096),
        (0, 65536),
        (0, 100_000),
        (524_288, 524_288),
        (1_044_480, 100_000),
    ] {
        let lim = mtproto_download_chunk_limit(off, rem);
        assert_eq!(lim % 4096, 0);
        assert_eq!(1_048_576 % lim, 0);
        assert!(lim <= 512 * 1024);
    }
}

#[tokio::test]
async fn mock_transport_batches_delete_messages_and_handles_flood_wait() {
    let ch = TelegramChannelInfo {
        channel_id: 42,
        access_hash: 1,
        title: "Test".to_owned(),
    };
    let transport = MockBlobTransport::new();
    let ids: Vec<i64> = (1..=105).collect();
    for &id in &ids {
        transport.seed_blob(ch.channel_id, id, vec![1, 2, 3]);
    }

    transport.fail_next_delete_with_flood_wait(5);
    let err = transport.delete_messages(&ch, &ids).await.unwrap_err();
    assert!(matches!(err, TelegramError::FloodWait { seconds: 5 }));
    assert!(transport.blob_exists(ch.channel_id, 1));

    let deleted = transport.delete_messages(&ch, &ids).await.unwrap();
    assert_eq!(deleted, 105);
    assert_eq!(transport.delete_call_count(), 2);
    assert!(!transport.blob_exists(ch.channel_id, 1));
    assert!(!transport.blob_exists(ch.channel_id, 105));
}

#[test]
fn extract_flood_wait_recognizes_flood_premium_wait_and_standard_flood_wait() {
    let make_rpc = |code: i32, name: &str, value: Option<u32>| grammers_mtsender::RpcError {
        code,
        name: name.to_owned(),
        value,
        caused_by: None,
    };
    assert_eq!(
        extract_flood_wait_secs(&make_rpc(420, "FLOOD_PREMIUM_WAIT", Some(3))),
        Some(3)
    );
    assert_eq!(
        extract_flood_wait_secs(&make_rpc(420, "FLOOD_WAIT", Some(421))),
        Some(421)
    );
    assert_eq!(
        extract_flood_wait_secs(&make_rpc(420, "SLOWMODE_WAIT", Some(10))),
        Some(10)
    );
    assert_eq!(
        extract_flood_wait_secs(&make_rpc(400, "CHANNEL_INVALID", None)),
        None
    );
}
