//! Backup & pemulihan bencana (*disaster recovery*) indeks SQLite terenkripsi
//! (`NUSADISK_INDEX_v1`) yang di-pin pada Private Channel Telegram.
//!
//! Format envelope:
//! `magic("NDIDX001") [8B] || wrapped_len [u32 LE] || wrapped_root_key_json [wrapped_len B]`
//! `|| nonce [24B] || XChaCha20-Poly1305(zstd(sanitized_sqlite_bytes), aad = magic || wrapped_json)`

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use thiserror::Error;
use uuid::Uuid;

use crate::crypto::{CryptoError, RootKey, WrappedRootKey, parse_recovery_key, unwrap_root_key};
use crate::db::{DbError, VaultDb};
use crate::sync::SyncChannel;
use crate::telegram::{BlobTransport, SnapshotMessageRef, TelegramChannelInfo, TelegramError};
use crate::vault::META_WRAPPED_ROOT_KEY;

/// Awalan caption pesan Telegram untuk snapshot indeks.
pub const INDEX_SNAPSHOT_CAPTION_PREFIX: &str = "NUSADISK_INDEX_v1";
/// Awalan caption checkpoint vault yang memakai sync.
pub const CHECKPOINT_CAPTION_PREFIX: &str = "NUSADISK_INDEX_v2";
/// Jumlah generasi snapshot `.ndidx` yang dipertahankan pada mode normal
/// (1 pinned terbaru + 2 rollback point di riwayat channel).
pub const NORMAL_SNAPSHOT_RETENTION: usize = 3;
/// Jendela debounce (detik) untuk mutasi biasa sebelum mengunggah snapshot baru.
pub const BACKUP_DEBOUNCE_SECS: u64 = 12;
const INDEX_SNAPSHOT_MAGIC: &[u8; 8] = b"NDIDX001";
const INDEX_KEY_CONTEXT: &str = "nusadisk-index-v1";
const NONCE_LEN: usize = 24;

/// Key metadata SQLite untuk ID pesan snapshot terakhir.
pub const META_LAST_SNAPSHOT_MSG_ID: &str = "last_snapshot_msg_id";
/// Key metadata SQLite untuk timestamp Unix snapshot terakhir.
pub const META_LAST_SNAPSHOT_AT: &str = "last_snapshot_at";
/// Key metadata SQLite untuk ID pesan snapshot terbaru yang menunggu di-pin ulang.
pub const META_PENDING_PIN_MSG_ID: &str = "pending_pin_snapshot_msg_id";

/// Ringkasan hasil backup snapshot indeks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBackupOutcome {
    pub message_id: i64,
    pub cipher_size: u64,
    pub created_at: i64,
}

/// Ringkasan backup snapshot lengkap beserta hasil unpin & pruning versi lama.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBackupResult {
    pub outcome: SnapshotBackupOutcome,
    pub pinned: bool,
    pub pin_retry_after_secs: Option<u64>,
    pub unpinned_count: usize,
    pub deleted_old_snapshots: usize,
    pub queued_old_snapshots: usize,
}

/// Error backup atau restore snapshot indeks.
#[derive(Debug, Error)]
pub enum RecoveryError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("crypto error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("telegram error: {0}")]
    Telegram(#[from] TelegramError),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("sync is active on another device; join it first")]
    SyncActiveElsewhere,
    #[error("missing wrapped_root_key in vault metadata")]
    MissingWrappedRootKey,
    #[error("passphrase or recovery key is required to restore snapshot")]
    MissingCredentials,
    #[error("invalid or corrupted index snapshot format")]
    InvalidSnapshot,
    #[error("snapshot decryption failed (wrong key or tampered data)")]
    DecryptionFailed,
    #[error("restored SQLite database failed integrity check")]
    IntegrityCheckFailed,
}

fn derive_index_key(root_key: &RootKey) -> [u8; 32] {
    blake3::derive_key(INDEX_KEY_CONTEXT, root_key.as_bytes())
}

/// Cadangan terbaik di channel, dari vault dengan maupun tanpa sync.
pub async fn find_index_snapshot(
    transport: &dyn BlobTransport,
    channel: &TelegramChannelInfo,
) -> Result<Option<SnapshotMessageRef>, TelegramError> {
    let mut list = list_snapshots(transport, channel, CHECKPOINT_CAPTION_PREFIX).await?;
    if !list.is_empty() {
        return Ok(Some(list.swap_remove(0)));
    }
    transport
        .find_latest_snapshot(channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
        .await
}

/// Awalan caption cadangan indeks vault ini.
pub fn snapshot_caption_prefix(db: &VaultDb) -> Result<&'static str, DbError> {
    Ok(if db.sync_enabled()? {
        CHECKPOINT_CAPTION_PREFIX
    } else {
        INDEX_SNAPSHOT_CAPTION_PREFIX
    })
}

/// Angka `name=...` di caption checkpoint.
pub(crate) fn caption_number(caption: &str, name: &str) -> Option<i64> {
    let mut words = caption.split_whitespace();
    words.find_map(|word| word.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

/// Cadangan indeks di channel, dari yang terbaik. Checkpoint diurutkan menurut catatan
/// yang tercakup: perangkat yang tertinggal bisa mengunggah checkpoint lama belakangan.
pub(crate) async fn list_snapshots(
    transport: &dyn BlobTransport,
    channel: &TelegramChannelInfo,
    prefix: &str,
) -> Result<Vec<SnapshotMessageRef>, TelegramError> {
    let mut list = transport.list_snapshot_messages(channel, prefix).await?;
    list.sort_by_key(|m| Reverse((caption_number(&m.caption, "upto"), m.message_id)));
    Ok(list)
}

/// `floor` hanya dipakai checkpoint: catatan sampai nomor itu sudah dipangkas. Kosong
/// berarti semua catatan yang tercakup.
fn build_encrypted_snapshot_envelope(
    db: &VaultDb,
    root_key: &RootKey,
    now: i64,
    floor: Option<i64>,
) -> Result<(String, String, Vec<u8>), RecoveryError> {
    let wrapped_json = db
        .get_meta(META_WRAPPED_ROOT_KEY)?
        .ok_or(RecoveryError::MissingWrappedRootKey)?;

    let tmp_db_path = std::env::temp_dir().join(format!("nusadisk-snapshot-{}.db", Uuid::now_v7()));
    db.vacuum_into(&tmp_db_path)?;
    let mut suffix = String::new();
    let sanitized_bytes = {
        let snap_db = VaultDb::open(&tmp_db_path)?;
        if snap_db.sync_enabled()? {
            snap_db.reduce_to_shared_state()?;
            let upto = snap_db.sync_cursor()?;
            suffix = format!(" upto={upto} floor={}", floor.unwrap_or(upto));
        } else {
            snap_db.sanitize_for_snapshot()?;
        }
        drop(snap_db);
        let bytes = fs::read(&tmp_db_path)?;
        let _ = fs::remove_file(&tmp_db_path);
        let _ = fs::remove_file(tmp_db_path.with_extension("db-wal"));
        let _ = fs::remove_file(tmp_db_path.with_extension("db-shm"));
        bytes
    };

    let compressed = zstd::stream::encode_all(sanitized_bytes.as_slice(), 3)?;
    let wrapped_len =
        u32::try_from(wrapped_json.len()).map_err(|_| RecoveryError::InvalidSnapshot)?;

    let mut aad = Vec::with_capacity(INDEX_SNAPSHOT_MAGIC.len() + wrapped_json.len());
    aad.extend_from_slice(INDEX_SNAPSHOT_MAGIC);
    aad.extend_from_slice(&wrapped_json);

    let key = derive_index_key(root_key);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let mut nonce = [0u8; NONCE_LEN];
    rand::fill(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: &compressed,
                aad: &aad,
            },
        )
        .map_err(|_| RecoveryError::DecryptionFailed)?;

    let mut envelope = Vec::with_capacity(
        INDEX_SNAPSHOT_MAGIC.len() + 4 + wrapped_json.len() + NONCE_LEN + ciphertext.len(),
    );
    envelope.extend_from_slice(INDEX_SNAPSHOT_MAGIC);
    envelope.extend_from_slice(&wrapped_len.to_le_bytes());
    envelope.extend_from_slice(&wrapped_json);
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&ciphertext);

    let filename = format!("nusadisk-index-{now}.ndidx");
    let caption = format!(
        "{} ts={now} bytes={}{suffix}",
        snapshot_caption_prefix(db)?,
        envelope.len()
    );
    Ok((filename, caption, envelope))
}

/// Membuat snapshot konsisten SQLite (tanpa `bot_workers` & `transfer_jobs`),
/// mengompresi dengan `zstd`, mengenkripsi dengan kunci turunan `RootKey`,
/// mengunggah & mem-pin ke `channel`.
pub async fn backup_index_snapshot(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    now: i64,
) -> Result<SnapshotBackupOutcome, RecoveryError> {
    let (filename, caption, envelope) = build_encrypted_snapshot_envelope(db, root_key, now, None)?;
    let uploaded = transport
        .upload_and_pin_snapshot(channel, &filename, &caption, &envelope)
        .await?;

    let _ = db.set_meta(
        META_LAST_SNAPSHOT_MSG_ID,
        &uploaded.message_id.to_le_bytes(),
    );
    let _ = db.set_meta(META_LAST_SNAPSHOT_AT, &now.to_le_bytes());

    Ok(SnapshotBackupOutcome {
        message_id: uploaded.message_id,
        cipher_size: uploaded.cipher_size,
        created_at: now,
    })
}

/// Mengunggah snapshot indeks baru dengan urutan **delete-before-unpin** agar
/// tidak memicu `FLOOD_WAIT` pada `messages.updatePinnedMessage`, serta
/// menyimpan `META_PENDING_PIN_MSG_ID` untuk retry otomatis bila pin gagal.
pub async fn backup_index_snapshot_with_retention(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    root_key: &RootKey,
    channel: &TelegramChannelInfo,
    now: i64,
    purge_old_snapshots: bool,
) -> Result<SnapshotBackupResult, RecoveryError> {
    let synced = db.sync_enabled()?;
    let prefix = snapshot_caption_prefix(db)?;
    let mut floor = None;
    if !synced {
        // Cadangan format lama akan menutupi checkpoint perangkat lain.
        let list = transport.list_snapshot_messages(channel, CHECKPOINT_CAPTION_PREFIX);
        if !list.await?.is_empty() {
            return Err(RecoveryError::SyncActiveElsewhere);
        }
    }
    if synced && !purge_old_snapshots {
        // Perangkat yang tertinggal masih bisa menyusul dari catatan yang belum
        // tercakup checkpoint tertua yang dipertahankan.
        let kept = list_snapshots(transport, channel, prefix).await?;
        let oldest = kept.get(NORMAL_SNAPSHOT_RETENTION - 2);
        floor = Some(
            oldest
                .and_then(|m| caption_number(&m.caption, "upto"))
                .unwrap_or(0)
                .min(db.sync_cursor()?),
        );
    }
    let (filename, caption, envelope) =
        build_encrypted_snapshot_envelope(db, root_key, now, floor)?;
    let uploaded = transport
        .upload_snapshot_document(channel, &filename, &caption, &envelope)
        .await?;
    let outcome = SnapshotBackupOutcome {
        message_id: uploaded.message_id,
        cipher_size: uploaded.cipher_size,
        created_at: now,
    };

    let _ = db.set_meta(META_LAST_SNAPSHOT_MSG_ID, &outcome.message_id.to_le_bytes());
    let _ = db.set_meta(META_LAST_SNAPSHOT_AT, &now.to_le_bytes());

    let mut unpinned_count = 0usize;
    let mut deleted_old_snapshots = 0usize;
    let mut queued_old_snapshots = 0usize;

    let older = match list_snapshots(transport, channel, prefix).await {
        Ok(list) => list
            .into_iter()
            .filter(|m| m.message_id != outcome.message_id)
            .collect::<Vec<_>>(),
        Err(err) => {
            tracing::warn!(?err, "failed to list existing index snapshots for pruning");
            Vec::new()
        }
    };

    // Langkah A: hapus snapshot lama TERLEBIH DAHULU.
    // Menghapus pesan di Telegram otomatis melepas pin tanpa memanggil updatePinnedMessage.
    let keep_old = if purge_old_snapshots {
        0
    } else {
        NORMAL_SNAPSHOT_RETENTION.saturating_sub(1)
    };
    let (retained, to_delete) = if older.len() > keep_old {
        older.split_at(keep_old)
    } else {
        (older.as_slice(), &[][..])
    };
    let upto = caption_number(&caption, "upto");
    let mut to_delete_ids: Vec<i64> = to_delete
        .iter()
        .filter(|m| caption_number(&m.caption, "upto") <= upto)
        .map(|m| m.message_id)
        .collect();
    if synced {
        let floor = caption_number(&caption, "floor").unwrap_or(0);
        db.set_sync_checkpoint(upto.unwrap_or(0))?;
        // Catatan yang lebih lama sudah dihapus saat checkpoint sebelumnya dibuat.
        let pruned = older
            .iter()
            .filter_map(|m| caption_number(&m.caption, "floor"));
        to_delete_ids.extend(db.sync_log_messages(pruned.max().unwrap_or(0), floor)?);
    }
    if !to_delete_ids.is_empty() {
        let _ = db.enqueue_pending_telegram_deletes(
            channel.channel_id,
            &to_delete_ids,
            "snapshot",
            now,
        );
        match transport.delete_messages(channel, &to_delete_ids).await {
            Ok(_) => {
                let _ = db.remove_pending_telegram_deletes(channel.channel_id, &to_delete_ids);
                deleted_old_snapshots = to_delete_ids.len();
            }
            Err(err) => {
                let err_str = err.to_string();
                let _ = db.record_pending_telegram_delete_error(
                    channel.channel_id,
                    &to_delete_ids,
                    &err_str,
                );
                queued_old_snapshots = to_delete_ids.len();
                tracing::warn!(
                    ?err,
                    count = to_delete_ids.len(),
                    "failed to delete old index snapshots; queued for retry"
                );
            }
        }
    }

    // Langkah B: pin snapshot terbaru. Hanya unpin retained snapshot jika pin baru sukses.
    let (pinned, pin_retry_after_secs) =
        match transport.pin_message(channel, outcome.message_id).await {
            Ok(()) => {
                let _ = db.delete_meta(META_PENDING_PIN_MSG_ID);
                for msg in retained {
                    if msg.is_pinned {
                        match transport.unpin_message(channel, msg.message_id).await {
                            Ok(()) => unpinned_count += 1,
                            Err(TelegramError::FloodWait { seconds }) => {
                                tracing::warn!(
                                    seconds,
                                    message_id = msg.message_id,
                                    "unpinning retained snapshot hit flood wait; stopping"
                                );
                                break;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    ?err,
                                    message_id = msg.message_id,
                                    "failed to unpin retained index snapshot"
                                );
                            }
                        }
                    }
                }
                (true, None)
            }
            Err(err) => {
                let retry_after = match err {
                    TelegramError::FloodWait { seconds } => seconds.saturating_add(2),
                    _ => 30,
                };
                let _ = db.set_meta(META_PENDING_PIN_MSG_ID, &outcome.message_id.to_le_bytes());
                tracing::warn!(
                    ?err,
                    message_id = outcome.message_id,
                    retry_after_secs = retry_after,
                    "failed to pin new index snapshot; scheduled automatic retry"
                );
                (false, Some(retry_after))
            }
        };

    Ok(SnapshotBackupResult {
        outcome,
        pinned,
        pin_retry_after_secs,
        unpinned_count,
        deleted_old_snapshots,
        queued_old_snapshots,
    })
}

/// Mencoba ulang pin snapshot terbaru yang tertunda di `META_PENDING_PIN_MSG_ID`.
/// Mengembalikan `None` bila selesai (atau tidak ada pending pin), atau
/// `Some(delay_secs)` bila masih perlu diulang nanti.
pub async fn retry_pending_snapshot_pin(
    db: &VaultDb,
    transport: &dyn BlobTransport,
    channel: &TelegramChannelInfo,
) -> Option<u64> {
    let pending_id = db
        .get_meta(META_PENDING_PIN_MSG_ID)
        .ok()
        .flatten()
        .and_then(|b| b.try_into().ok())
        .map(i64::from_le_bytes)?;

    let latest_id = load_last_snapshot_meta(db).1;
    let target_id = latest_id
        .filter(|&id| id > pending_id)
        .unwrap_or(pending_id);

    match transport.pin_message(channel, target_id).await {
        Ok(()) => {
            let _ = db.delete_meta(META_PENDING_PIN_MSG_ID);
            if let Ok(list) = transport
                .list_snapshot_messages(
                    channel,
                    snapshot_caption_prefix(db).unwrap_or(INDEX_SNAPSHOT_CAPTION_PREFIX),
                )
                .await
            {
                for msg in list
                    .into_iter()
                    .filter(|m| m.message_id != target_id && m.is_pinned)
                    .take(NORMAL_SNAPSHOT_RETENTION)
                {
                    if let Err(err) = transport.unpin_message(channel, msg.message_id).await {
                        tracing::warn!(
                            ?err,
                            message_id = msg.message_id,
                            "failed to unpin older snapshot during pin retry"
                        );
                        break;
                    }
                }
            }
            None
        }
        Err(TelegramError::FloodWait { seconds }) => Some(seconds.saturating_add(2)),
        Err(err) => {
            tracing::warn!(
                ?err,
                message_id = target_id,
                "retrying snapshot pin failed; will retry later"
            );
            Some(30)
        }
    }
}

/// Membuka isi snapshot. `root_key` menerima Root Key terbungkus dari snapshot itu.
fn open_envelope(
    envelope: &[u8],
    root_key: impl FnOnce(&[u8]) -> Result<RootKey, RecoveryError>,
) -> Result<(RootKey, Vec<u8>), RecoveryError> {
    let header_len = INDEX_SNAPSHOT_MAGIC.len() + 4;
    if envelope.len() <= header_len + NONCE_LEN || &envelope[..8] != INDEX_SNAPSHOT_MAGIC {
        return Err(RecoveryError::InvalidSnapshot);
    }

    let wrapped_len = u32::from_le_bytes(
        envelope[8..12]
            .try_into()
            .map_err(|_| RecoveryError::InvalidSnapshot)?,
    ) as usize;
    let wrapped_end = header_len
        .checked_add(wrapped_len)
        .ok_or(RecoveryError::InvalidSnapshot)?;
    if envelope.len() <= wrapped_end + NONCE_LEN {
        return Err(RecoveryError::InvalidSnapshot);
    }

    let wrapped_json = &envelope[header_len..wrapped_end];
    let nonce = &envelope[wrapped_end..wrapped_end + NONCE_LEN];
    let ciphertext = &envelope[wrapped_end + NONCE_LEN..];

    let root_key = root_key(wrapped_json)?;

    let mut aad = Vec::with_capacity(INDEX_SNAPSHOT_MAGIC.len() + wrapped_json.len());
    aad.extend_from_slice(INDEX_SNAPSHOT_MAGIC);
    aad.extend_from_slice(wrapped_json);

    let nonce_arr: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| RecoveryError::InvalidSnapshot)?;
    let key = derive_index_key(&root_key);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let compressed = cipher
        .decrypt(
            (&nonce_arr).into(),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| RecoveryError::DecryptionFailed)?;

    let sqlite_bytes = zstd::stream::decode_all(compressed.as_slice())?;
    Ok((root_key, sqlite_bytes))
}

/// Checkpoint yang sudah diunduh; filenya dihapus saat tidak dipakai lagi.
pub(crate) struct Checkpoint {
    db: Option<VaultDb>,
    path: PathBuf,
}

impl Checkpoint {
    pub fn db(&self) -> &VaultDb {
        self.db.as_ref().expect("checkpoint is open")
    }
}

impl Drop for Checkpoint {
    fn drop(&mut self) {
        self.db = None;
        for extension in ["db", "db-wal", "db-shm"] {
            let _ = fs::remove_file(self.path.with_extension(extension));
        }
    }
}

pub(crate) async fn open_checkpoint(
    source: &SyncChannel<'_>,
    message_id: i64,
) -> Result<Checkpoint, RecoveryError> {
    let envelope = source
        .transport
        .download_full_blob(source.channel, message_id)
        .await?;
    let (_, bytes) = open_envelope(&envelope, |_| {
        Ok(RootKey::from_bytes(*source.key.as_bytes()))
    })?;
    let path = std::env::temp_dir().join(format!("nusadisk-checkpoint-{}.db", Uuid::now_v7()));
    let mut checkpoint = Checkpoint { db: None, path };
    write_private(&checkpoint.path, &bytes)?;
    let db = VaultDb::open(&checkpoint.path)?;
    if !db.integrity_check_ok()? {
        return Err(RecoveryError::IntegrityCheckFailed);
    }
    checkpoint.db = Some(db);
    Ok(checkpoint)
}

/// Folder sementara di Linux dipakai bersama, jadi filenya hanya untuk pemiliknya.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// Mengunduh, mendekripsi, memverifikasi integritas, dan memulihkan snapshot
/// indeks dari `channel` ke `dest_db_path`.
pub async fn restore_index_snapshot_to_path(
    transport: &dyn BlobTransport,
    channel: &TelegramChannelInfo,
    message_id: i64,
    passphrase: Option<&str>,
    recovery_key: Option<&str>,
    dest_db_path: &Path,
) -> Result<(RootKey, usize), RecoveryError> {
    let envelope = transport.download_full_blob(channel, message_id).await?;
    let (root_key, sqlite_bytes) = open_envelope(&envelope, |wrapped_json| {
        if let Some(rk) = recovery_key.filter(|s| !s.trim().is_empty()) {
            Ok(parse_recovery_key(rk)?)
        } else if let Some(pass) = passphrase.filter(|s| !s.is_empty()) {
            let wrapped: WrappedRootKey = serde_json::from_slice(wrapped_json)?;
            Ok(unwrap_root_key(&wrapped, pass.as_bytes())?)
        } else {
            Err(RecoveryError::MissingCredentials)
        }
    })?;
    if let Some(parent) = dest_db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_restore = dest_db_path.with_extension("restore.tmp");
    fs::write(&tmp_restore, &sqlite_bytes)?;

    let node_count = {
        let mut check_db = VaultDb::open(&tmp_restore)?;
        if !check_db.integrity_check_ok()? {
            let _ = fs::remove_file(&tmp_restore);
            return Err(RecoveryError::IntegrityCheckFailed);
        }
        check_db.finish_sync_restore()?;
        check_db.count_active_nodes()?
    };

    let _ = fs::remove_file(dest_db_path.with_extension("db-wal"));
    let _ = fs::remove_file(dest_db_path.with_extension("db-shm"));
    let _ = fs::remove_file(tmp_restore.with_extension("tmp-wal"));
    let _ = fs::remove_file(tmp_restore.with_extension("tmp-shm"));
    if dest_db_path.exists() {
        let _ = fs::remove_file(dest_db_path);
    }
    fs::rename(&tmp_restore, dest_db_path)?;

    Ok((root_key, node_count))
}

/// Membaca metadata waktu & message_id snapshot indeks terakhir dari `vault_meta`.
pub fn load_last_snapshot_meta(db: &VaultDb) -> (Option<i64>, Option<i64>) {
    let at = db
        .get_meta(META_LAST_SNAPSHOT_AT)
        .ok()
        .flatten()
        .and_then(|b| b.try_into().ok())
        .map(i64::from_le_bytes);
    let msg_id = db
        .get_meta(META_LAST_SNAPSHOT_MSG_ID)
        .ok()
        .flatten()
        .and_then(|b| b.try_into().ok())
        .map(i64::from_le_bytes);
    (at, msg_id)
}

#[cfg(test)]
#[path = "tests/recovery.rs"]
mod tests;
