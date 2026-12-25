use super::*;
use crate::telegram::MockBlobTransport;

fn test_channel() -> TelegramChannelInfo {
    TelegramChannelInfo {
        channel_id: 99,
        access_hash: 1,
        title: "Vault".to_owned(),
    }
}

#[tokio::test]
async fn least_loaded_routing_flood_wait_rotation_and_user_fallback() {
    let ch = test_channel();
    let data = b"hello-nusadisk-worker-pool".to_vec();

    let user = Arc::new(MockBlobTransport::new());
    let bot1 = Arc::new(MockBlobTransport::new());
    let bot2 = Arc::new(MockBlobTransport::new());
    user.seed_blob(ch.channel_id, 1, data.clone());
    bot1.seed_blob(ch.channel_id, 1, data.clone());
    bot2.seed_blob(ch.channel_id, 1, data.clone());

    let pool = BotWorkerPool::new();
    pool.set_fallback(Some(user.clone()));
    pool.upsert_worker(
        "b1".to_owned(),
        "Bot 1".to_owned(),
        Some(1),
        true,
        bot1.clone(),
    );
    pool.upsert_worker(
        "b2".to_owned(),
        "Bot 2".to_owned(),
        Some(2),
        true,
        bot2.clone(),
    );
    assert_eq!(pool.active_worker_count(), 2);

    // Bot 1 terkena FLOOD_WAIT -> otomatis berotasi ke Bot 2.
    bot1.fail_next_download_with_flood_wait(30);
    let out = pool
        .download_ciphertext_block(&ch, 1, 0, data.len())
        .await
        .expect("rotation to bot2 should succeed");
    assert_eq!(out, data);
    assert_eq!(bot1.download_call_count(), 1);
    assert_eq!(bot2.download_call_count(), 1);
    assert_eq!(user.download_call_count(), 0);

    // Bot 2 juga terkena FLOOD_WAIT -> otomatis fallback ke User Session.
    bot2.fail_next_download_with_flood_wait(30);
    let out2 = pool
        .download_ciphertext_block(&ch, 1, 0, data.len())
        .await
        .expect("fallback to user session should succeed");
    assert_eq!(out2, data);
    assert_eq!(user.download_call_count(), 1);

    let views = pool.views(unix_now());
    assert_eq!(views.len(), 2);
    assert!(views.iter().all(|v| v.flood_until.is_some()));
}

#[tokio::test]
async fn disabled_worker_is_skipped() {
    let ch = test_channel();
    let data = b"payload".to_vec();
    let user = Arc::new(MockBlobTransport::new());
    let bot = Arc::new(MockBlobTransport::new());
    user.seed_blob(ch.channel_id, 5, data.clone());
    bot.seed_blob(ch.channel_id, 5, data.clone());

    let pool = BotWorkerPool::new();
    pool.set_fallback(Some(user.clone()));
    pool.upsert_worker(
        "b1".to_owned(),
        "Bot 1".to_owned(),
        None,
        false,
        bot.clone(),
    );
    assert_eq!(pool.active_worker_count(), 0);

    let out = pool
        .download_ciphertext_block(&ch, 5, 0, data.len())
        .await
        .expect("user fallback should serve");
    assert_eq!(out, data);
    assert_eq!(bot.download_call_count(), 0);
    assert_eq!(user.download_call_count(), 1);
}

#[test]
fn bot_token_dpapi_round_trip() {
    let secret = "123456:TEST-TOKEN-NOT-REAL";
    let encrypted = encrypt_bot_token(secret).expect("dpapi encrypt");
    assert_ne!(encrypted, secret.as_bytes());
    let decrypted = decrypt_bot_token(&encrypted).expect("dpapi decrypt");
    assert_eq!(decrypted.as_str(), secret);
}
