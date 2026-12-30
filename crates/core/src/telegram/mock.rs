//! Telegram tiruan di memori untuk pengujian offline.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use super::*;

/// Transport simulasi in-memory untuk pengujian unit & integrasi tanpa jaringan.
pub struct MockBlobTransport {
    blobs: Mutex<HashMap<(i64, i64), Vec<u8>>>,
    staged_parts: Mutex<HashMap<i64, HashMap<i32, Vec<u8>>>>,
    uploaded_part_calls: Mutex<usize>,
    captions: Mutex<HashMap<(i64, i64), String>>,
    pinned: Mutex<HashMap<i64, Vec<i64>>>,
    next_message_id: Mutex<i64>,
    download_calls: Mutex<usize>,
    delete_calls: Mutex<usize>,
    pin_calls: Mutex<usize>,
    unpin_calls: Mutex<usize>,
    inject_file_ref_expired_once: Mutex<bool>,
    inject_flood_wait_once: Mutex<Option<u64>>,
    inject_download_flood_wait_once: Mutex<Option<u64>>,
    inject_download_delays: Mutex<VecDeque<Duration>>,
    inject_delete_flood_wait_once: Mutex<Option<u64>>,
    inject_pin_flood_wait_once: Mutex<Option<u64>>,
    clock: Mutex<i64>,
    dates: Mutex<HashMap<(i64, i64), i64>>,
}

impl Default for MockBlobTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBlobTransport {
    pub fn new() -> Self {
        Self {
            blobs: Mutex::new(HashMap::new()),
            staged_parts: Mutex::new(HashMap::new()),
            uploaded_part_calls: Mutex::new(0),
            captions: Mutex::new(HashMap::new()),
            pinned: Mutex::new(HashMap::new()),
            next_message_id: Mutex::new(1),
            download_calls: Mutex::new(0),
            delete_calls: Mutex::new(0),
            pin_calls: Mutex::new(0),
            unpin_calls: Mutex::new(0),
            inject_file_ref_expired_once: Mutex::new(false),
            inject_flood_wait_once: Mutex::new(None),
            inject_download_flood_wait_once: Mutex::new(None),
            inject_download_delays: Mutex::new(VecDeque::new()),
            inject_delete_flood_wait_once: Mutex::new(None),
            inject_pin_flood_wait_once: Mutex::new(None),
            clock: Mutex::new(0),
            dates: Mutex::new(HashMap::new()),
        }
    }

    /// Mengatur waktu server; pesan berikutnya bertanggal ini.
    pub fn set_server_time(&self, time: i64) {
        *self.clock.lock().unwrap() = time;
    }

    fn stamp(&self, channel_id: i64, message_id: i64) {
        let now = *self.clock.lock().unwrap();
        self.dates
            .lock()
            .unwrap()
            .insert((channel_id, message_id), now);
    }

    /// Mengembalikan jumlah pemanggilan `pin_message` di mock transport.
    pub fn pin_call_count(&self) -> usize {
        *self.pin_calls.lock().unwrap()
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada `pin_message` berikutnya.
    pub fn fail_next_pin_with_flood_wait(&self, seconds: u64) {
        *self.inject_pin_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Mengembalikan jumlah pemanggilan batch `delete_messages` di mock transport.
    pub fn delete_call_count(&self) -> usize {
        *self.delete_calls.lock().unwrap()
    }

    /// Mengembalikan jumlah pemanggilan `unpin_message` di mock transport.
    pub fn unpin_call_count(&self) -> usize {
        *self.unpin_calls.lock().unwrap()
    }

    /// Mengembalikan daftar `message_id` yang saat ini masih di-pin.
    pub fn pinned_message_ids(&self, channel_id: i64) -> Vec<i64> {
        self.pinned
            .lock()
            .unwrap()
            .get(&channel_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Mengecek apakah pesan blob masih tersimpan di mock transport.
    pub fn blob_exists(&self, channel_id: i64, message_id: i64) -> bool {
        self.blobs
            .lock()
            .unwrap()
            .contains_key(&(channel_id, message_id))
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada `delete_messages` berikutnya.
    pub fn fail_next_delete_with_flood_wait(&self, seconds: u64) {
        *self.inject_delete_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Mengembalikan jumlah total part yang benar-benar diunggah via
    /// `upload_encrypted_stream` (part yang di-skip karena resume tidak dihitung).
    pub fn uploaded_part_call_count(&self) -> usize {
        *self.uploaded_part_calls.lock().unwrap()
    }

    /// Mereset penghitung unggahan part.
    pub fn reset_uploaded_part_call_count(&self) {
        *self.uploaded_part_calls.lock().unwrap() = 0;
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada upload berikutnya.
    pub fn fail_next_upload_with_flood_wait(&self, seconds: u64) {
        *self.inject_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Menjadwalkan error `FLOOD_WAIT` satu kali pada download berikutnya.
    pub fn fail_next_download_with_flood_wait(&self, seconds: u64) {
        *self.inject_download_flood_wait_once.lock().unwrap() = Some(seconds);
    }

    /// Menjadwalkan lama tiap unduhan blok berikutnya; setelah habis, unduhan
    /// kembali selesai seketika.
    pub fn delay_next_downloads(&self, delays: impl IntoIterator<Item = Duration>) {
        self.inject_download_delays.lock().unwrap().extend(delays);
    }

    /// Menyuntikkan blob ciphertext langsung ke channel simulasi (untuk unit test).
    pub fn seed_blob(&self, channel_id: i64, message_id: i64, ciphertext: Vec<u8>) {
        self.blobs
            .lock()
            .unwrap()
            .insert((channel_id, message_id), ciphertext);
    }

    /// Menjadwalkan error `FILE_REFERENCE_EXPIRED` satu kali pada unduhan berikutnya.
    pub fn fail_next_download_with_expired_ref(&self) {
        *self.inject_file_ref_expired_once.lock().unwrap() = true;
    }

    /// Mengembalikan jumlah total pemanggilan `download_ciphertext_block`.
    pub fn download_call_count(&self) -> usize {
        *self.download_calls.lock().unwrap()
    }

    /// Mereset penghitung pemanggilan download.
    pub fn reset_download_call_count(&self) {
        *self.download_calls.lock().unwrap() = 0;
    }
}

impl BlobTransport for MockBlobTransport {
    fn upload_encrypted_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        let payload = ciphertext.to_vec();
        Box::pin(async move {
            if let Some(secs) = self.inject_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            self.stamp(channel.channel_id, message_id);
            let len = payload.len() as u64;
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), payload);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
        })
    }

    fn upload_encrypted_stream<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        total_cipher_size: u64,
        mut part_source: Box<dyn CiphertextPartSource>,
        resume: Option<StreamUploadResume>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        should_abort: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(secs) = self.inject_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            if should_abort() {
                return Err(TelegramError::Cancelled);
            }
            let total_parts = i32::try_from(
                total_cipher_size
                    .div_ceil(TELEGRAM_UPLOAD_PART_SIZE as u64)
                    .max(1),
            )
            .map_err(|_| TelegramError::Transport("too many upload parts".to_owned()))?;
            let (file_id, completed_parts, on_part_uploaded) = match resume {
                Some(r) => (r.file_id, r.completed_parts, Some(r.on_part_uploaded)),
                None => (rand::random::<i64>(), HashSet::new(), None),
            };
            let mut total_now: u64 = completed_parts
                .iter()
                .filter(|&&p| p >= 0 && p < total_parts)
                .map(|&p| upload_part_byte_len(p, total_cipher_size))
                .sum();
            if total_now > 0 {
                on_progress(total_now);
            }

            for part_idx in 0..total_parts {
                if should_abort() {
                    return Err(TelegramError::Cancelled);
                }
                if completed_parts.contains(&part_idx) {
                    continue;
                }
                let chunk = part_source.read_part(part_idx, TELEGRAM_UPLOAD_PART_SIZE)?;
                let part_len = chunk.len() as u64;
                *self.uploaded_part_calls.lock().unwrap() += 1;
                self.staged_parts
                    .lock()
                    .unwrap()
                    .entry(file_id)
                    .or_default()
                    .insert(part_idx, chunk);
                total_now = total_now.saturating_add(part_len);
                if let Some(ref cb) = on_part_uploaded {
                    cb(part_idx, total_now);
                }
                on_progress(total_now);
            }

            if should_abort() {
                return Err(TelegramError::Cancelled);
            }

            let Some(parts_map) = self.staged_parts.lock().unwrap().remove(&file_id) else {
                return Err(TelegramError::UploadPartsExpired);
            };
            let mut assembled = Vec::with_capacity(usize::try_from(total_cipher_size).unwrap_or(0));
            for part_idx in 0..total_parts {
                let Some(bytes) = parts_map.get(&part_idx) else {
                    return Err(TelegramError::UploadPartsExpired);
                };
                assembled.extend_from_slice(bytes);
            }
            let len = assembled.len() as u64;
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            self.stamp(channel.channel_id, message_id);
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), assembled);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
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
            *self.download_calls.lock().unwrap() += 1;

            let delay = self.inject_download_delays.lock().unwrap().pop_front();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            if let Some(secs) = self.inject_download_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }

            // Simulasi refresh otomatis file_reference di transport layer:
            // bila diinjeksi, deteksi dan retry sekali secara transparan.
            let mut injected = self.inject_file_ref_expired_once.lock().unwrap();
            if *injected {
                *injected = false;
                drop(injected);
                let _ = Err::<(), TelegramError>(TelegramError::FileReferenceExpired);
                // Retry transparan setelah refresh.
                return self.read_mock_slice(channel.channel_id, message_id, offset, limit);
            }
            drop(injected);

            self.read_mock_slice(channel.channel_id, message_id, offset, limit)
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
            let uploaded = self
                .upload_snapshot_document(channel, filename, caption, ciphertext)
                .await?;
            let _ = self.pin_message(channel, uploaded.message_id).await;
            Ok(uploaded)
        })
    }

    fn upload_snapshot_document<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        _filename: &'a str,
        caption: &'a str,
        ciphertext: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<UploadedBlobRef, TelegramError>> + Send + 'a>> {
        let payload = ciphertext.to_vec();
        let caption = caption.to_owned();
        Box::pin(async move {
            let mut next_id = self.next_message_id.lock().unwrap();
            let message_id = *next_id;
            *next_id += 1;
            self.stamp(channel.channel_id, message_id);
            let len = payload.len() as u64;
            self.blobs
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), payload);
            self.captions
                .lock()
                .unwrap()
                .insert((channel.channel_id, message_id), caption);
            Ok(UploadedBlobRef {
                channel_id: channel.channel_id,
                message_id,
                cipher_size: len,
            })
        })
    }

    fn pin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.pin_calls.lock().unwrap() += 1;
            if let Some(secs) = self.inject_pin_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut pins = self.pinned.lock().unwrap();
            let entry = pins.entry(channel.channel_id).or_default();
            if !entry.contains(&message_id) {
                entry.push(message_id);
            }
            Ok(())
        })
    }

    fn find_latest_snapshot<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        let prefix = caption_prefix.to_owned();
        Box::pin(async move {
            let list = self.list_snapshot_messages(channel, &prefix).await?;
            Ok(list.into_iter().find(|m| m.is_pinned))
        })
    }

    fn download_full_blob<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            self.blobs
                .lock()
                .unwrap()
                .get(&(channel.channel_id, message_id))
                .cloned()
                .ok_or(TelegramError::ChannelNotFound)
        })
    }

    fn delete_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<usize, TelegramError>> + Send + 'a>> {
        let ids = message_ids.to_vec();
        Box::pin(async move {
            if ids.is_empty() {
                return Ok(0);
            }
            if let Some(secs) = self.inject_delete_flood_wait_once.lock().unwrap().take() {
                return Err(TelegramError::FloodWait { seconds: secs });
            }
            let mut deleted = 0usize;
            for chunk in ids.chunks(TELEGRAM_DELETE_BATCH_SIZE) {
                *self.delete_calls.lock().unwrap() += 1;
                let mut blobs = self.blobs.lock().unwrap();
                let mut captions = self.captions.lock().unwrap();
                let mut pins = self.pinned.lock().unwrap();
                for &msg_id in chunk {
                    blobs.remove(&(channel.channel_id, msg_id));
                    captions.remove(&(channel.channel_id, msg_id));
                    if let Some(list) = pins.get_mut(&channel.channel_id) {
                        list.retain(|&id| id != msg_id);
                    }
                    deleted += 1;
                }
            }
            Ok(deleted)
        })
    }

    fn unpin_message<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_id: i64,
    ) -> Pin<Box<dyn Future<Output = Result<(), TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            *self.unpin_calls.lock().unwrap() += 1;
            if let Some(list) = self.pinned.lock().unwrap().get_mut(&channel.channel_id) {
                list.retain(|&id| id != message_id);
            }
            Ok(())
        })
    }

    fn list_snapshot_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        caption_prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SnapshotMessageRef>, TelegramError>> + Send + 'a>>
    {
        let prefix = caption_prefix.to_owned();
        Box::pin(async move {
            let pins: HashSet<i64> = self
                .pinned
                .lock()
                .unwrap()
                .get(&channel.channel_id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let blobs = self.blobs.lock().unwrap();
            let captions = self.captions.lock().unwrap();
            let mut list = Vec::new();
            for (&(ch_id, msg_id), cap) in captions.iter() {
                if ch_id == channel.channel_id && cap.starts_with(&prefix) {
                    let size_bytes = blobs.get(&(ch_id, msg_id)).map_or(0, |b| b.len() as u64);
                    list.push(SnapshotMessageRef {
                        channel_id: ch_id,
                        message_id: msg_id,
                        caption: cap.clone(),
                        size_bytes,
                        is_pinned: pins.contains(&msg_id),
                    });
                }
            }
            list.sort_by_key(|a| std::cmp::Reverse(a.message_id));
            Ok(list)
        })
    }

    fn list_messages_after<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        after: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelMessage>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let captions = self.captions.lock().unwrap();
            let dates = self.dates.lock().unwrap();
            let mut found: Vec<ChannelMessage> = self
                .blobs
                .lock()
                .unwrap()
                .keys()
                .filter(|(channel_id, id)| *channel_id == channel.channel_id && *id > after)
                .map(|key| ChannelMessage {
                    id: key.1,
                    date: dates.get(key).copied().unwrap_or_default(),
                    caption: captions.get(key).cloned().unwrap_or_default(),
                })
                .collect();
            found.sort_by_key(|message| message.id);
            Ok(found)
        })
    }

    fn existing_messages<'a>(
        &'a self,
        channel: &'a TelegramChannelInfo,
        message_ids: &'a [i64],
    ) -> Pin<Box<dyn Future<Output = Result<HashSet<i64>, TelegramError>> + Send + 'a>> {
        Box::pin(async move {
            let kept = message_ids.iter().copied();
            Ok(kept
                .filter(|&id| self.blob_exists(channel.channel_id, id))
                .collect())
        })
    }

    fn server_time<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<i64, TelegramError>> + Send + 'a>> {
        Box::pin(async move { Ok(*self.clock.lock().unwrap()) })
    }
}

impl MockBlobTransport {
    fn read_mock_slice(
        &self,
        channel_id: i64,
        message_id: i64,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, TelegramError> {
        let blobs = self.blobs.lock().unwrap();
        let data = blobs
            .get(&(channel_id, message_id))
            .ok_or(TelegramError::ChannelNotFound)?;
        let start = usize::try_from(offset)
            .map_err(|_| TelegramError::Transport("offset overflow".to_owned()))?;
        if start >= data.len() {
            return Ok(Vec::new());
        }
        let end = start.saturating_add(limit).min(data.len());
        Ok(data[start..end].to_vec())
    }
}
