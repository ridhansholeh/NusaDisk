//! NusaDisk core engine.
//!
//! Menyediakan Runtime Tokio terisolasi (`EngineHandle`), kriptografi `NDKB` v1
//! (`crypto`), database metadata SQLite WAL (`db`), wrapper keamanan lokal
//! Windows DPAPI (`security`), transport MTProto `grammers` 0.12 (`telegram`),
//! pipeline upload/download terenkripsi (`storage`), dan manajemen siklus hidup
//! vault (`vault`).

pub mod backup;
pub mod crypto;
pub mod db;
pub mod names;
pub mod packfile;
pub mod recovery;
pub mod security;
pub mod staging;
pub mod storage;
pub mod sync;
pub mod telegram;
pub mod thumbnail;
pub mod transfer;
pub mod updater;
pub mod vault;
pub mod workers;

mod engine;

pub use crate::db::VaultStats;
pub use crate::engine::{
    EngineCommand, EngineError, EngineEvent, EngineHandle, EngineStatus, VaultReadHandle,
    VaultReadSession,
};
pub use crate::updater::{
    APP_VERSION, AUTO_CHECK_COOLDOWN_SECS, InstallMode, UpdateFailure, UpdateReleaseInfo,
    UpdateState, detect_install_mode, effective_signing_pubkey, launch_verified_update,
};
pub use crate::vault::{
    DEFAULT_CACHE_LIMIT_BYTES, DEFAULT_UPLOAD_CONNECTIONS, MAX_UPLOAD_CONNECTIONS,
    MIN_UPLOAD_CONNECTIONS, VfsSettings,
};
pub use crate::workers::BotWorkerView;
pub use zeroize::Zeroizing;
