//! Manajemen siklus hidup vault NusaDisk (onboarding, lock/unlock via Master
//! Passphrase atau Recovery Key, serta penyimpanan metadata di `vault_meta`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::crypto::{
    CryptoError, KdfParams, RootKey, WrappedRootKey, format_recovery_key, parse_recovery_key,
    rewrap_root_key, unwrap_root_key, wrap_root_key,
};
use crate::db::{DbError, VaultDb, VaultStats};
use crate::telegram::TelegramChannelInfo;

pub const META_WRAPPED_ROOT_KEY: &str = "wrapped_root_key";
pub const META_CHANNEL_INFO: &str = "channel_info";
pub const META_TELEGRAM_API_ID: &str = "telegram_api_id";
pub const META_ROOT_KEY_COMMITMENT: &str = "root_key_commitment";
pub const META_VFS_SETTINGS: &str = "vfs_settings";
/// Batas ukuran cache disk LRU terenkripsi default (5 GiB).
pub const DEFAULT_CACHE_LIMIT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// Jumlah koneksi MTProto paralel default untuk unggahan.
pub const DEFAULT_UPLOAD_CONNECTIONS: usize = 4;
/// Batas minimum koneksi upload paralel.
pub const MIN_UPLOAD_CONNECTIONS: usize = 1;
/// Batas maksimum koneksi upload paralel.
pub const MAX_UPLOAD_CONNECTIONS: usize = 6;

fn default_upload_connections() -> usize {
    DEFAULT_UPLOAD_CONNECTIONS
}

fn default_auto_check_updates() -> bool {
    true
}

const ROOT_COMMITMENT_CONTEXT: &str = "nusadisk-root-commitment-v1";

/// Preferensi virtual drive Windows, cache LRU, koneksi upload, updater, dan perilaku System Tray.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsSettings {
    pub drive_letter: char,
    pub volume_label: String,
    pub cache_limit_bytes: u64,
    pub auto_mount: bool,
    /// Drive hanya bisa dibaca; bawaannya bisa ditulis.
    #[serde(default)]
    pub read_only_mount: bool,
    pub minimize_to_tray: bool,
    pub launch_at_startup: bool,
    #[serde(default = "default_upload_connections")]
    pub upload_connections: usize,
    #[serde(default = "default_auto_check_updates")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
    #[serde(default)]
    pub last_update_check_at: Option<i64>,
}

impl Default for VfsSettings {
    fn default() -> Self {
        Self {
            drive_letter: 'Z',
            volume_label: "NusaDisk — Telegram Vault".to_owned(),
            cache_limit_bytes: DEFAULT_CACHE_LIMIT_BYTES,
            auto_mount: false,
            read_only_mount: false,
            minimize_to_tray: true,
            launch_at_startup: false,
            upload_connections: DEFAULT_UPLOAD_CONNECTIONS,
            auto_check_updates: true,
            skipped_update_version: None,
            last_update_check_at: None,
        }
    }
}

impl VfsSettings {
    /// Mengembalikan jumlah koneksi upload paralel yang sudah dibatasi ke rentang aman.
    pub fn normalized_upload_connections(&self) -> usize {
        self.upload_connections
            .clamp(MIN_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS)
    }
}

/// Menyimpan pengaturan virtual drive & tray ke `vault_meta`.
pub fn save_vfs_settings(db: &VaultDb, settings: &VfsSettings) -> Result<(), VaultError> {
    let bytes = serde_json::to_vec(settings)?;
    db.set_meta(META_VFS_SETTINGS, &bytes)?;
    Ok(())
}

/// Memuat pengaturan virtual drive & tray dari `vault_meta` (fallback default bila belum ada).
pub fn load_vfs_settings(db: &VaultDb) -> VfsSettings {
    let Ok(Some(bytes)) = db.get_meta(META_VFS_SETTINGS) else {
        return VfsSettings::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Status siklus hidup vault yang dipakai UI untuk memilih layar aktif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultState {
    NeedsOnboarding,
    Locked {
        channel_title: Option<String>,
    },
    Unlocked {
        channel: Option<TelegramChannelInfo>,
        stats: VaultStats,
    },
}

/// Error manajemen siklus hidup vault.
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("crypto error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("vault is already initialized")]
    AlreadyInitialized,
    #[error("vault is not initialized yet")]
    NotInitialized,
    #[error("passphrase must be at least 8 characters")]
    PassphraseTooShort,
    #[error("recovery key does not match this vault")]
    WrongRecoveryKey,
}

/// Direktori data lokal default NusaDisk (`%LOCALAPPDATA%\NusaDisk`).
pub fn default_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("NusaDisk")
}

/// Menyimpan `WrappedRootKey` ke `vault_meta`.
pub fn save_wrapped_root_key(db: &VaultDb, wrapped: &WrappedRootKey) -> Result<(), VaultError> {
    let bytes = serde_json::to_vec(wrapped)?;
    db.set_meta(META_WRAPPED_ROOT_KEY, &bytes)?;
    Ok(())
}

/// Memuat `WrappedRootKey` dari `vault_meta`.
pub fn load_wrapped_root_key(db: &VaultDb) -> Result<Option<WrappedRootKey>, VaultError> {
    let Some(bytes) = db.get_meta(META_WRAPPED_ROOT_KEY)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Menyimpan info Private Channel aktif ke `vault_meta`.
pub fn save_channel_info(db: &VaultDb, channel: &TelegramChannelInfo) -> Result<(), VaultError> {
    let bytes = serde_json::to_vec(channel)?;
    db.set_meta(META_CHANNEL_INFO, &bytes)?;
    Ok(())
}

/// Memuat info Private Channel aktif dari `vault_meta`.
pub fn load_channel_info(db: &VaultDb) -> Result<Option<TelegramChannelInfo>, VaultError> {
    let Some(bytes) = db.get_meta(META_CHANNEL_INFO)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Menyimpan `api_id` Telegram (bukan rahasia) ke `vault_meta` agar aplikasi
/// dapat melakukan auto-reconnect dan memverifikasi status sesi saat startup.
pub fn save_telegram_api_id(db: &VaultDb, api_id: i32) -> Result<(), VaultError> {
    if api_id <= 0 {
        return Ok(());
    }
    db.set_meta(META_TELEGRAM_API_ID, api_id.to_string().as_bytes())?;
    Ok(())
}

/// Memuat `api_id` Telegram yang tersimpan di `vault_meta`.
pub fn load_telegram_api_id(db: &VaultDb) -> Result<Option<i32>, VaultError> {
    let Some(bytes) = db.get_meta(META_TELEGRAM_API_ID)? else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    Ok(text.trim().parse::<i32>().ok().filter(|&id| id > 0))
}

/// Menginisialisasi vault baru dengan `RootKey` acak, membungkusnya memakai
/// Master Passphrase, dan mengembalikan Recovery Key sekali tampil.
pub fn initialize_new_vault(
    db: &VaultDb,
    passphrase: &str,
    channel: Option<&TelegramChannelInfo>,
    params: KdfParams,
) -> Result<(RootKey, Zeroizing<String>), VaultError> {
    if load_wrapped_root_key(db)?.is_some() {
        return Err(VaultError::AlreadyInitialized);
    }
    if passphrase.chars().count() < 8 {
        return Err(VaultError::PassphraseTooShort);
    }

    let root_key = RootKey::generate();
    let wrapped = wrap_root_key(&root_key, passphrase.as_bytes(), params)?;
    let commitment = blake3::derive_key(ROOT_COMMITMENT_CONTEXT, root_key.as_bytes());
    save_wrapped_root_key(db, &wrapped)?;
    db.set_meta(META_ROOT_KEY_COMMITMENT, &commitment)?;
    if let Some(ch) = channel {
        save_channel_info(db, ch)?;
    }

    let recovery_key = format_recovery_key(&root_key);
    Ok((root_key, recovery_key))
}

/// Membuka kunci `RootKey` memakai Master Passphrase.
pub fn unlock_vault_with_passphrase(db: &VaultDb, passphrase: &str) -> Result<RootKey, VaultError> {
    let wrapped = load_wrapped_root_key(db)?.ok_or(VaultError::NotInitialized)?;
    Ok(unwrap_root_key(&wrapped, passphrase.as_bytes())?)
}

/// Membuka kunci `RootKey` memakai Recovery Key Base32 dan memverifikasinya
/// terhadap komitmen kriptografis vault (`META_ROOT_KEY_COMMITMENT`).
pub fn unlock_vault_with_recovery_key(
    db: &VaultDb,
    recovery_key: &str,
) -> Result<RootKey, VaultError> {
    if load_wrapped_root_key(db)?.is_none() {
        return Err(VaultError::NotInitialized);
    }
    let candidate = parse_recovery_key(recovery_key)?;
    let stored = db
        .get_meta(META_ROOT_KEY_COMMITMENT)?
        .ok_or(VaultError::NotInitialized)?;
    let expected = blake3::derive_key(ROOT_COMMITMENT_CONTEXT, candidate.as_bytes());
    if stored.len() != expected.len() {
        return Err(VaultError::WrongRecoveryKey);
    }
    let diff = stored
        .iter()
        .zip(expected.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(VaultError::WrongRecoveryKey);
    }
    Ok(candidate)
}

/// Mengganti Master Passphrase vault dengan me-rewrap `RootKey` tanpa
/// mengenkripsi ulang seluruh blob di Telegram.
pub fn change_vault_passphrase(
    db: &VaultDb,
    old_passphrase: &str,
    new_passphrase: &str,
    params: KdfParams,
) -> Result<(), VaultError> {
    if new_passphrase.chars().count() < 8 {
        return Err(VaultError::PassphraseTooShort);
    }
    let wrapped = load_wrapped_root_key(db)?.ok_or(VaultError::NotInitialized)?;
    let rewrapped = rewrap_root_key(
        &wrapped,
        old_passphrase.as_bytes(),
        new_passphrase.as_bytes(),
        params,
    )?;
    save_wrapped_root_key(db, &rewrapped)?;
    Ok(())
}

/// Memverifikasi Master Passphrase lalu mengembalikan Recovery Key Base32
/// untuk dicadangkan oleh pengguna.
pub fn export_vault_recovery_key(
    db: &VaultDb,
    passphrase: &str,
) -> Result<Zeroizing<String>, VaultError> {
    let root_key = unlock_vault_with_passphrase(db, passphrase)?;
    Ok(format_recovery_key(&root_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_api_id_round_trip() {
        let db = VaultDb::open_in_memory().expect("in-memory db should open");
        assert_eq!(load_telegram_api_id(&db).unwrap(), None);
        save_telegram_api_id(&db, 123456).unwrap();
        assert_eq!(load_telegram_api_id(&db).unwrap(), Some(123456));
        // Non-positive values are ignored.
        save_telegram_api_id(&db, 0).unwrap();
        assert_eq!(load_telegram_api_id(&db).unwrap(), Some(123456));
    }

    #[test]
    fn vfs_settings_round_trip_and_default() {
        let db = VaultDb::open_in_memory().expect("in-memory db should open");
        assert_eq!(load_vfs_settings(&db), VfsSettings::default());

        let custom = VfsSettings {
            drive_letter: 'Y',
            volume_label: "Arsip Keluarga".to_owned(),
            cache_limit_bytes: 10 * 1024 * 1024 * 1024,
            auto_mount: true,
            read_only_mount: true,
            minimize_to_tray: false,
            launch_at_startup: true,
            upload_connections: 6,
            auto_check_updates: false,
            skipped_update_version: Some("0.2.0".to_owned()),
            last_update_check_at: Some(1_700_000_000),
        };
        save_vfs_settings(&db, &custom).unwrap();
        assert_eq!(load_vfs_settings(&db), custom);
    }

    #[test]
    fn vfs_settings_legacy_json_defaults_upload_connections() {
        let db = VaultDb::open_in_memory().expect("in-memory db should open");
        let legacy = br#"{
            "drive_letter": "X",
            "volume_label": "Legacy Vault",
            "cache_limit_bytes": 2147483648,
            "auto_mount": true,
            "minimize_to_tray": false,
            "launch_at_startup": false
        }"#;
        db.set_meta(META_VFS_SETTINGS, legacy).unwrap();
        let loaded = load_vfs_settings(&db);
        assert_eq!(loaded.drive_letter, 'X');
        assert_eq!(loaded.upload_connections, DEFAULT_UPLOAD_CONNECTIONS);
        assert_eq!(loaded.normalized_upload_connections(), 4);
        assert!(!loaded.read_only_mount);
        assert!(loaded.auto_check_updates);
        assert_eq!(loaded.skipped_update_version, None);
        assert_eq!(loaded.last_update_check_at, None);
    }

    #[test]
    fn change_passphrase_rewraps_without_changing_root_key() {
        let db = VaultDb::open_in_memory().expect("in-memory db should open");
        let fast = KdfParams::fast_for_tests();
        let (orig_root, orig_rk) =
            initialize_new_vault(&db, "old-passphrase-2026", None, fast).expect("init ok");

        // Passphrase baru terlalu pendek ditolak.
        assert!(matches!(
            change_vault_passphrase(&db, "old-passphrase-2026", "short", fast),
            Err(VaultError::PassphraseTooShort)
        ));
        // Passphrase lama salah ditolak.
        assert!(
            change_vault_passphrase(&db, "wrong-old-pass", "new-passphrase-2026", fast).is_err()
        );

        change_vault_passphrase(&db, "old-passphrase-2026", "new-passphrase-2026", fast)
            .expect("change passphrase ok");

        // Passphrase lama tidak lagi berlaku, passphrase baru menghasilkan RootKey identik.
        assert!(unlock_vault_with_passphrase(&db, "old-passphrase-2026").is_err());
        let unlocked =
            unlock_vault_with_passphrase(&db, "new-passphrase-2026").expect("new unlock ok");
        assert_eq!(unlocked.as_bytes(), orig_root.as_bytes());

        // Recovery key tetap sama.
        let rk_after = export_vault_recovery_key(&db, "new-passphrase-2026").expect("export ok");
        assert_eq!(rk_after.as_str(), orig_rk.as_str());
    }

    #[test]
    fn export_recovery_key_requires_valid_passphrase() {
        let db = VaultDb::open_in_memory().expect("in-memory db should open");
        let fast = KdfParams::fast_for_tests();
        let (_, expected_rk) =
            initialize_new_vault(&db, "correct-passphrase", None, fast).expect("init ok");

        assert!(export_vault_recovery_key(&db, "wrong-passphrase").is_err());
        let exported = export_vault_recovery_key(&db, "correct-passphrase").expect("export ok");
        assert_eq!(exported.as_str(), expected_rk.as_str());
    }
}
