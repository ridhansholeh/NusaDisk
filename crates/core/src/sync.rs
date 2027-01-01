//! Sync beberapa perangkat lewat channel Telegram.
//!
//! Tiap perubahan dikirim sebagai catatan kecil terenkripsi. Semua perangkat menerapkan
//! catatan yang sama menurut nomor pesannya, sehingga isi vault-nya sama. Aturan
//! konfliknya ada di `db/sync.rs`.

use std::collections::HashSet;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::{BLOB_ID_LEN, RootKey};
use crate::db::{BlobRecord, DbError, SyncApplied, VaultDb};
use crate::recovery::{
    CHECKPOINT_CAPTION_PREFIX, INDEX_SNAPSHOT_CAPTION_PREFIX, RecoveryError,
    backup_index_snapshot_with_retention, caption_number, list_snapshots, open_checkpoint,
};
use crate::telegram::{BlobTransport, ChannelMessage, TelegramChannelInfo, TelegramError};

/// Awalan caption catatan perubahan.
pub const LOG_CAPTION_PREFIX: &str = "NUSADISK_LOG_v1";
const ANY_LOG_PREFIX: &str = "NUSADISK_LOG_v";
const ANY_INDEX_PREFIX: &str = "NUSADISK_INDEX_v";
/// Jeda pengambilan catatan baru.
// ponytail: pengambilan berkala; ganti dengan notifikasi Telegram bila 15 detik terasa lambat.
pub const POLL_SECS: u64 = 15;
/// Jeda penggabungan perubahan lokal sebelum dikirim.
pub const PUSH_DELAY_SECS: u64 = 2;
/// Blob yang tidak dipakai lagi disimpan selama ini sebelum dihapus dari Telegram.
pub const BLOB_GRACE_SECS: i64 = 24 * 60 * 60;
const LOGS_PER_CHECKPOINT: i64 = 200;

const LOG_MAGIC: &[u8; 8] = b"NDLOG001";
const LOG_KEY_CONTEXT: &str = "nusadisk-sync-log-v1";
const VAULT_TAG_CONTEXT: &str = "nusadisk-sync-vault-tag-v1";
const TAG_LEN: usize = 8;
const NONCE_LEN: usize = 24;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("telegram error: {0}")]
    Telegram(#[from] TelegramError),
    #[error("checkpoint error: {0}")]
    Checkpoint(#[from] RecoveryError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("this channel holds sync data of another vault")]
    OtherVault,
    #[error("a sync message is corrupt")]
    Corrupt,
    #[error("this vault was changed by a newer NusaDisk version; update this app")]
    NeedsUpdate,
}

/// Penyebab sync berhenti, untuk ditampilkan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFailure {
    NotConnected,
    NeedsUpdate,
    OtherVault,
    Other(String),
}

impl From<&SyncError> for SyncFailure {
    fn from(err: &SyncError) -> Self {
        match err {
            SyncError::NeedsUpdate => Self::NeedsUpdate,
            SyncError::OtherVault => Self::OtherVault,
            other => Self::Other(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    pub enabled: bool,
    /// Sync aktif di perangkat lain, tetapi perangkat ini belum bergabung.
    pub available: bool,
    /// Sedang mengaktifkan atau bergabung.
    pub working: bool,
    pub last_synced_at: Option<i64>,
    pub error: Option<SyncFailure>,
    /// Ada perangkat yang masih memakai versi tanpa sync.
    pub old_version_seen: bool,
}

/// Potongan isi file beserta blob tempatnya berada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncExtent {
    pub blob: BlobRecord,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub size: u64,
    pub mime_type: Option<String>,
    pub hash: Option<[u8; 32]>,
    pub extents: Vec<SyncExtent>,
}

/// Keadaan lengkap satu file atau folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeState {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub folder: bool,
    pub created_at: i64,
    pub modified_at: i64,
    pub deleted_at: Option<i64>,
    pub version_of: Option<String>,
    /// Kosong untuk folder.
    pub content: Option<FileContent>,
}

impl NodeState {
    pub fn hash(&self) -> Option<[u8; 32]> {
        self.content.as_ref().and_then(|content| content.hash)
    }

    pub fn size(&self) -> u64 {
        self.content.as_ref().map_or(0, |content| content.size)
    }

    pub fn extents(&self) -> impl Iterator<Item = &SyncExtent> {
        self.content.iter().flat_map(|content| &content.extents)
    }

    pub fn message_ids(&self) -> impl Iterator<Item = i64> {
        self.extents().map(|extent| extent.blob.message_id)
    }
}

/// Perubahan satu node: keadaan akhirnya, bagian yang berubah, dan acuan yang dilihat
/// pengirim saat mengubahnya.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub id: String,
    /// Kosong bila dihapus permanen.
    pub node: Option<NodeState>,
    pub new: bool,
    pub moved: bool,
    pub edited: bool,
    /// Masuk atau keluar Sampah.
    pub trashed: bool,
    pub base_hash: Option<[u8; 32]>,
    pub base_deleted: bool,
}

impl Change {
    pub fn between(id: String, base: Option<&NodeState>, node: Option<NodeState>) -> Self {
        let differs = |pick: fn(&NodeState, &NodeState) -> bool| match (base, &node) {
            (Some(old), Some(new)) => pick(old, new),
            (None, Some(_)) => true,
            (_, None) => false,
        };
        Self {
            new: base.is_none(),
            moved: differs(|a, b| a.parent_id != b.parent_id || a.name != b.name),
            edited: differs(|a, b| a.content != b.content),
            trashed: differs(|a, b| a.deleted_at != b.deleted_at || a.version_of != b.version_of),
            base_hash: base.and_then(NodeState::hash),
            base_deleted: base.is_some_and(|base| base.deleted_at.is_some()),
            id,
            node,
        }
    }

    /// Node lama yang masuk Sampah atau dihapus permanen.
    pub fn is_removal(&self) -> bool {
        match &self.node {
            Some(node) => !self.new && self.trashed && node.deleted_at.is_some(),
            None => true,
        }
    }
}

/// Thumbnail tetap terenkripsi; `webp` dalam Base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncThumb {
    pub node_id: String,
    pub width: i64,
    pub height: i64,
    pub webp: String,
    pub updated_at: i64,
    /// Isi file yang digambarkan thumbnail ini.
    pub hash: Option<[u8; 32]>,
}

/// Isi satu catatan perubahan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncLog {
    /// Catatan yang terkirim dua kali hanya diterapkan sekali.
    pub op_id: String,
    pub changes: Vec<Change>,
    pub thumbs: Vec<SyncThumb>,
    pub wrapped_root_key: Option<String>,
}

/// `magic || sidik vault || nonce || XChaCha20-Poly1305(zstd(json))`
pub fn encode_log(log: &SyncLog, key: &RootKey) -> Result<Vec<u8>, SyncError> {
    let json = serde_json::to_vec(log).map_err(|_| SyncError::Corrupt)?;
    let compressed = zstd::stream::encode_all(json.as_slice(), 3)?;
    let mut out = log_header(key);
    let mut nonce = [0; NONCE_LEN];
    rand::fill(&mut nonce);
    let sealed = log_cipher(key)
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &compressed,
                aad: &out,
            },
        )
        .map_err(|_| SyncError::Corrupt)?;
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub fn decode_log(raw: &[u8], key: &RootKey) -> Result<SyncLog, SyncError> {
    let header = log_header(key);
    let (found, rest) = raw
        .split_at_checked(header.len())
        .ok_or(SyncError::Corrupt)?;
    if !found.starts_with(LOG_MAGIC) {
        return Err(SyncError::Corrupt);
    }
    if found != header {
        return Err(SyncError::OtherVault);
    }
    let (nonce, sealed) = rest
        .split_first_chunk::<NONCE_LEN>()
        .ok_or(SyncError::Corrupt)?;
    let compressed = log_cipher(key)
        .decrypt(
            nonce.into(),
            Payload {
                msg: sealed,
                aad: &header,
            },
        )
        .map_err(|_| SyncError::Corrupt)?;
    let json = zstd::stream::decode_all(compressed.as_slice()).map_err(|_| SyncError::Corrupt)?;
    serde_json::from_slice(&json).map_err(|_| SyncError::Corrupt)
}

fn log_header(key: &RootKey) -> Vec<u8> {
    let tag = blake3::derive_key(VAULT_TAG_CONTEXT, key.as_bytes());
    [LOG_MAGIC.as_slice(), &tag[..TAG_LEN]].concat()
}

fn log_cipher(key: &RootKey) -> XChaCha20Poly1305 {
    let key = blake3::derive_key(LOG_KEY_CONTEXT, key.as_bytes());
    XChaCha20Poly1305::new((&key).into())
}

/// Sambungan ke channel milik vault yang sedang terbuka.
#[derive(Clone, Copy)]
pub struct SyncChannel<'a> {
    pub transport: &'a dyn BlobTransport,
    pub channel: &'a TelegramChannelInfo,
    pub key: &'a RootKey,
}

/// Hasil satu putaran sync.
#[derive(Debug, Default)]
pub struct SyncOutcome {
    pub changed: bool,
    pub orphan_blob_ids: Vec<[u8; BLOB_ID_LEN]>,
    /// Checkpoint perlu dibuat; `true` bila yang lama harus ikut dihapus.
    pub checkpoint: Option<bool>,
}

/// Hasil mengaktifkan sync di perangkat ini.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncActivation {
    /// Sync sudah aktif di perangkat lain, dan perangkat ini bergabung.
    pub joined: bool,
    /// File di perangkat ini yang datanya sudah tidak ada di Telegram.
    pub unavailable: usize,
}

impl SyncChannel<'_> {
    /// Mengambil catatan baru lalu mengirim perubahan lokal. `db` harus dari
    /// [`VaultDb::open_for_sync`].
    pub async fn run(&self, db: &mut VaultDb, now: i64) -> Result<SyncOutcome, SyncError> {
        if db.sync_activating()? {
            // Aplikasi tertutup sebelum checkpoint pertamanya terkirim.
            db.disable_sync()?;
            self.activate(db, now).await?;
        }
        let mut applied = db.settle_held_nodes(now)?;
        self.pull(db, &mut applied, now).await?;
        let mut sent = None;
        while let Some(log) = db.next_sync_log(now)? {
            if sent.as_ref() == Some(&log.op_id) {
                // Pesannya belum terlihat; `op_id` mencegahnya diterapkan dua kali.
                break;
            }
            let bytes = encode_log(&log, self.key)?;
            let caption = format!("{LOG_CAPTION_PREFIX} bytes={}", bytes.len());
            self.transport
                .upload_snapshot_document(self.channel, "nusadisk-sync.ndlog", &caption, &bytes)
                .await?;
            sent = Some(log.op_id);
            self.pull(db, &mut applied, now).await?;
        }

        let mut checkpoint = None;
        if sent.is_some() && db.sync_logs_since_checkpoint()? >= LOGS_PER_CHECKPOINT {
            checkpoint = Some(false);
        }
        if db.next_sync_log(now)?.is_none() && db.has_due_blobs(now - BLOB_GRACE_SECS)? {
            // Jam komputer bisa salah, jadi jedanya dihitung dari waktu server.
            let server_now = self.transport.server_time().await?;
            if db.release_due_blobs(server_now - BLOB_GRACE_SECS, now)? > 0 {
                checkpoint = Some(true);
            }
        }
        Ok(SyncOutcome {
            changed: applied.changed,
            orphan_blob_ids: applied.orphan_blob_ids,
            checkpoint,
        })
    }

    async fn pull(
        &self,
        db: &mut VaultDb,
        applied: &mut SyncApplied,
        now: i64,
    ) -> Result<(), SyncError> {
        let cursor = db.sync_cursor()?;
        let messages = self
            .transport
            .list_messages_after(self.channel, cursor)
            .await?;
        let is_newer = |caption: &str, any: &str, known: &[&str]| {
            caption.starts_with(any) && !known.iter().any(|known| caption.starts_with(known))
        };
        if messages.iter().any(|message| {
            is_newer(&message.caption, ANY_LOG_PREFIX, &[LOG_CAPTION_PREFIX])
                || is_newer(
                    &message.caption,
                    ANY_INDEX_PREFIX,
                    &[INDEX_SNAPSHOT_CAPTION_PREFIX, CHECKPOINT_CAPTION_PREFIX],
                )
        }) {
            return Err(SyncError::NeedsUpdate);
        }

        // Cadangan format lama yang muncul setelah sync aktif berasal dari versi lama.
        let mut active = cursor > db.sync_checkpoint()?;
        let number = |message: &ChannelMessage, name| {
            caption_number(&message.caption, name).unwrap_or_default()
        };
        let checkpoints = || {
            let found = messages.iter();
            found.filter(|message| message.caption.starts_with(CHECKPOINT_CAPTION_PREFIX))
        };
        if let Some(message) = checkpoints().max_by_key(|m| (number(m, "upto"), m.id)) {
            let upto = number(message, "upto");
            if checkpoints().any(|message| number(message, "floor") > cursor) {
                // Catatan yang belum sempat diterapkan sudah dipangkas.
                let source = open_checkpoint(self, message.id).await?;
                applied.merge(db.reset_from_checkpoint(source.db(), now)?);
            }
            db.set_sync_checkpoint(upto)?;
        }

        let cursor = db.sync_cursor()?;
        for message in &messages {
            let caption = message.caption.as_str();
            if caption.starts_with(INDEX_SNAPSHOT_CAPTION_PREFIX) {
                if active {
                    db.mark_old_device_seen(message.date)?;
                }
                continue;
            }
            let is_log = caption.starts_with(LOG_CAPTION_PREFIX);
            active |= is_log || caption.starts_with(CHECKPOINT_CAPTION_PREFIX);
            if !is_log || message.id <= cursor {
                continue;
            }
            let raw = self
                .transport
                .download_full_blob(self.channel, message.id)
                .await?;
            if caption_number(caption, "bytes").is_some_and(|size| size != raw.len() as i64) {
                // Unduhan terpotong. Bila dilewati, isi perangkat ini akan berbeda.
                return Err(SyncError::Corrupt);
            }
            match decode_log(&raw, self.key) {
                Ok(log) => applied.merge(db.apply_sync_log(&log, message.id, message.date)?),
                // Semua perangkat melewatinya. Bila catatan sendiri yang rusak, isinya
                // masih tersimpan dan dikirim lagi.
                Err(err) => tracing::warn!(?err, message_id = message.id, "skipping sync log"),
            }
        }
        if let Some(last) = messages.last()
            && last.id > db.sync_cursor()?
        {
            db.set_sync_cursor(last.id)?;
        }
        Ok(())
    }

    /// Mengaktifkan sync, atau bergabung bila perangkat lain sudah mengaktifkannya.
    pub async fn activate(&self, db: &mut VaultDb, now: i64) -> Result<SyncActivation, SyncError> {
        if let Some(existing) = self.checkpoints().await?.first() {
            return self.join(db, *existing, now).await;
        }
        db.enable_sync()?;
        let published = backup_index_snapshot_with_retention(
            db,
            self.transport,
            self.key,
            self.channel,
            now,
            false,
        )
        .await;
        let own = match published {
            Ok(result) => result.outcome.message_id,
            Err(err) => {
                db.disable_sync()?;
                return Err(err.into());
            }
        };
        // Dua perangkat yang mengaktifkan bersamaan: yang lebih dulu menjadi dasar.
        let earlier = self.checkpoints().await?.into_iter().rfind(|&id| id < own);
        if let Some(earlier) = earlier {
            db.disable_sync()?;
            self.transport.delete_messages(self.channel, &[own]).await?;
            return self.join(db, earlier, now).await;
        }
        db.set_sync_cursor(own - 1)?;
        db.finish_sync_activation()?;
        // Cadangan format lama sudah usang sejak checkpoint pertama ada.
        let old: Vec<i64> = self
            .transport
            .list_snapshot_messages(self.channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
            .await?
            .into_iter()
            .map(|message| message.message_id)
            .collect();
        db.enqueue_pending_telegram_deletes(self.channel.channel_id, &old, "snapshot", now)?;
        Ok(SyncActivation {
            joined: false,
            unavailable: 0,
        })
    }

    /// Checkpoint di channel, dari yang terbaik.
    async fn checkpoints(&self) -> Result<Vec<i64>, SyncError> {
        let list = list_snapshots(self.transport, self.channel, CHECKPOINT_CAPTION_PREFIX).await?;
        Ok(list.into_iter().map(|message| message.message_id).collect())
    }

    async fn join(
        &self,
        db: &mut VaultDb,
        message_id: i64,
        now: i64,
    ) -> Result<SyncActivation, SyncError> {
        let source = match open_checkpoint(self, message_id).await {
            Err(RecoveryError::DecryptionFailed) => return Err(SyncError::OtherVault),
            other => other?,
        };
        let mine = db.blobs_missing_from(source.db())?;
        let existing = self
            .transport
            .existing_messages(self.channel, &mine)
            .await?;
        let lost: HashSet<i64> = mine
            .into_iter()
            .filter(|id| !existing.contains(id))
            .collect();
        let unavailable = db.join_sync(source.db(), &lost, now)?;
        Ok(SyncActivation {
            joined: true,
            unavailable,
        })
    }
}

#[cfg(test)]
#[path = "tests/sync.rs"]
mod tests;
