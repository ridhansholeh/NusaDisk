//! Database metadata SQLite (WAL) NusaDisk dan deduplikasi berbasis hash BLAKE3.
//!
//! Skema tabel dan index mengikuti spesifikasi §4 (`vault_meta`, `nodes`,
//! `blobs`, `file_extents`, `thumbnails`, `transfer_jobs`, `bot_workers`).

mod backup;
mod nodes;
mod staged;
mod sync;
mod transfers;
mod trash;

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::{BLOB_ID_LEN, NONCE_PREFIX_LEN};

pub use backup::{BackupFolder, KnownFile, LocalFile, UploadedFile};
pub(crate) use nodes::split_node_name;
use nodes::{insert_blob_row, insert_extent_rows, row_to_extent, row_to_node};
pub use staged::StagedContent;
use staged::link_version;
pub use sync::SyncApplied;
use trash::{drop_orphan_blobs, execute_purge_tx};

/// Versi skema SQLite saat ini. Sejak versi 2, nama item aktif unik di tiap folder.
pub const SCHEMA_VERSION: u32 = 2;
const SCHEMA_VERSION_KEY: &str = "schema_version";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS vault_meta (
    key   TEXT PRIMARY KEY,
    value BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS nodes (
    id          TEXT PRIMARY KEY,
    parent_id   TEXT REFERENCES nodes(id) ON DELETE RESTRICT,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('folder', 'file')),
    size_bytes  INTEGER NOT NULL DEFAULT 0,
    mime_type   TEXT,
    blake3_hash BLOB,
    created_at  INTEGER NOT NULL,
    modified_at INTEGER NOT NULL,
    deleted_at  INTEGER,
    UNIQUE (parent_id, name, deleted_at)
);

CREATE TABLE IF NOT EXISTS blobs (
    id              BLOB PRIMARY KEY,
    channel_id      INTEGER NOT NULL,
    message_id      INTEGER NOT NULL,
    nonce_prefix    BLOB NOT NULL,
    plain_size      INTEGER NOT NULL,
    cipher_size     INTEGER NOT NULL,
    is_packfile     INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    UNIQUE (channel_id, message_id)
);

CREATE TABLE IF NOT EXISTS file_extents (
    node_id         TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    extent_index    INTEGER NOT NULL,
    blob_id         BLOB NOT NULL REFERENCES blobs(id) ON DELETE RESTRICT,
    blob_offset     INTEGER NOT NULL,
    length          INTEGER NOT NULL,
    PRIMARY KEY (node_id, extent_index)
);

CREATE TABLE IF NOT EXISTS thumbnails (
    node_id         TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    width           INTEGER NOT NULL,
    height          INTEGER NOT NULL,
    encrypted_webp  BLOB NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS transfer_jobs (
    id              TEXT PRIMARY KEY,
    direction       TEXT NOT NULL CHECK (direction IN ('upload', 'download')),
    node_id         TEXT,
    local_path      TEXT NOT NULL,
    target_parent   TEXT,
    status          TEXT NOT NULL CHECK (status IN ('queued', 'running', 'paused', 'waiting_flood', 'completed', 'failed', 'cancelled')),
    bytes_total     INTEGER NOT NULL DEFAULT 0,
    bytes_done      INTEGER NOT NULL DEFAULT 0,
    resume_state    BLOB,
    error_message   TEXT,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_workers (
    id              TEXT PRIMARY KEY,
    display_name    TEXT NOT NULL,
    bot_user_id     INTEGER,
    token_dpapi     BLOB NOT NULL,
    enabled         INTEGER NOT NULL DEFAULT 1,
    flood_until     INTEGER,
    last_error      TEXT,
    created_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS pending_telegram_deletes (
    channel_id  INTEGER NOT NULL,
    message_id  INTEGER NOT NULL,
    reason      TEXT NOT NULL CHECK (reason IN ('blob', 'snapshot')),
    created_at  INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    last_error  TEXT,
    PRIMARY KEY (channel_id, message_id)
);

-- Hanya lokal: file yang ditulis lewat drive dan belum selesai diunggah.
-- `closed_at` kosong selama file belum pernah selesai ditulis.
-- `size`, `base_len` dan `base_modified_at` hanya terisi bila yang ditulis adalah
-- file lama: isi lamanya tetap di `file_extents` sampai penggantinya terunggah,
-- dan `base_len` byte pertamanya masih berlaku untuk versi baru.
CREATE TABLE IF NOT EXISTS staged_files (
    node_id             TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    closed_at           INTEGER,
    size                INTEGER,
    base_len            INTEGER,
    base_modified_at    INTEGER
);

CREATE TABLE IF NOT EXISTS staged_segments (
    node_id     TEXT NOT NULL REFERENCES staged_files(node_id) ON DELETE CASCADE,
    segment     INTEGER NOT NULL,
    hash        BLOB NOT NULL,
    blob_id     BLOB,
    blob_offset INTEGER,
    length      INTEGER,
    PRIMARY KEY (node_id, segment)
);

-- Versi lama di Sampah (`node_id`) milik file `version_of`.
CREATE TABLE IF NOT EXISTS file_versions (
    node_id     TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    version_of  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_file_versions_of ON file_versions(version_of);

CREATE INDEX IF NOT EXISTS idx_nodes_parent ON nodes(parent_id, kind, name) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_nodes_hash ON nodes(blake3_hash) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_extents_blob ON file_extents(blob_id);
CREATE INDEX IF NOT EXISTS idx_jobs_status ON transfer_jobs(status, updated_at);
CREATE INDEX IF NOT EXISTS idx_pending_tg_del_channel ON pending_telegram_deletes(channel_id, created_at);
"#;

/// Jumlah versi lama per file yang disimpan di Sampah.
pub const MAX_FILE_VERSIONS: usize = 5;

/// `closed_at` untuk file yang sedang ditulis lagi setelah pernah selesai.
const REWRITING: i64 = i64::MAX;

/// Error operasi database SQLite vault.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("node not found: {0}")]
    NodeNotFound(String),
    #[error("expected file node for deduplication: {0}")]
    NotAFileNode(String),
    #[error("move target is not a folder: {0}")]
    TargetNotAFolder(String),
    #[error("cannot move folder into itself or its own subfolder: {0}")]
    MoveIntoDescendant(String),
    #[error("name already used in the target folder: {0}")]
    NameTaken(String),
    #[error("file still has changes that are not uploaded: {0}")]
    FileBusy(String),
    #[error("corrupt column value in {0}")]
    InvalidData(&'static str),
    #[error("integer conversion overflow: {0}")]
    IntegerOverflow(&'static str),
}

/// Jenis node pada filesystem virtual NusaDisk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    Folder,
    File,
}

impl NodeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
        }
    }

    fn parse(raw: &str) -> Result<Self, DbError> {
        match raw {
            "folder" => Ok(Self::Folder),
            "file" => Ok(Self::File),
            _ => Err(DbError::InvalidData("nodes.kind")),
        }
    }
}

/// Representasi baris tabel `nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: NodeKind,
    pub size_bytes: u64,
    pub mime_type: Option<String>,
    pub blake3_hash: Option<[u8; 32]>,
    pub created_at: i64,
    pub modified_at: i64,
    pub deleted_at: Option<i64>,
}

impl TransferJobRecord {
    /// Unggahan file yang ditulis lewat drive virtual.
    pub fn is_staged_upload(&self) -> bool {
        self.direction == TransferDirection::Upload && self.node_id.is_some()
    }
}

/// Representasi baris tabel `pending_telegram_deletes` untuk antrean hapus
/// pesan Telegram yang tahan kondisi offline (`Opsi A`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTelegramDelete {
    pub channel_id: i64,
    pub message_id: i64,
    pub reason: String,
    pub created_at: i64,
    pub attempts: i64,
    pub last_error: Option<String>,
}

/// Item *top-level* di menu Sampah beserta ringkasan lokasi asal & ukuran subtree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashedNodeRecord {
    pub node: NodeRecord,
    pub original_path: String,
    pub descendant_count: usize,
    pub total_size_bytes: u64,
}

/// Hasil operasi pindah node (`move_nodes`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MoveOutcome {
    pub moved_count: usize,
    pub skipped_same_parent: usize,
    /// Nama baru item yang diganti namanya karena bentrok di folder tujuan.
    pub renamed: Vec<String>,
}

/// Hasil operasi hapus permanen (`purge_nodes` atau `empty_trash`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurgeOutcome {
    pub purged_node_ids: Vec<String>,
    pub orphan_blob_ids: Vec<[u8; BLOB_ID_LEN]>,
    pub queued_telegram_deletes: usize,
}

/// Statistik agregat vault yang dihitung murni dari SQLite lokal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStats {
    pub active_file_count: usize,
    pub active_folder_count: usize,
    pub active_logical_bytes: u64,
    pub trash_file_count: usize,
    pub trash_logical_bytes: u64,
    pub telegram_blob_count: usize,
    pub telegram_stored_bytes: u64,
    pub dedup_saved_bytes: u64,
}

impl VaultStats {
    /// Total node aktif (file + folder).
    pub fn total_active_nodes(&self) -> usize {
        self.active_file_count + self.active_folder_count
    }
}

/// Representasi baris tabel `blobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRecord {
    pub id: [u8; BLOB_ID_LEN],
    pub channel_id: i64,
    pub message_id: i64,
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
    pub plain_size: u64,
    pub cipher_size: u64,
    pub is_packfile: bool,
    pub created_at: i64,
}

/// Representasi baris tabel `file_extents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileExtentRecord {
    pub node_id: String,
    pub extent_index: u32,
    pub blob_id: [u8; BLOB_ID_LEN],
    pub blob_offset: u64,
    pub length: u64,
}

/// Representasi baris tabel `thumbnails` (WebP terenkripsi).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailRecord {
    pub node_id: String,
    pub width: u32,
    pub height: u32,
    pub encrypted_webp: Vec<u8>,
    pub updated_at: i64,
}

/// File dari drive virtual yang isinya belum sampai ke Telegram.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveBacklog {
    /// Masih ditulis aplikasi lain; perubahannya bisa hilang bila drive dilepas.
    pub writing: usize,
    /// Sudah selesai ditulis dan menunggu atau sedang diunggah.
    pub waiting: usize,
    /// Bagian dari `waiting` yang unggahannya gagal.
    pub failed: usize,
}

/// Representasi baris tabel `transfer_jobs` persisten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferJobRecord {
    pub id: String,
    pub direction: TransferDirection,
    pub node_id: Option<String>,
    pub local_path: String,
    pub target_parent: Option<String>,
    pub status: TransferStatus,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub resume_state: Option<Vec<u8>>,
    pub error_message: Option<String>,
    pub updated_at: i64,
}

/// Arah antrean transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    Upload,
    Download,
}

impl TransferDirection {
    fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
        }
    }

    fn parse(raw: &str) -> Result<Self, DbError> {
        match raw {
            "upload" => Ok(Self::Upload),
            "download" => Ok(Self::Download),
            _ => Err(DbError::InvalidData("transfer_jobs.direction")),
        }
    }
}

/// Status antrean transfer persisten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferStatus {
    Queued,
    Running,
    Paused,
    WaitingFlood,
    Completed,
    Failed,
    Cancelled,
}

impl TransferStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::WaitingFlood => "waiting_flood",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(raw: &str) -> Result<Self, DbError> {
        match raw {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "paused" => Ok(Self::Paused),
            "waiting_flood" => Ok(Self::WaitingFlood),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(DbError::InvalidData("transfer_jobs.status")),
        }
    }
}

/// Representasi baris tabel `bot_workers` (token terenkripsi Windows DPAPI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotWorkerRecord {
    pub id: String,
    pub display_name: String,
    pub bot_user_id: Option<i64>,
    pub token_dpapi: Vec<u8>,
    pub enabled: bool,
    pub flood_until: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: i64,
}

/// Handle koneksi database metadata SQLite vault NusaDisk.
pub struct VaultDb {
    conn: Connection,
}

impl VaultDb {
    /// Membuka (atau membuat) database SQLite pada `path` dengan mode WAL,
    /// `foreign_keys = ON`, dan migrasi skema idempoten.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        Self::init(conn, true)
    }

    /// Membuka koneksi ke database SQLite yang sudah terinisialisasi tanpa
    /// mengulang `PRAGMA journal_mode = WAL` dan `migrate()`.
    pub fn open_existing(path: &Path) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        Ok(Self { conn })
    }

    /// Membuka database SQLite in-memory (untuk unit test).
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn, false)
    }

    fn init(conn: Connection, enable_wal: bool) -> Result<Self, DbError> {
        if enable_wal {
            let _: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))?;
        }
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    /// Menjalankan migrasi skema idempoten.
    pub fn migrate(&self) -> Result<(), DbError> {
        self.conn.execute_batch(SCHEMA_SQL)?;
        self.conn.execute_batch(sync::SYNC_SCHEMA_SQL)?;
        self.conn.execute_batch(backup::BACKUP_SCHEMA_SQL)?;
        self.add_edit_columns()?;
        let version = self.get_meta(SCHEMA_VERSION_KEY)?;
        if version.is_some_and(|raw| raw == 1u32.to_le_bytes()) {
            self.rename_twins()?;
        }
        self.set_meta(SCHEMA_VERSION_KEY, &SCHEMA_VERSION.to_le_bytes())?;
        Ok(())
    }

    /// Vault yang tabel penampungannya dibuat sebelum file lama bisa diedit.
    fn add_edit_columns(&self) -> Result<(), DbError> {
        const HAS_COLUMN: &str =
            "SELECT 1 FROM pragma_table_info('staged_files') WHERE name = 'base_len'";
        if self.conn.prepare(HAS_COLUMN)?.exists([])? {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if !tx.prepare(HAS_COLUMN)?.exists([])? {
            tx.execute_batch(
                "ALTER TABLE staged_files ADD COLUMN size INTEGER;
                 ALTER TABLE staged_files ADD COLUMN base_len INTEGER;
                 ALTER TABLE staged_files ADD COLUMN base_modified_at INTEGER;
                 ALTER TABLE staged_segments ADD COLUMN blob_id BLOB;
                 ALTER TABLE staged_segments ADD COLUMN blob_offset INTEGER;
                 ALTER TABLE staged_segments ADD COLUMN length INTEGER;
                 UPDATE staged_segments SET (blob_id, blob_offset, length) = (
                     SELECT e.blob_id, e.blob_offset, e.length FROM file_extents e
                     WHERE e.node_id = staged_segments.node_id
                       AND e.extent_index = staged_segments.segment);
                 DELETE FROM file_extents WHERE node_id IN (SELECT node_id FROM staged_files);",
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Mengembalikan nilai `PRAGMA journal_mode;` saat ini.
    pub fn journal_mode(&self) -> Result<String, DbError> {
        Ok(self
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))?)
    }

    /// Menyimpan atau memperbarui pasangan key-value di `vault_meta`.
    pub fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO vault_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Membaca nilai key dari `vault_meta`.
    pub fn get_meta(&self, key: &str) -> Result<Option<Vec<u8>>, DbError> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM vault_meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Menghapus satu entri key dari `vault_meta`.
    pub fn delete_meta(&self, key: &str) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM vault_meta WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Menghitung statistik agregat vault (file/folder aktif, Sampah, ukuran
    /// fisik di Telegram, dan penghematan deduplikasi).
    pub fn vault_stats(&self) -> Result<VaultStats, DbError> {
        let (files, folders, bytes, trash_files, trash_bytes): (i64, i64, i64, i64, i64) =
            self.conn.query_row(
                "SELECT COUNT(*) FILTER (WHERE kind = 'file' AND deleted_at IS NULL),
                        COUNT(*) FILTER (WHERE kind = 'folder' AND deleted_at IS NULL),
                        COALESCE(SUM(size_bytes) FILTER (WHERE kind = 'file' AND deleted_at IS NULL), 0),
                        COUNT(*) FILTER (WHERE kind = 'file' AND deleted_at IS NOT NULL),
                        COALESCE(SUM(size_bytes) FILTER (WHERE kind = 'file' AND deleted_at IS NOT NULL), 0)
                 FROM nodes",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?;
        let (blobs, stored): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(cipher_size), 0) FROM blobs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        // ponytail: DISTINCT memindai seluruh extent (~90 ms per 100 ribu file, di
        // thread engine); tambah index (blob_id, blob_offset, length) bila terasa.
        let (extent_total, extent_unique): (i64, i64) = self.conn.query_row(
            "SELECT (SELECT COALESCE(SUM(length), 0) FROM file_extents),
                    (SELECT COALESCE(SUM(length), 0)
                     FROM (SELECT DISTINCT blob_id, blob_offset, length FROM file_extents))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let count =
            |v: i64| usize::try_from(v).map_err(|_| DbError::IntegerOverflow("vault_stats count"));

        Ok(VaultStats {
            active_file_count: count(files)?,
            active_folder_count: count(folders)?,
            active_logical_bytes: to_u64(bytes, "active_logical_bytes")?,
            trash_file_count: count(trash_files)?,
            trash_logical_bytes: to_u64(trash_bytes, "trash_logical_bytes")?,
            telegram_blob_count: count(blobs)?,
            telegram_stored_bytes: to_u64(stored, "telegram_stored_bytes")?,
            dedup_saved_bytes: to_u64(extent_total, "extent_total")?
                .saturating_sub(to_u64(extent_unique, "extent_unique")?),
        })
    }

    /// Menghapus tabel lokal-only (`bot_workers`, `transfer_jobs`, `backup_*`) lalu `VACUUM`
    /// pada salinan snapshot database sebelum diunggah.
    pub fn sanitize_for_snapshot(&self) -> Result<(), DbError> {
        self.conn
            // Isi file yang belum selesai diunggah hanya ada di komputer ini. File
            // lama yang sedang diedit dicadangkan dengan isi lamanya.
            .execute_batch(
                "DELETE FROM bot_workers; DELETE FROM transfer_jobs;
                 DELETE FROM backup_files; DELETE FROM backup_folders;
                 DELETE FROM nodes WHERE id IN (
                     SELECT node_id FROM staged_files WHERE base_modified_at IS NULL);
                 UPDATE nodes SET modified_at = s.base_modified_at
                     FROM staged_files s WHERE s.node_id = nodes.id;
                 DELETE FROM staged_files; VACUUM;",
            )?;
        Ok(())
    }

    /// Mengekspor snapshot konsisten database ke `dest_path` memakai `VACUUM INTO`.
    pub fn vacuum_into(&self, dest_path: &Path) -> Result<(), DbError> {
        if dest_path.exists() {
            let _ = std::fs::remove_file(dest_path);
        }
        // `/tmp` dipakai bersama; SQLite mempertahankan izin file kosong ini.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dest_path)
                .map_err(|_| DbError::InvalidData("vacuum_into path"))?;
        }
        let path_str = dest_path
            .to_str()
            .ok_or(DbError::InvalidData("vacuum_into path"))?;
        self.conn.execute("VACUUM INTO ?1", params![path_str])?;
        Ok(())
    }

    /// Menjalankan `PRAGMA integrity_check;` untuk memverifikasi hasil restore.
    pub fn integrity_check_ok(&self) -> Result<bool, DbError> {
        let result: String = self
            .conn
            .query_row("PRAGMA integrity_check;", [], |row| row.get(0))?;
        Ok(result.eq_ignore_ascii_case("ok"))
    }
}

fn to_i64(val: u64, field: &'static str) -> Result<i64, DbError> {
    i64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
}

fn to_u64(val: i64, field: &'static str) -> Result<u64, DbError> {
    u64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
}

#[cfg(test)]
#[path = "tests/db.rs"]
mod tests;
