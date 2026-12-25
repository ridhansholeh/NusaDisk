//! Bot Worker Pool (opsional, 1–8 bot admin `readonly` via MTProto) untuk
//! paralelisasi jalur baca (`upload.getFile`) dengan scheduler *least-loaded*,
//! pelacakan cooldown `FLOOD_WAIT`, dan fallback otomatis ke User Session.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use zeroize::Zeroizing;

use crate::security::{SecurityError, protect_secret, unprotect_secret};
use crate::telegram::{
    BlobTransport, CiphertextPartSource, SnapshotMessageRef, StreamUploadResume,
    TelegramChannelInfo, TelegramError, UploadedBlobRef,
};

/// Batas maksimum Bot Worker yang didukung pada v1.
pub const MAX_BOT_WORKERS: usize = 8;

const BOT_TOKEN_DPAPI_ENTROPY: &[u8] = b"nusadisk-bot-worker-token-v1";

/// Representasi aman UI untuk satu Bot Worker (tanpa pernah menyertakan token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotWorkerView {
    pub id: String,
    pub display_name: String,
    pub bot_user_id: Option<i64>,
    pub enabled: bool,
    pub connected: bool,
    pub in_flight: usize,
    pub flood_until: Option<i64>,
    pub last_error: Option<String>,
}

/// Mengenkripsi token bot menggunakan Windows DPAPI.
pub fn encrypt_bot_token(token: &str) -> Result<Vec<u8>, SecurityError> {
    protect_secret(token.trim().as_bytes(), Some(BOT_TOKEN_DPAPI_ENTROPY))
}

/// Mendekripsi token bot dari blob Windows DPAPI.
pub fn decrypt_bot_token(encrypted: &[u8]) -> Result<Zeroizing<String>, SecurityError> {
    let bytes = unprotect_secret(encrypted, Some(BOT_TOKEN_DPAPI_ENTROPY))?;
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|err| SecurityError::InvalidInput(err.to_string()))?;
    Ok(Zeroizing::new(text))
}

struct WorkerSlot {
    id: String,
    display_name: String,
    bot_user_id: Option<i64>,
    enabled: AtomicBool,
    transport: Arc<dyn BlobTransport>,
    in_flight: AtomicUsize,
    flood_until: AtomicI64,
    last_error: Mutex<Option<String>>,
}

impl WorkerSlot {
    fn is_available(&self, now: i64) -> bool {
        self.enabled.load(Ordering::Acquire) && self.flood_until.load(Ordering::Acquire) <= now
    }

    fn set_flood_wait(&self, until: i64, msg: String) {
        self.flood_until.store(until, Ordering::Release);
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = Some(msg);
        }
    }

    fn set_error(&self, msg: String) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = Some(msg);
        }
    }

    fn clear_error(&self) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = None;
        }
    }

    fn to_view(&self, now: i64) -> BotWorkerView {
        let flood = self.flood_until.load(Ordering::Acquire);
        let flood_until = (flood > now).then_some(flood);
        let last_error = self.last_error.lock().ok().and_then(|g| g.clone());
        BotWorkerView {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            bot_user_id: self.bot_user_id,
            enabled: self.enabled.load(Ordering::Acquire),
            connected: true,
            in_flight: self.in_flight.load(Ordering::Acquire),
            flood_until,
            last_error,
        }
    }
}

struct InFlightGuard(Arc<WorkerSlot>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Pool Bot Worker *least-loaded* untuk jalur baca paralel (`upload.getFile`)
/// dengan failover otomatis ke bot sehat lain maupun User Session.
pub struct BotWorkerPool {
    fallback: RwLock<Option<Arc<dyn BlobTransport>>>,
    workers: RwLock<Vec<Arc<WorkerSlot>>>,
    rr_cursor: AtomicUsize,
}

impl Default for BotWorkerPool {
    fn default() -> Self {
        Self::new()
    }
}

impl BotWorkerPool {
    pub fn new() -> Self {
        Self {
            fallback: RwLock::new(None),
            workers: RwLock::new(Vec::new()),
            rr_cursor: AtomicUsize::new(0),
        }
    }

    /// Menetapkan atau menghapus transport User Session utama (dipakai untuk
    /// seluruh operasi tulis dan fallback download).
    pub fn set_fallback(&self, transport: Option<Arc<dyn BlobTransport>>) {
        if let Ok(mut guard) = self.fallback.write() {
            *guard = transport;
        }
    }

    /// Menambahkan atau memperbarui satu slot bot worker aktif.
    pub fn upsert_worker(
        &self,
        id: String,
        display_name: String,
        bot_user_id: Option<i64>,
        enabled: bool,
        transport: Arc<dyn BlobTransport>,
    ) {
        if let Ok(mut guard) = self.workers.write() {
            guard.retain(|w| w.id != id);
            guard.push(Arc::new(WorkerSlot {
                id,
                display_name,
                bot_user_id,
                enabled: AtomicBool::new(enabled),
                transport,
                in_flight: AtomicUsize::new(0),
                flood_until: AtomicI64::new(0),
                last_error: Mutex::new(None),
            }));
        }
    }

    /// Menghapus slot bot worker dari pool.
    pub fn remove_worker(&self, id: &str) {
        if let Ok(mut guard) = self.workers.write() {
            guard.retain(|w| w.id != id);
        }
    }

    /// Mengubah status aktif/nonaktif bot worker di pool.
    pub fn set_worker_enabled(&self, id: &str, enabled: bool) {
        if let Ok(guard) = self.workers.read()
            && let Some(slot) = guard.iter().find(|w| w.id == id)
        {
            slot.enabled.store(enabled, Ordering::Release);
        }
    }

    /// Mengosongkan seluruh bot worker dari pool (misal saat lock/shutdown).
    pub fn clear_workers(&self) {
        if let Ok(mut guard) = self.workers.write() {
            guard.clear();
        }
    }

    /// Jumlah bot worker yang saat ini terhubung dan diaktifkan.
    pub fn active_worker_count(&self) -> usize {
        self.workers
            .read()
            .map(|g| {
                g.iter()
                    .filter(|w| w.enabled.load(Ordering::Acquire))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Snapshot UI-safe seluruh bot worker yang sedang terhubung di pool.
    pub fn views(&self, now: i64) -> Vec<BotWorkerView> {
        self.workers
            .read()
            .map(|g| g.iter().map(|w| w.to_view(now)).collect())
            .unwrap_or_default()
    }

    /// Mengurutkan bot worker yang tersedia berdasarkan beban `in_flight` terkecil
    /// dengan tie-breaker round-robin.
    fn ordered_candidates(&self, now: i64) -> Vec<Arc<WorkerSlot>> {
        let Ok(guard) = self.workers.read() else {
            return Vec::new();
        };
        let len = guard.len();
        if len == 0 {
            return Vec::new();
        }
        let start = self.rr_cursor.fetch_add(1, Ordering::Relaxed) % len;
        let mut candidates: Vec<(usize, usize, Arc<WorkerSlot>)> = guard
            .iter()
            .enumerate()
            .filter(|(_, w)| w.is_available(now))
            .map(|(idx, w)| {
                let offset = (idx + len - start) % len;
                (w.in_flight.load(Ordering::Acquire), offset, Arc::clone(w))
            })
            .collect();
        candidates.sort_by_key(|(load, offset, _)| (*load, *offset));
        candidates.into_iter().map(|(_, _, w)| w).collect()
    }

    /// Apakah ada koneksi Telegram untuk mengunggah.
    pub fn can_upload(&self) -> bool {
        self.get_fallback().is_ok()
    }

    fn get_fallback(&self) -> Result<Arc<dyn BlobTransport>, TelegramError> {
        self.fallback
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or(TelegramError::NotConnected)
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl BlobTransport for BotWorkerPool {
    fn upload_encrypted_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.upload_encrypted_blob(channel, filename, ciphertext)
                .await
        })
    }

    fn upload_encrypted_stream<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        total_cipher_size: u64,
        part_source: Box<dyn CiphertextPartSource>,
        resume: Option<StreamUploadResume>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.upload_encrypted_stream(
                channel,
                filename,
                total_cipher_size,
                part_source,
                resume,
                on_progress,
                should_abort,
            )
            .await
        })
    }

    fn download_ciphertext_block<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let now = unix_now();
            let candidates = self.ordered_candidates(now);
            for slot in candidates {
                slot.in_flight.fetch_add(1, Ordering::AcqRel);
                let _guard = InFlightGuard(Arc::clone(&slot));
                match slot
                    .transport
                    .download_ciphertext_block(channel, message_id, offset, limit)
                    .await
                {
                    Ok(bytes) => {
                        slot.clear_error();
                        debug!(worker = %slot.display_name, message_id, offset, "downloaded block via bot worker");
                        return Ok(bytes);
                    }
                    Err(TelegramError::FloodWait { seconds }) => {
                        let until = unix_now().saturating_add(i64::try_from(seconds).unwrap_or(60));
                        let msg = format!("FLOOD_WAIT {seconds}s");
                        warn!(worker = %slot.display_name, seconds, "bot worker hit FLOOD_WAIT; rotating");
                        slot.set_flood_wait(until, msg);
                    }
                    Err(err) => {
                        warn!(worker = %slot.display_name, ?err, "bot worker download failed; trying next");
                        slot.set_error(err.to_string());
                    }
                }
            }

            let fb = self.get_fallback()?;
            fb.download_ciphertext_block(channel, message_id, offset, limit)
                .await
        })
    }

    fn upload_and_pin_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.upload_and_pin_snapshot(channel, filename, caption, ciphertext)
                .await
        })
    }

    fn upload_snapshot_document<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.upload_snapshot_document(channel, filename, caption, ciphertext)
                .await
        })
    }

    fn pin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.pin_message(channel, message_id).await
        })
    }

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.find_latest_snapshot(channel, caption_prefix).await
        })
    }

    fn download_full_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let now = unix_now();
            let candidates = self.ordered_candidates(now);
            for slot in candidates {
                slot.in_flight.fetch_add(1, Ordering::AcqRel);
                let _guard = InFlightGuard(Arc::clone(&slot));
                match slot.transport.download_full_blob(channel, message_id).await {
                    Ok(bytes) => {
                        slot.clear_error();
                        return Ok(bytes);
                    }
                    Err(TelegramError::FloodWait { seconds }) => {
                        let until = unix_now().saturating_add(i64::try_from(seconds).unwrap_or(60));
                        slot.set_flood_wait(until, format!("FLOOD_WAIT {seconds}s"));
                    }
                    Err(err) => {
                        slot.set_error(err.to_string());
                    }
                }
            }
            let fb = self.get_fallback()?;
            fb.download_full_blob(channel, message_id).await
        })
    }

    fn delete_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<usize, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.delete_messages(channel, message_ids).await
        })
    }

    fn unpin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.unpin_message(channel, message_id).await
        })
    }

    fn list_snapshot_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        Box::pin(async move {
            let fb = self.get_fallback()?;
            fb.list_snapshot_messages(channel, caption_prefix).await
        })
    }
}

#[cfg(test)]
mod tests {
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
}
