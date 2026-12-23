//! Backup & pemulihan bencana (*disaster recovery*) indeks SQLite terenkripsi
//! (`NUSADISK_INDEX_v1`) yang di-pin pada Private Channel Telegram.
//!
//! Format envelope:
//! `magic("NDIDX001") [8B] || wrapped_len [u32 LE] || wrapped_root_key_json [wrapped_len B]`
//! `|| nonce [24B] || XChaCha20-Poly1305(zstd(sanitized_sqlite_bytes), aad = magic || wrapped_json)`

use std::fs;
use std::path::Path;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use thiserror::Error;
use uuid::Uuid;

use crate::crypto::{CryptoError, RootKey, WrappedRootKey, parse_recovery_key, unwrap_root_key};
use crate::db::{DbError, VaultDb};
use crate::telegram::{BlobTransport, TelegramChannelInfo, TelegramError};
use crate::vault::META_WRAPPED_ROOT_KEY;

/// Awalan caption pesan Telegram untuk snapshot indeks.
pub const INDEX_SNAPSHOT_CAPTION_PREFIX: &str = "NUSADISK_INDEX_v1";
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

fn build_encrypted_snapshot_envelope(
    db: &VaultDb,
    root_key: &RootKey,
    now: i64,
) -> Result<(String, String, Vec<u8>), RecoveryError> {
    let wrapped_json = db
        .get_meta(META_WRAPPED_ROOT_KEY)?
        .ok_or(RecoveryError::MissingWrappedRootKey)?;

    let tmp_db_path = std::env::temp_dir().join(format!("nusadisk-snapshot-{}.db", Uuid::now_v7()));
    db.vacuum_into(&tmp_db_path)?;
    let sanitized_bytes = {
        let snap_db = VaultDb::open(&tmp_db_path)?;
        snap_db.sanitize_for_snapshot()?;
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
        "{INDEX_SNAPSHOT_CAPTION_PREFIX} ts={now} bytes={}",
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
    let (filename, caption, envelope) = build_encrypted_snapshot_envelope(db, root_key, now)?;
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
    let (filename, caption, envelope) = build_encrypted_snapshot_envelope(db, root_key, now)?;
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

    let older = match transport
        .list_snapshot_messages(channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
        .await
    {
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
    let to_delete_ids: Vec<i64> = to_delete.iter().map(|m| m.message_id).collect();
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
                .list_snapshot_messages(channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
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

    let root_key = if let Some(rk) = recovery_key.filter(|s| !s.trim().is_empty()) {
        parse_recovery_key(rk)?
    } else if let Some(pass) = passphrase.filter(|s| !s.is_empty()) {
        let wrapped: WrappedRootKey = serde_json::from_slice(wrapped_json)?;
        unwrap_root_key(&wrapped, pass.as_bytes())?
    } else {
        return Err(RecoveryError::MissingCredentials);
    };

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
    if let Some(parent) = dest_db_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_restore = dest_db_path.with_extension("restore.tmp");
    fs::write(&tmp_restore, &sqlite_bytes)?;

    let node_count = {
        let check_db = VaultDb::open(&tmp_restore)?;
        if !check_db.integrity_check_ok()? {
            let _ = fs::remove_file(&tmp_restore);
            return Err(RecoveryError::IntegrityCheckFailed);
        }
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
mod tests {
    use super::*;
    use crate::crypto::KdfParams;
    use crate::db::{ThumbnailRecord, TransferDirection, TransferJobRecord, TransferStatus};
    use crate::telegram::MockBlobTransport;
    use crate::vault::initialize_new_vault;

    #[tokio::test]
    async fn backup_and_restore_snapshot_via_passphrase_and_recovery_key() {
        let dir = std::env::temp_dir().join(format!("nusadisk-recovery-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let src_db_path = dir.join("vault.db");
        let restored_pass_path = dir.join("restored_pass.db");
        let restored_rk_path = dir.join("restored_rk.db");

        let channel = TelegramChannelInfo {
            channel_id: 555,
            access_hash: 77,
            title: "Recovery Vault".to_owned(),
        };
        let transport = MockBlobTransport::new();

        let src_db = VaultDb::open(&src_db_path).unwrap();
        let (root_key, recovery_key) = initialize_new_vault(
            &src_db,
            "strong-passphrase-123",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();
        let folder = src_db.create_folder(None, "Foto", 100).unwrap();
        let file = src_db
            .create_file_node(
                Some(&folder.id),
                "bali.jpg",
                1234,
                Some("image/jpeg"),
                &[9u8; 32],
                101,
            )
            .unwrap();
        src_db
            .upsert_thumbnail(&ThumbnailRecord {
                node_id: file.id.clone(),
                width: 200,
                height: 150,
                encrypted_webp: vec![11, 22, 33],
                updated_at: 102,
            })
            .unwrap();
        src_db
            .insert_transfer_job(&TransferJobRecord {
                id: "local-only-job".to_owned(),
                direction: TransferDirection::Upload,
                node_id: None,
                local_path: "C:\\temp\\bali.jpg".to_owned(),
                target_parent: None,
                status: TransferStatus::Queued,
                bytes_total: 1234,
                bytes_done: 0,
                resume_state: None,
                error_message: None,
                updated_at: 103,
            })
            .unwrap();

        let outcome = backup_index_snapshot(&src_db, &transport, &root_key, &channel, 2000)
            .await
            .expect("backup ok");
        assert_eq!(
            load_last_snapshot_meta(&src_db),
            (Some(2000), Some(outcome.message_id))
        );

        let found = transport
            .find_latest_snapshot(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
            .await
            .unwrap()
            .expect("snapshot must be pinned");
        assert_eq!(found.message_id, outcome.message_id);

        // Restore with Master Passphrase.
        let (rk1, count1) = restore_index_snapshot_to_path(
            &transport,
            &channel,
            found.message_id,
            Some("strong-passphrase-123"),
            None,
            &restored_pass_path,
        )
        .await
        .expect("restore via passphrase ok");
        assert_eq!(count1, 2);
        assert_eq!(rk1.as_bytes(), root_key.as_bytes());
        let restored_db = VaultDb::open(&restored_pass_path).unwrap();
        assert!(restored_db.get_thumbnail(&file.id).unwrap().is_some());
        assert!(restored_db.list_transfer_jobs(10).unwrap().is_empty());

        // Restore with Recovery Key.
        let (rk2, count2) = restore_index_snapshot_to_path(
            &transport,
            &channel,
            found.message_id,
            None,
            Some(recovery_key.as_str()),
            &restored_rk_path,
        )
        .await
        .expect("restore via recovery key ok");
        assert_eq!(count2, 2);
        assert_eq!(rk2.as_bytes(), root_key.as_bytes());

        // Wrong passphrase must fail.
        assert!(
            restore_index_snapshot_to_path(
                &transport,
                &channel,
                found.message_id,
                Some("wrong-passphrase"),
                None,
                &dir.join("bad.db"),
            )
            .await
            .is_err()
        );

        drop(src_db);
        drop(restored_db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backup_with_retention_unpins_legacy_and_keeps_three_normal_snapshots() {
        let dir = std::env::temp_dir().join(format!("nusadisk-ret-norm-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let channel = TelegramChannelInfo {
            channel_id: 777,
            access_hash: 1,
            title: "Ret Vault".to_owned(),
        };
        let transport = MockBlobTransport::new();
        let db = VaultDb::open(&db_path).unwrap();
        let (root_key, _) = initialize_new_vault(
            &db,
            "strong-passphrase-123",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();

        // Simulasikan 5 snapshot legacy yang semuanya ter-pin.
        let mut legacy_ids = Vec::new();
        for ts in 1..=5 {
            let out = backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
                .await
                .unwrap();
            legacy_ids.push(out.message_id);
        }
        assert_eq!(transport.pinned_message_ids(channel.channel_id).len(), 5);

        // Backup mode normal -> hanya 1 pin terbaru aktif & sisa 3 generasi.
        // Delete-before-unpin: 3 snapshot paling lama langsung dihapus (tanpa unpin),
        // sehingga hanya 2 snapshot retained yang perlu di-unpin.
        let res =
            backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 6, false)
                .await
                .unwrap();
        assert!(res.pinned);
        assert_eq!(res.pin_retry_after_secs, None);
        assert_eq!(res.unpinned_count, 2);
        assert_eq!(transport.unpin_call_count(), 2);
        assert_eq!(res.deleted_old_snapshots, 3);
        assert_eq!(res.queued_old_snapshots, 0);
        assert_eq!(
            transport.pinned_message_ids(channel.channel_id),
            vec![res.outcome.message_id]
        );
        let remaining = transport
            .list_snapshot_messages(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
            .await
            .unwrap();
        assert_eq!(remaining.len(), NORMAL_SNAPSHOT_RETENTION);
        assert_eq!(remaining[0].message_id, res.outcome.message_id);
        assert_eq!(db.count_pending_telegram_deletes().unwrap(), 0);

        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backup_with_retention_purge_mode_cleans_all_old_snapshots() {
        let dir = std::env::temp_dir().join(format!("nusadisk-ret-purge-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let channel = TelegramChannelInfo {
            channel_id: 888,
            access_hash: 1,
            title: "Purge Vault".to_owned(),
        };
        let transport = MockBlobTransport::new();
        let db = VaultDb::open(&db_path).unwrap();
        let (root_key, _) = initialize_new_vault(
            &db,
            "strong-passphrase-123",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();

        for ts in 1..=3 {
            backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
                .await
                .unwrap();
        }

        // Mode purge: seluruh 3 snapshot lama langsung dihapus tanpa 1 pun panggilan unpin.
        let res =
            backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 10, true)
                .await
                .unwrap();
        assert!(res.pinned);
        assert_eq!(res.unpinned_count, 0);
        assert_eq!(transport.unpin_call_count(), 0);
        assert_eq!(res.deleted_old_snapshots, 3);
        let remaining = transport
            .list_snapshot_messages(&channel, INDEX_SNAPSHOT_CAPTION_PREFIX)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].message_id, res.outcome.message_id);
        assert!(remaining[0].is_pinned);

        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backup_with_retention_deletes_before_unpin_to_avoid_unpin_storm() {
        let dir = std::env::temp_dir().join(format!("nusadisk-ret-storm-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let channel = TelegramChannelInfo {
            channel_id: 901,
            access_hash: 1,
            title: "Storm Vault".to_owned(),
        };
        let transport = MockBlobTransport::new();
        let db = VaultDb::open(&db_path).unwrap();
        let (root_key, _) = initialize_new_vault(
            &db,
            "strong-passphrase-123",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();

        for ts in 1..=10 {
            backup_index_snapshot(&db, &transport, &root_key, &channel, ts)
                .await
                .unwrap();
        }
        assert_eq!(transport.pinned_message_ids(channel.channel_id).len(), 10);

        let res =
            backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 11, false)
                .await
                .unwrap();
        assert!(res.pinned);
        assert_eq!(res.deleted_old_snapshots, 8);
        assert_eq!(transport.unpin_call_count(), 2);
        assert_eq!(
            transport.pinned_message_ids(channel.channel_id),
            vec![res.outcome.message_id]
        );

        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backup_with_retention_schedules_pin_retry_on_flood_wait_and_recovers() {
        let dir = std::env::temp_dir().join(format!("nusadisk-pin-retry-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("vault.db");
        let channel = TelegramChannelInfo {
            channel_id: 902,
            access_hash: 1,
            title: "Retry Vault".to_owned(),
        };
        let transport = MockBlobTransport::new();
        let db = VaultDb::open(&db_path).unwrap();
        let (root_key, _) = initialize_new_vault(
            &db,
            "strong-passphrase-123",
            Some(&channel),
            KdfParams::fast_for_tests(),
        )
        .unwrap();

        let prev = backup_index_snapshot(&db, &transport, &root_key, &channel, 1)
            .await
            .unwrap();
        transport.fail_next_pin_with_flood_wait(421);

        let res =
            backup_index_snapshot_with_retention(&db, &transport, &root_key, &channel, 2, false)
                .await
                .unwrap();
        assert!(!res.pinned);
        assert_eq!(res.pin_retry_after_secs, Some(423));
        assert!(db.get_meta(META_PENDING_PIN_MSG_ID).unwrap().is_some());
        // Pin lama tidak dilepas selama pin baru gagal.
        assert_eq!(
            transport.pinned_message_ids(channel.channel_id),
            vec![prev.message_id]
        );

        let retry = retry_pending_snapshot_pin(&db, &transport, &channel).await;
        assert_eq!(retry, None);
        assert!(db.get_meta(META_PENDING_PIN_MSG_ID).unwrap().is_none());
        assert_eq!(
            transport.pinned_message_ids(channel.channel_id),
            vec![res.outcome.message_id]
        );

        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
}
