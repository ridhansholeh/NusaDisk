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
const INDEX_SNAPSHOT_MAGIC: &[u8; 8] = b"NDIDX001";
const INDEX_KEY_CONTEXT: &str = "nusadisk-index-v1";
const NONCE_LEN: usize = 24;

/// Key metadata SQLite untuk ID pesan snapshot terakhir.
pub const META_LAST_SNAPSHOT_MSG_ID: &str = "last_snapshot_msg_id";
/// Key metadata SQLite untuk timestamp Unix snapshot terakhir.
pub const META_LAST_SNAPSHOT_AT: &str = "last_snapshot_at";

/// Ringkasan hasil backup snapshot indeks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBackupOutcome {
    pub message_id: i64,
    pub cipher_size: u64,
    pub created_at: i64,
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
}
