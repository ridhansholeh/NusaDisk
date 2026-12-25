//! Database metadata SQLite (WAL) NusaDisk dan deduplikasi berbasis hash BLAKE3.
//!
//! Skema tabel dan index mengikuti spesifikasi §4 (`vault_meta`, `nodes`,
//! `blobs`, `file_extents`, `thumbnails`, `transfer_jobs`, `bot_workers`).

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::crypto::{BLOB_ID_LEN, NONCE_PREFIX_LEN};
use crate::staging::is_temp_name;

/// Versi skema SQLite saat ini.
pub const SCHEMA_VERSION: u32 = 1;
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
        self.add_edit_columns()?;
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

    /// Membuat folder baru dengan ID UUIDv7 stabil.
    pub fn create_folder(
        &self,
        parent_id: Option<&str>,
        name: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let id = Uuid::now_v7().to_string();
        self.conn.execute(
            "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, 0, NULL, NULL, ?5, ?5, NULL)",
            params![id, parent_id, name, NodeKind::Folder.as_str(), now],
        )?;
        Ok(NodeRecord {
            id,
            parent_id: parent_id.map(str::to_owned),
            name: name.to_owned(),
            kind: NodeKind::Folder,
            size_bytes: 0,
            mime_type: None,
            blake3_hash: None,
            created_at: now,
            modified_at: now,
            deleted_at: None,
        })
    }

    /// Membuat entri file baru dengan ID UUIDv7 stabil.
    pub fn create_file_node(
        &self,
        parent_id: Option<&str>,
        name: &str,
        size_bytes: u64,
        mime_type: Option<&str>,
        blake3_hash: &[u8; 32],
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let id = Uuid::now_v7().to_string();
        let size_i64 = to_i64(size_bytes, "nodes.size_bytes")?;
        self.conn.execute(
            "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, NULL)",
            params![
                id,
                parent_id,
                name,
                NodeKind::File.as_str(),
                size_i64,
                mime_type,
                blake3_hash.as_slice(),
                now
            ],
        )?;
        Ok(NodeRecord {
            id,
            parent_id: parent_id.map(str::to_owned),
            name: name.to_owned(),
            kind: NodeKind::File,
            size_bytes,
            mime_type: mime_type.map(str::to_owned),
            blake3_hash: Some(*blake3_hash),
            created_at: now,
            modified_at: now,
            deleted_at: None,
        })
    }

    /// Menyimpan metadata blob terenkripsi yang berada di Private Channel.
    pub fn insert_blob(&self, blob: &BlobRecord) -> Result<(), DbError> {
        insert_blob_row(&self.conn, blob)
    }

    /// Mengambil metadata blob berdasarkan `blob_id`.
    pub fn get_blob(&self, blob_id: &[u8; BLOB_ID_LEN]) -> Result<Option<BlobRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, channel_id, message_id, nonce_prefix, plain_size, cipher_size, is_packfile, created_at
                 FROM blobs WHERE id = ?1",
                params![blob_id.as_slice()],
                row_to_blob,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Menyimpan daftar extent milik `node_id` dalam satu transaksi.
    pub fn insert_file_extents(
        &mut self,
        node_id: &str,
        extents: &[FileExtentRecord],
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        insert_extent_rows(&tx, node_id, extents)?;
        tx.commit()?;
        Ok(())
    }

    /// Mengambil seluruh extent `node_id` secara berurutan (`extent_index ASC`).
    pub fn get_file_extents(&self, node_id: &str) -> Result<Vec<FileExtentRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT node_id, extent_index, blob_id, blob_offset, length
             FROM file_extents WHERE node_id = ?1 ORDER BY extent_index ASC",
        )?;
        let rows = stmt.query_map(params![node_id], row_to_extent)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Mengembalikan node aktif (`deleted_at IS NULL`) di bawah `parent_id`,
    /// diurutkan folder dulu lalu nama ascending (case-insensitive).
    pub fn list_children(&self, parent_id: Option<&str>) -> Result<Vec<NodeRecord>, DbError> {
        let mut stmt = if parent_id.is_some() {
            self.conn.prepare(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes
                 WHERE parent_id = ?1 AND deleted_at IS NULL
                 ORDER BY CASE WHEN kind = 'folder' THEN 0 ELSE 1 END, name COLLATE NOCASE ASC",
            )?
        } else {
            self.conn.prepare(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes
                 WHERE parent_id IS NULL AND deleted_at IS NULL
                 ORDER BY CASE WHEN kind = 'folder' THEN 0 ELSE 1 END, name COLLATE NOCASE ASC",
            )?
        };

        let mut results = Vec::new();
        let rows = if let Some(pid) = parent_id {
            stmt.query(params![pid])?
        } else {
            stmt.query([])?
        };

        let mut rows = rows;
        while let Some(row) = rows.next()? {
            results.push(row_to_node(row)?);
        }
        Ok(results)
    }

    /// Mencari node file aktif dengan hash BLAKE3 identik untuk deduplikasi.
    pub fn find_active_file_by_hash(
        &self,
        blake3_hash: &[u8; 32],
    ) -> Result<Option<NodeRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes
                 WHERE blake3_hash = ?1 AND kind = 'file' AND deleted_at IS NULL
                 LIMIT 1",
                params![blake3_hash.as_slice()],
                row_to_node,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Membuat entri file baru yang berbagi `file_extents` dengan
    /// `source_node_id` dalam satu transaksi tanpa mengunggah ulang blob.
    pub fn deduplicate_file(
        &mut self,
        parent_id: Option<&str>,
        name: &str,
        source_node_id: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let tx = self.conn.transaction()?;
        let source = tx
            .query_row(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes WHERE id = ?1 AND deleted_at IS NULL",
                params![source_node_id],
                row_to_node,
            )
            .optional()?
            .ok_or_else(|| DbError::NodeNotFound(source_node_id.to_owned()))?;

        if source.kind != NodeKind::File {
            return Err(DbError::NotAFileNode(source_node_id.to_owned()));
        }

        let new_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, NULL)",
            params![
                new_id,
                parent_id,
                name,
                NodeKind::File.as_str(),
                to_i64(source.size_bytes, "nodes.size_bytes")?,
                source.mime_type.as_deref(),
                source.blake3_hash.as_ref().map(|h| h.as_slice()),
                now
            ],
        )?;

        tx.execute(
            "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
             SELECT ?1, extent_index, blob_id, blob_offset, length
             FROM file_extents WHERE node_id = ?2",
            params![new_id, source_node_id],
        )?;

        tx.commit()?;
        Ok(NodeRecord {
            id: new_id,
            parent_id: parent_id.map(str::to_owned),
            name: name.to_owned(),
            kind: NodeKind::File,
            size_bytes: source.size_bytes,
            mime_type: source.mime_type,
            blake3_hash: source.blake3_hash,
            created_at: now,
            modified_at: now,
            deleted_at: None,
        })
    }

    /// Menghitung jumlah referensi aktif (`nodes.deleted_at IS NULL`) yang
    /// menunjuk ke `blob_id`.
    pub fn blob_ref_count(&self, blob_id: &[u8; BLOB_ID_LEN]) -> Result<u64, DbError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*)
             FROM file_extents fe
             INNER JOIN nodes n ON n.id = fe.node_id
             WHERE fe.blob_id = ?1 AND n.deleted_at IS NULL",
            params![blob_id.as_slice()],
            |row| row.get(0),
        )?;
        to_u64(count, "blob_ref_count")
    }

    /// Menandai node sebagai terhapus secara logis (soft delete / trash) beserta
    /// seluruh subtree aktifnya. Anak yang sebelumnya sudah lebih dulu berada
    /// di sampah (`deleted_at IS NOT NULL`) tidak ditimpa timestamp-nya.
    pub fn soft_delete_node(&self, node_id: &str, deleted_at: i64) -> Result<(), DbError> {
        let Some(_target) = self.get_node(node_id)? else {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        };

        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE subtree(id, parent_id, name) AS (
                 SELECT id, parent_id, name FROM nodes WHERE id = ?1 AND deleted_at IS NULL
                 UNION ALL
                 SELECT n.id, n.parent_id, n.name
                 FROM nodes n
                 INNER JOIN subtree s ON n.parent_id = s.id
                 WHERE n.deleted_at IS NULL
             )
             SELECT id, parent_id, name FROM subtree",
        )?;
        let rows = stmt
            .query_map(params![node_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        if rows.is_empty() {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        }

        // Hindari tabrakan UNIQUE (parent_id, name, deleted_at) jika ada item
        // dengan parent & nama sama yang dihapus pada detik Unix yang sama.
        let mut ts = deleted_at;
        loop {
            let mut conflict = false;
            for (_, parent_id, name) in &rows {
                let exists: bool = if let Some(pid) = parent_id.as_deref() {
                    self.conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id = ?1 AND name = ?2 AND deleted_at = ?3)",
                            params![pid, name, ts],
                            |row| row.get(0),
                        )?
                } else {
                    self.conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id IS NULL AND name = ?1 AND deleted_at = ?2)",
                            params![name, ts],
                            |row| row.get(0),
                        )?
                };
                if exists {
                    conflict = true;
                    break;
                }
            }
            if !conflict {
                break;
            }
            ts = ts.saturating_add(1);
        }

        self.conn.execute(
            "WITH RECURSIVE subtree(id) AS (
                 SELECT id FROM nodes WHERE id = ?2 AND deleted_at IS NULL
                 UNION ALL
                 SELECT n.id
                 FROM nodes n
                 INNER JOIN subtree s ON n.parent_id = s.id
                 WHERE n.deleted_at IS NULL
             )
             UPDATE nodes
             SET deleted_at = ?1, modified_at = ?1
             WHERE id IN (SELECT id FROM subtree)",
            params![ts, node_id],
        )?;
        Ok(())
    }

    /// Memindahkan folder ke Sampah bersama anak-anaknya yang baru saja dihapus
    /// satu per satu (`trashed`). Windows menghapus isi folder lebih dulu; tanpa
    /// penyatuan ini, memulihkan folder menghasilkan folder kosong.
    pub fn soft_delete_folder_with(
        &mut self,
        folder_id: &str,
        trashed: &HashSet<String>,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.soft_delete_node(folder_id, now)?;
        let children = tx
            .prepare(
                "SELECT c.id, c.deleted_at, f.deleted_at
                 FROM nodes c INNER JOIN nodes f ON f.id = c.parent_id
                 WHERE f.id = ?1 AND c.deleted_at IS NOT NULL AND c.deleted_at != f.deleted_at",
            )?
            .query_map(params![folder_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (child_id, own_time, folder_time) in children {
            if !trashed.contains(&child_id) {
                continue;
            }
            let joined = tx.execute(
                "WITH RECURSIVE subtree(id) AS (
                     SELECT ?1
                     UNION ALL
                     SELECT n.id FROM nodes n
                     INNER JOIN subtree s ON n.parent_id = s.id
                     WHERE n.deleted_at = ?2
                 )
                 UPDATE nodes SET deleted_at = ?3 WHERE id IN (SELECT id FROM subtree)",
                params![child_id, own_time, folder_time],
            );
            match joined {
                // Nama yang sama dihapus dua kali: yang ini tetap entri terpisah.
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::ConstraintViolation => {}
                other => {
                    other?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Mengembalikan hash BLAKE3 milik sebuah node file aktif.
    pub fn find_node_blake3_hash(&self, node_id: &str) -> Result<Option<[u8; 32]>, DbError> {
        let bytes_opt: Option<Option<Vec<u8>>> = self
            .conn
            .query_row(
                "SELECT blake3_hash FROM nodes WHERE id = ?1 AND deleted_at IS NULL",
                params![node_id],
                |row| row.get(0),
            )
            .optional()?;
        match bytes_opt.flatten() {
            Some(bytes) => {
                let arr: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| DbError::InvalidData("nodes.blake3_hash"))?;
                Ok(Some(arr))
            }
            None => Ok(None),
        }
    }

    /// Menghitung total node aktif (`deleted_at IS NULL`) di seluruh vault.
    pub fn count_active_nodes(&self) -> Result<usize, DbError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE deleted_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        usize::try_from(count).map_err(|_| DbError::IntegerOverflow("nodes count"))
    }

    /// Menghitung total ukuran seluruh file aktif (byte) di vault.
    pub fn total_active_file_bytes(&self) -> Result<u64, DbError> {
        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM nodes WHERE kind = 'file' AND deleted_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        to_u64(total, "total_active_file_bytes")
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

    /// Mengambil satu node aktif berdasarkan `node_id`.
    pub fn get_node(&self, node_id: &str) -> Result<Option<NodeRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes WHERE id = ?1 AND deleted_at IS NULL",
                params![node_id],
                row_to_node,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Mencari child aktif berdasarkan `(parent_id, name)` (case-insensitive).
    pub fn find_child_by_name(
        &self,
        parent_id: Option<&str>,
        name: &str,
    ) -> Result<Option<NodeRecord>, DbError> {
        if let Some(pid) = parent_id {
            self.conn
                .query_row(
                    "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                     FROM nodes
                     WHERE parent_id = ?1 AND name = ?2 COLLATE NOCASE AND deleted_at IS NULL
                     LIMIT 1",
                    params![pid, name],
                    row_to_node,
                )
                .optional()
                .map_err(Into::into)
        } else {
            self.conn
                .query_row(
                    "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                     FROM nodes
                     WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted_at IS NULL
                     LIMIT 1",
                    params![name],
                    row_to_node,
                )
                .optional()
                .map_err(Into::into)
        }
    }

    /// Mengganti nama node aktif.
    pub fn rename_node(
        &self,
        node_id: &str,
        new_name: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidData("nodes.name"));
        }
        let affected = self.conn.execute(
            "UPDATE nodes SET name = ?1, modified_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
            params![trimmed, now, node_id],
        )?;
        if affected == 0 {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        }
        self.get_node(node_id)?
            .ok_or_else(|| DbError::NodeNotFound(node_id.to_owned()))
    }

    /// Memindahkan sekumpulan node aktif ke `target_parent_id` (`None` = root)
    /// secara atomik. Nama yang bentrok diberi akhiran ` (2)`, ` (3)`, dan
    /// seterusnya; node yang sudah berada di tujuan dilewati tanpa perubahan.
    pub fn move_nodes(
        &mut self,
        node_ids: &[String],
        target_parent_id: Option<&str>,
        now: i64,
    ) -> Result<MoveOutcome, DbError> {
        // `Immediate`: kunci tulis diambil sebelum membaca, supaya penulis lain
        // (antrean transfer) tidak menggagalkan transaksi di tengah jalan.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;

        let target_chain = self.move_target_chain(target_parent_id)?;
        let mut outcome = MoveOutcome::default();
        let mut seen = HashSet::new();
        for node_id in node_ids {
            if !seen.insert(node_id) {
                continue;
            }
            let node = self
                .get_node(node_id)?
                .ok_or_else(|| DbError::NodeNotFound(node_id.clone()))?;
            if target_chain.contains(node_id) {
                return Err(DbError::MoveIntoDescendant(node_id.clone()));
            }
            if node.parent_id.as_deref() == target_parent_id {
                outcome.skipped_same_parent += 1;
                continue;
            }
            let name = self.resolve_unique_name(target_parent_id, &node.name, node.kind)?;
            tx.execute(
                "UPDATE nodes SET parent_id = ?1, name = ?2, modified_at = ?3 WHERE id = ?4",
                params![target_parent_id, name, now, node_id],
            )?;
            outcome.moved_count += 1;
            if name != node.name {
                outcome.renamed.push(name);
            }
        }
        tx.commit()?;
        Ok(outcome)
    }

    /// Tujuan pindah beserta seluruh induknya; folder di rantai ini tidak boleh
    /// ikut pindah ke tujuan itu.
    fn move_target_chain(
        &self,
        target_parent_id: Option<&str>,
    ) -> Result<HashSet<String>, DbError> {
        let Some(target_id) = target_parent_id else {
            return Ok(HashSet::new());
        };
        let target = self
            .get_node(target_id)?
            .ok_or_else(|| DbError::NodeNotFound(target_id.to_owned()))?;
        if target.kind != NodeKind::Folder {
            return Err(DbError::TargetNotAFolder(target_id.to_owned()));
        }
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE chain(id) AS (
                 SELECT ?1
                 UNION
                 SELECT n.parent_id FROM nodes n
                 INNER JOIN chain c ON n.id = c.id
                 WHERE n.parent_id IS NOT NULL
             )
             SELECT id FROM chain",
        )?;
        let chain = stmt
            .query_map(params![target_id], |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        Ok(chain)
    }

    /// Memindahkan dan/atau mengganti nama satu node persis ke `name`, seperti
    /// rename di Windows: nama yang terpakai ditolak dengan [`DbError::NameTaken`],
    /// bukan diberi akhiran. `replaced_id` (item lama di tujuan) masuk Sampah
    /// dalam transaksi yang sama. Waktu ubah node tidak berganti.
    pub fn relocate_node(
        &mut self,
        node_id: &str,
        target_parent_id: Option<&str>,
        name: &str,
        replaced_id: Option<&str>,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if self.get_node(node_id)?.is_none() {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        }
        if self.move_target_chain(target_parent_id)?.contains(node_id) {
            return Err(DbError::MoveIntoDescendant(node_id.to_owned()));
        }
        if let Some(replaced_id) = replaced_id {
            self.soft_delete_node(replaced_id, now)?;
            link_version(&tx, replaced_id, node_id, now)?;
        }
        if self
            .find_child_by_name(target_parent_id, name)?
            .is_some_and(|taken| taken.id != node_id)
        {
            return Err(DbError::NameTaken(name.to_owned()));
        }
        tx.execute(
            "UPDATE nodes SET parent_id = ?1, name = ?2 WHERE id = ?3",
            params![target_parent_id, name, node_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Mengisi waktu dibuat/diubah milik node aktif; `None` berarti tidak berubah.
    pub fn set_node_times(
        &self,
        node_id: &str,
        created_at: Option<i64>,
        modified_at: Option<i64>,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE nodes
             SET created_at = COALESCE(?1, created_at), modified_at = COALESCE(?2, modified_at)
             WHERE id = ?3 AND deleted_at IS NULL",
            params![created_at, modified_at, node_id],
        )?;
        Ok(())
    }

    /// Nama bebas pertama di `parent_id`: `foto.jpg`, `foto (2).jpg`, `foto (3).jpg`, …
    fn resolve_unique_name(
        &self,
        parent_id: Option<&str>,
        name: &str,
        kind: NodeKind,
    ) -> Result<String, DbError> {
        let (stem, ext) = split_node_name(name, kind);
        let mut candidate = name.to_owned();
        let mut idx = 2u32;
        while self.find_child_by_name(parent_id, &candidate)?.is_some() {
            candidate = format!("{stem} ({idx}){ext}");
            idx += 1;
        }
        Ok(candidate)
    }

    /// Mengambil satu node (aktif maupun di sampah) berdasarkan `node_id`.
    fn get_node_any(&self, node_id: &str) -> Result<Option<NodeRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
                 FROM nodes WHERE id = ?1",
                params![node_id],
                row_to_node,
            )
            .optional()
            .map_err(Into::into)
    }

    fn build_original_path(&self, parent_id: Option<&str>) -> String {
        let mut names = Vec::new();
        let mut current = parent_id.map(str::to_owned);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 128 {
                break;
            }
            let Ok(Some(node)) = self.get_node_any(&id) else {
                break;
            };
            names.push(node.name);
            current = node.parent_id;
        }
        names.reverse();
        if names.is_empty() {
            "Vault".to_owned()
        } else {
            format!("Vault / {}", names.join(" / "))
        }
    }

    /// Menghitung jumlah item *top-level* di menu Sampah.
    pub fn count_trashed_top_level_nodes(&self) -> Result<usize, DbError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*)
             FROM nodes n
             LEFT JOIN nodes p ON p.id = n.parent_id
             WHERE n.deleted_at IS NOT NULL
               AND (n.parent_id IS NULL OR p.id IS NULL OR p.deleted_at IS NULL OR p.deleted_at != n.deleted_at)",
            [],
            |row| row.get(0),
        )?;
        usize::try_from(count).map_err(|_| DbError::IntegerOverflow("trashed node count"))
    }

    /// Mengembalikan daftar item *top-level* di menu Sampah beserta ringkasan
    /// lokasi asal, jumlah keturunan, dan total ukuran subtree.
    pub fn list_trashed_nodes(
        &self,
        search: Option<&str>,
    ) -> Result<Vec<TrashedNodeRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.parent_id, n.name, n.kind, n.size_bytes, n.mime_type, n.blake3_hash, n.created_at, n.modified_at, n.deleted_at
             FROM nodes n
             LEFT JOIN nodes p ON p.id = n.parent_id
             WHERE n.deleted_at IS NOT NULL
               AND (n.parent_id IS NULL OR p.id IS NULL OR p.deleted_at IS NULL OR p.deleted_at != n.deleted_at)
             ORDER BY n.deleted_at DESC, n.name COLLATE NOCASE ASC",
        )?;
        let roots = stmt
            .query_map([], row_to_node)?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        let query_lower = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut out = Vec::new();
        for node in roots {
            let original_path = self.build_original_path(node.parent_id.as_deref());
            if let Some(ref q) = query_lower
                && !node.name.to_ascii_lowercase().contains(q)
                && !original_path.to_ascii_lowercase().contains(q)
            {
                continue;
            }
            let (descendant_count, total_size_bytes) = if node.kind == NodeKind::Folder {
                let ts = node.deleted_at.unwrap_or_default();
                let (cnt, sum_bytes): (i64, i64) = self.conn.query_row(
                    "WITH RECURSIVE subtree(id, kind, size_bytes) AS (
                         SELECT id, kind, size_bytes FROM nodes WHERE parent_id = ?1 AND deleted_at = ?2
                         UNION ALL
                         SELECT n.id, n.kind, n.size_bytes
                         FROM nodes n
                         INNER JOIN subtree s ON n.parent_id = s.id
                         WHERE n.deleted_at = ?2
                     )
                     SELECT COUNT(*), COALESCE(SUM(CASE WHEN kind = 'file' THEN size_bytes ELSE 0 END), 0)
                     FROM subtree",
                    params![node.id, ts],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                (
                    usize::try_from(cnt).unwrap_or(0),
                    to_u64(sum_bytes, "trashed subtree size")?,
                )
            } else {
                (0, node.size_bytes)
            };
            out.push(TrashedNodeRecord {
                node,
                original_path,
                descendant_count,
                total_size_bytes,
            });
        }
        Ok(out)
    }

    /// Memulihkan node yang di-soft-delete beserta seluruh turunannya yang
    /// memiliki timestamp `deleted_at` sama. Jika folder induk tidak aktif,
    /// item dipulihkan ke root `Vault`; bentrok nama diselesaikan otomatis.
    pub fn restore_node(&mut self, node_id: &str, now: i64) -> Result<NodeRecord, DbError> {
        let Some(node) = self.get_node_any(node_id)? else {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        };
        let Some(orig_deleted_at) = node.deleted_at else {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        };

        let target_parent: Option<String> = match node.parent_id.as_deref() {
            Some(pid) if self.get_node(pid)?.is_some() => Some(pid.to_owned()),
            _ => None,
        };
        let restored_name =
            self.resolve_restored_name(target_parent.as_deref(), &node.name, node.kind)?;

        let tx = self.conn.transaction()?;
        tx.execute(
            "WITH RECURSIVE subtree(id) AS (
                 SELECT id FROM nodes WHERE id = ?1 AND deleted_at = ?2
                 UNION ALL
                 SELECT n.id
                 FROM nodes n
                 INNER JOIN subtree s ON n.parent_id = s.id
                 WHERE n.deleted_at = ?2
             )
             UPDATE nodes
             SET deleted_at = NULL, modified_at = ?3
             WHERE id IN (SELECT id FROM subtree)",
            params![node_id, orig_deleted_at, now],
        )?;
        tx.execute(
            "UPDATE nodes SET parent_id = ?1, name = ?2, modified_at = ?3 WHERE id = ?4",
            params![target_parent.as_deref(), restored_name, now, node_id],
        )?;
        // Versi yang dipulihkan menjadi file biasa dan tidak lagi ikut dibatasi.
        tx.execute(
            "DELETE FROM file_versions
             WHERE node_id IN (SELECT id FROM nodes WHERE deleted_at IS NULL)",
            [],
        )?;
        tx.commit()?;

        self.get_node(node_id)?
            .ok_or_else(|| DbError::NodeNotFound(node_id.to_owned()))
    }

    fn resolve_restored_name(
        &self,
        parent_id: Option<&str>,
        original_name: &str,
        kind: NodeKind,
    ) -> Result<String, DbError> {
        if self.find_child_by_name(parent_id, original_name)?.is_none() {
            return Ok(original_name.to_owned());
        }
        let (stem, ext) = split_node_name(original_name, kind);
        for idx in 1..=9999u32 {
            let suffix = if idx == 1 {
                " (pulih)".to_owned()
            } else {
                format!(" (pulih {idx})")
            };
            let candidate = format!("{stem}{suffix}{ext}");
            if self.find_child_by_name(parent_id, &candidate)?.is_none() {
                return Ok(candidate);
            }
        }
        Ok(format!("{stem} ({})", Uuid::now_v7()))
    }

    /// Menghapus permanen sekumpulan node (aktif maupun di Sampah) beserta
    /// keturunannya yang sesuai secara *bottom-up*, membersihkan blob orphan
    /// (total referensi aktif + Sampah = 0), dan mengantrekan penghapusan pesan
    /// Telegram ke `pending_telegram_deletes`.
    pub fn purge_nodes(&mut self, node_ids: &[String], now: i64) -> Result<PurgeOutcome, DbError> {
        if node_ids.is_empty() {
            return Ok(PurgeOutcome::default());
        }
        let tx = self.conn.transaction()?;
        let mut target_depths: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();

        for root_id in node_ids {
            let root_info: Option<(Option<i64>,)> = tx
                .query_row(
                    "SELECT deleted_at FROM nodes WHERE id = ?1",
                    params![root_id],
                    |row| Ok((row.get(0)?,)),
                )
                .optional()?;
            let Some((deleted_at_opt,)) = root_info else {
                continue;
            };
            let rows: Vec<(String, i64)> = if let Some(ts) = deleted_at_opt {
                let mut stmt = tx.prepare(
                    "WITH RECURSIVE subtree(id, depth) AS (
                         SELECT id, 0 FROM nodes WHERE id = ?1 AND deleted_at = ?2
                         UNION ALL
                         SELECT n.id, s.depth + 1
                         FROM nodes n
                         INNER JOIN subtree s ON n.parent_id = s.id
                         WHERE n.deleted_at = ?2
                     )
                     SELECT id, depth FROM subtree",
                )?;
                stmt.query_map(params![root_id, ts], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                let mut stmt = tx.prepare(
                    "WITH RECURSIVE subtree(id, depth) AS (
                         SELECT id, 0 FROM nodes WHERE id = ?1 AND deleted_at IS NULL
                         UNION ALL
                         SELECT n.id, s.depth + 1
                         FROM nodes n
                         INNER JOIN subtree s ON n.parent_id = s.id
                         WHERE n.deleted_at IS NULL
                     )
                     SELECT id, depth FROM subtree",
                )?;
                stmt.query_map(params![root_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for (id, depth) in rows {
                let entry = target_depths.entry(id).or_insert(depth);
                if depth > *entry {
                    *entry = depth;
                }
            }
        }

        let outcome = execute_purge_tx(&tx, target_depths, now)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Mengosongkan seluruh item di Sampah secara permanen dan mengantrekan
    /// penghapusan pesan blob orphan di Telegram ke `pending_telegram_deletes`.
    pub fn empty_trash(&mut self, now: i64) -> Result<PurgeOutcome, DbError> {
        let tx = self.conn.transaction()?;
        let rows: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE trash_tree(id, depth) AS (
                     SELECT n.id, 0
                     FROM nodes n
                     LEFT JOIN nodes p ON p.id = n.parent_id
                     WHERE n.deleted_at IS NOT NULL
                       AND (n.parent_id IS NULL OR p.id IS NULL OR p.deleted_at IS NULL)
                     UNION ALL
                     SELECT n.id, t.depth + 1
                     FROM nodes n
                     INNER JOIN trash_tree t ON n.parent_id = t.id
                     WHERE n.deleted_at IS NOT NULL
                 )
                 SELECT id, depth FROM trash_tree",
            )?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut target_depths: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        for (id, depth) in rows {
            let entry = target_depths.entry(id).or_insert(depth);
            if depth > *entry {
                *entry = depth;
            }
        }
        let outcome = execute_purge_tx(&tx, target_depths, now)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Menambahkan sekumpulan `message_id` Telegram ke antrean hapus persisten.
    pub fn enqueue_pending_telegram_deletes(
        &self,
        channel_id: i64,
        message_ids: &[i64],
        reason: &str,
        now: i64,
    ) -> Result<usize, DbError> {
        let mut inserted = 0usize;
        for &msg_id in message_ids {
            let affected = self.conn.execute(
                "INSERT OR IGNORE INTO pending_telegram_deletes (channel_id, message_id, reason, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![channel_id, msg_id, reason, now],
            )?;
            inserted += affected;
        }
        Ok(inserted)
    }

    /// Mengembalikan daftar pesan Telegram yang menunggu dihapus.
    pub fn list_pending_telegram_deletes(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingTelegramDelete>, DbError> {
        let limit_i64 = i64::try_from(limit).unwrap_or(100);
        let mut stmt = self.conn.prepare(
            "SELECT channel_id, message_id, reason, created_at, attempts, last_error
             FROM pending_telegram_deletes
             ORDER BY created_at ASC, message_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit_i64], |row| {
            Ok(PendingTelegramDelete {
                channel_id: row.get(0)?,
                message_id: row.get(1)?,
                reason: row.get(2)?,
                created_at: row.get(3)?,
                attempts: row.get(4)?,
                last_error: row.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Menghapus baris dari antrean setelah berhasil dihapus di Telegram.
    pub fn remove_pending_telegram_deletes(
        &self,
        channel_id: i64,
        message_ids: &[i64],
    ) -> Result<usize, DbError> {
        let mut removed = 0usize;
        for &msg_id in message_ids {
            removed += self.conn.execute(
                "DELETE FROM pending_telegram_deletes WHERE channel_id = ?1 AND message_id = ?2",
                params![channel_id, msg_id],
            )?;
        }
        Ok(removed)
    }

    /// Mencatat kegagalan sementara pada antrean hapus Telegram.
    pub fn record_pending_telegram_delete_error(
        &self,
        channel_id: i64,
        message_ids: &[i64],
        err: &str,
    ) -> Result<(), DbError> {
        for &msg_id in message_ids {
            self.conn.execute(
                "UPDATE pending_telegram_deletes
                 SET attempts = attempts + 1, last_error = ?1
                 WHERE channel_id = ?2 AND message_id = ?3",
                params![err, channel_id, msg_id],
            )?;
        }
        Ok(())
    }

    /// Menghitung jumlah pesan Telegram yang masih menunggu dihapus.
    pub fn count_pending_telegram_deletes(&self) -> Result<usize, DbError> {
        let count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM pending_telegram_deletes", [], |row| {
                    row.get(0)
                })?;
        usize::try_from(count).map_err(|_| DbError::IntegerOverflow("pending_telegram_deletes"))
    }

    /// Mengembalikan rantai ancestor `[root, ..., node_id]` untuk breadcrumb UI.
    pub fn list_ancestors(&self, node_id: &str) -> Result<Vec<NodeRecord>, DbError> {
        let mut chain = Vec::new();
        let mut current = Some(node_id.to_owned());
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 128 {
                break;
            }
            let Some(node) = self.get_node(&id)? else {
                break;
            };
            current = node.parent_id.clone();
            chain.push(node);
        }
        chain.reverse();
        Ok(chain)
    }

    /// Mengembalikan seluruh folder aktif di vault (diurutkan case-insensitive).
    pub fn list_all_folders(&self) -> Result<Vec<NodeRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
             FROM nodes WHERE kind = 'folder' AND deleted_at IS NULL
             ORDER BY name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], row_to_node)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Daftar node terfilter menurut kategori (`all`, `photos`, `videos`, `iso`)
    /// dan kata kunci pencarian case-insensitive.
    pub fn list_nodes_filtered(
        &self,
        parent_id: Option<&str>,
        category: Option<&str>,
        search: Option<&str>,
    ) -> Result<Vec<NodeRecord>, DbError> {
        let query = search.map(str::trim).filter(|s| !s.is_empty());
        let cat = category.unwrap_or("all");

        if query.is_none() && cat == "all" {
            return self.list_children(parent_id);
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at
             FROM nodes
             WHERE deleted_at IS NULL
             ORDER BY CASE WHEN kind = 'folder' THEN 0 ELSE 1 END, name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], row_to_node)?;
        let query_lower = query.map(str::to_ascii_lowercase);
        let mut out = Vec::new();
        for item in rows {
            let node = item?;
            if let Some(ref q) = query_lower
                && !node.name.to_ascii_lowercase().contains(q)
            {
                continue;
            }
            if cat != "all" {
                if node.kind != NodeKind::File {
                    continue;
                }
                if !matches_category(&node, cat) {
                    continue;
                }
            }
            out.push(node);
        }
        Ok(out)
    }

    /// Menyimpan atau memperbarui thumbnail WebP terenkripsi.
    pub fn upsert_thumbnail(&self, thumb: &ThumbnailRecord) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO thumbnails (node_id, width, height, encrypted_webp, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(node_id) DO UPDATE SET
                 width = excluded.width,
                 height = excluded.height,
                 encrypted_webp = excluded.encrypted_webp,
                 updated_at = excluded.updated_at",
            params![
                thumb.node_id,
                i64::from(thumb.width),
                i64::from(thumb.height),
                thumb.encrypted_webp.as_slice(),
                thumb.updated_at
            ],
        )?;
        Ok(())
    }

    /// Mengambil thumbnail terenkripsi milik `node_id`.
    pub fn get_thumbnail(&self, node_id: &str) -> Result<Option<ThumbnailRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT node_id, width, height, encrypted_webp, updated_at
                 FROM thumbnails WHERE node_id = ?1",
                params![node_id],
                row_to_thumbnail,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Mengambil daftar thumbnail terenkripsi untuk sekumpulan `node_ids`.
    pub fn list_thumbnails_for_nodes(
        &self,
        node_ids: &[String],
    ) -> Result<Vec<ThumbnailRecord>, DbError> {
        let mut results = Vec::new();
        for id in node_ids {
            if let Some(rec) = self.get_thumbnail(id)? {
                results.push(rec);
            }
        }
        Ok(results)
    }

    /// Menyimpan baris job transfer baru.
    pub fn insert_transfer_job(&self, job: &TransferJobRecord) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO transfer_jobs
                (id, direction, node_id, local_path, target_parent, status, bytes_total, bytes_done, resume_state, error_message, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                job.id,
                job.direction.as_str(),
                job.node_id.as_deref(),
                job.local_path,
                job.target_parent.as_deref(),
                job.status.as_str(),
                to_i64(job.bytes_total, "transfer_jobs.bytes_total")?,
                to_i64(job.bytes_done, "transfer_jobs.bytes_done")?,
                job.resume_state.as_deref(),
                job.error_message.as_deref(),
                job.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Memperbarui status & progres job transfer.
    #[allow(clippy::too_many_arguments)]
    pub fn update_transfer_job(
        &self,
        id: &str,
        status: TransferStatus,
        bytes_done: u64,
        bytes_total: u64,
        resume_state: Option<&[u8]>,
        error_message: Option<&str>,
        updated_at: i64,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE transfer_jobs
             SET status = ?1, bytes_done = ?2, bytes_total = ?3, resume_state = ?4, error_message = ?5, updated_at = ?6
             WHERE id = ?7",
            params![
                status.as_str(),
                to_i64(bytes_done, "transfer_jobs.bytes_done")?,
                to_i64(bytes_total, "transfer_jobs.bytes_total")?,
                resume_state,
                error_message,
                updated_at,
                id,
            ],
        )?;
        Ok(())
    }

    /// Mengambil satu job transfer berdasarkan ID.
    pub fn get_transfer_job(&self, id: &str) -> Result<Option<TransferJobRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, direction, node_id, local_path, target_parent, status, bytes_total, bytes_done, resume_state, error_message, updated_at
                 FROM transfer_jobs WHERE id = ?1",
                params![id],
                row_to_transfer_job,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Mengembalikan daftar job transfer dengan urutan stabil untuk job aktif
    /// (berdasarkan ID UUIDv7) dan terbaru-selesai di atas untuk job selesai/dibatalkan.
    pub fn list_transfer_jobs(&self, limit: usize) -> Result<Vec<TransferJobRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, direction, node_id, local_path, target_parent, status, bytes_total, bytes_done, resume_state, error_message, updated_at
             FROM transfer_jobs
             ORDER BY CASE status
                 WHEN 'running' THEN 0
                 WHEN 'waiting_flood' THEN 1
                 WHEN 'queued' THEN 2
                 WHEN 'paused' THEN 3
                 WHEN 'failed' THEN 4
                 ELSE 5
             END,
             CASE WHEN status IN ('completed', 'cancelled') THEN -updated_at ELSE 0 END ASC,
             id ASC
             LIMIT ?1",
        )?;
        let limit_i64 = i64::try_from(limit).unwrap_or(100);
        let rows = stmt.query_map(params![limit_i64], row_to_transfer_job)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Mengembalikan job `running` / `waiting_flood` yang terputus ke `queued`.
    pub fn reset_interrupted_jobs_to_queued(&self, now: i64) -> Result<usize, DbError> {
        let count = self.conn.execute(
            "UPDATE transfer_jobs SET status = 'queued', updated_at = ?1
             WHERE status IN ('running', 'waiting_flood')",
            params![now],
        )?;
        Ok(count)
    }

    /// Menghapus riwayat job yang sudah selesai, dibatalkan, atau gagal.
    pub fn clear_finished_transfer_jobs(&self) -> Result<usize, DbError> {
        let count = self.conn.execute(
            "DELETE FROM transfer_jobs WHERE status IN ('completed', 'cancelled', 'failed')",
            [],
        )?;
        Ok(count)
    }

    /// Menyimpan baris bot worker baru ke `bot_workers`.
    pub fn insert_bot_worker(&self, worker: &BotWorkerRecord) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO bot_workers (id, display_name, bot_user_id, token_dpapi, enabled, flood_until, last_error, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                worker.id,
                worker.display_name,
                worker.bot_user_id,
                worker.token_dpapi.as_slice(),
                i64::from(worker.enabled),
                worker.flood_until,
                worker.last_error.as_deref(),
                worker.created_at,
            ],
        )?;
        Ok(())
    }

    /// Mengembalikan seluruh bot worker terdaftar (urut waktu pembuatan ascending).
    pub fn list_bot_workers(&self) -> Result<Vec<BotWorkerRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, display_name, bot_user_id, token_dpapi, enabled, flood_until, last_error, created_at
             FROM bot_workers
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_to_bot_worker)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Mengambil satu bot worker berdasarkan ID.
    pub fn get_bot_worker(&self, id: &str) -> Result<Option<BotWorkerRecord>, DbError> {
        self.conn
            .query_row(
                "SELECT id, display_name, bot_user_id, token_dpapi, enabled, flood_until, last_error, created_at
                 FROM bot_workers WHERE id = ?1",
                params![id],
                row_to_bot_worker,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Mengaktifkan atau menonaktifkan bot worker.
    pub fn set_bot_worker_enabled(&self, id: &str, enabled: bool) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE bot_workers SET enabled = ?1 WHERE id = ?2",
            params![i64::from(enabled), id],
        )?;
        Ok(())
    }

    /// Memperbarui status cooldown `FLOOD_WAIT` dan pesan error terakhir bot worker.
    pub fn update_bot_worker_status(
        &self,
        id: &str,
        flood_until: Option<i64>,
        last_error: Option<&str>,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE bot_workers SET flood_until = ?1, last_error = ?2 WHERE id = ?3",
            params![flood_until, last_error, id],
        )?;
        Ok(())
    }

    /// Menghapus bot worker dari tabel `bot_workers`.
    pub fn delete_bot_worker(&self, id: &str) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM bot_workers WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Menghapus tabel lokal-only (`bot_workers`, `transfer_jobs`) lalu `VACUUM`
    /// pada salinan snapshot database sebelum diunggah.
    pub fn sanitize_for_snapshot(&self) -> Result<(), DbError> {
        self.conn
            // Isi file yang belum selesai diunggah hanya ada di komputer ini. File
            // lama yang sedang diedit dicadangkan dengan isi lamanya.
            .execute_batch(
                "DELETE FROM bot_workers; DELETE FROM transfer_jobs;
                 DELETE FROM nodes WHERE id IN (
                     SELECT node_id FROM staged_files WHERE base_modified_at IS NULL);
                 UPDATE nodes SET modified_at = s.base_modified_at
                     FROM staged_files s WHERE s.node_id = nodes.id;
                 DELETE FROM staged_files; VACUUM;",
            )?;
        Ok(())
    }

    /// Membuat file kosong yang isinya menyusul lewat penampungan lokal.
    pub fn create_staged_file(
        &mut self,
        parent_id: Option<&str>,
        name: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let id = Uuid::now_v7().to_string();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, created_at, modified_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
            params![id, parent_id, name, NodeKind::File.as_str(), now],
        )?;
        tx.execute("INSERT INTO staged_files (node_id) VALUES (?1)", [&id])?;
        tx.commit()?;
        Ok(NodeRecord {
            id,
            parent_id: parent_id.map(str::to_owned),
            name: name.to_owned(),
            kind: NodeKind::File,
            size_bytes: 0,
            mime_type: None,
            blake3_hash: None,
            created_at: now,
            modified_at: now,
            deleted_at: None,
        })
    }

    /// Menandai file mulai diubah. File yang sudah selesai diunggah tetap memakai
    /// isi lamanya sampai penggantinya selesai; unggahan versi yang belum
    /// selesai ditarik.
    pub fn open_staged_file(&mut self, node_id: &str, now: i64) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        let pending = tx.execute(
            "UPDATE staged_files SET closed_at = ?2 WHERE node_id = ?1 AND closed_at IS NOT NULL",
            params![node_id, REWRITING],
        )?;
        if pending == 0
            && tx.execute(
                "INSERT INTO staged_files (node_id, size, base_len, base_modified_at)
                 SELECT id, size_bytes, size_bytes, modified_at FROM nodes
                 WHERE id = ?1 AND kind = 'file' AND blake3_hash IS NOT NULL",
                [node_id],
            )? == 0
        {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        }
        tx.execute(
            "DELETE FROM transfer_jobs
             WHERE node_id = ?1 AND direction = 'upload' AND status != 'completed'",
            [node_id],
        )?;
        drop_staged_segments(&tx, node_id, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Mencatat ukuran file yang masih ditulis supaya tampil di daftar folder.
    pub fn set_staged_size(&self, node_id: &str, size: u64, base_len: u64) -> Result<(), DbError> {
        write_staged_size(&self.conn, node_id, size, base_len)
    }

    /// File selesai ditulis dan siap diunggah.
    pub fn close_staged_file(
        &mut self,
        node_id: &str,
        size: u64,
        base_len: u64,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE staged_files SET closed_at = ?2 WHERE node_id = ?1",
            params![node_id, now],
        )?;
        write_staged_size(&tx, node_id, size, base_len)?;
        tx.commit()?;
        Ok(())
    }

    /// Menutup file yang pernah selesai ditulis tetapi terputus saat ditulis lagi.
    pub fn close_interrupted_files(&self, now: i64) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE staged_files SET closed_at = ?1 WHERE closed_at = ?2",
            [now, REWRITING],
        )?;
        Ok(())
    }

    /// Membatalkan tulisan yang belum selesai diunggah. File baru hilang; file lama
    /// kembali ke isi sebelumnya.
    pub fn discard_staged_file(&mut self, node_id: &str, now: i64) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        if self::awaits_first_upload(&tx, node_id)? {
            execute_purge_tx(&tx, [(node_id.to_owned(), 0)].into(), now)?;
        } else {
            drop_staged_segments(&tx, node_id, now)?;
            tx.execute(
                "UPDATE nodes SET modified_at = s.base_modified_at
                 FROM staged_files s WHERE s.node_id = nodes.id AND nodes.id = ?1",
                [node_id],
            )?;
            tx.execute("DELETE FROM staged_files WHERE node_id = ?1", [node_id])?;
            tx.execute(
                "DELETE FROM transfer_jobs
                 WHERE node_id = ?1 AND direction = 'upload' AND status != 'completed'",
                [node_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Ukuran sementara dan panjang isi lama yang masih berlaku; `None` bila file
    /// tidak ada di penampungan.
    pub fn staged_size(&self, node_id: &str) -> Result<Option<(u64, u64)>, DbError> {
        let row: Option<(i64, i64)> = self
            .conn
            .prepare_cached(
                "SELECT COALESCE(s.size, n.size_bytes), COALESCE(s.base_len, 0)
                 FROM staged_files s INNER JOIN nodes n ON n.id = s.node_id
                 WHERE s.node_id = ?1",
            )?
            .query_row([node_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        row.map(|(size, base_len)| {
            Ok((
                to_u64(size, "staged_files.size")?,
                to_u64(base_len, "staged_files.base_len")?,
            ))
        })
        .transpose()
    }

    /// Ukuran terbaru file lama yang sedang diedit di dalam satu folder.
    pub fn edited_sizes(
        &self,
        parent_id: Option<&str>,
    ) -> Result<std::collections::HashMap<String, u64>, DbError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.node_id, s.size FROM staged_files s
             INNER JOIN nodes n ON n.id = s.node_id
             WHERE n.parent_id IS ?1 AND s.size IS NOT NULL",
        )?;
        let rows = stmt.query_map([parent_id], |row| {
            Ok((row.get(0)?, row.get::<_, i64>(1)? as u64))
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Apakah file belum punya isi di Telegram sama sekali.
    pub fn awaits_first_upload(&self, node_id: &str) -> Result<bool, DbError> {
        self::awaits_first_upload(&self.conn, node_id)
    }

    pub fn is_staged(&self, node_id: &str) -> Result<bool, DbError> {
        self.exists("SELECT 1 FROM staged_files WHERE node_id = ?1", node_id)
    }

    /// Apakah file belum pernah selesai ditulis.
    pub fn is_being_written(&self, node_id: &str) -> Result<bool, DbError> {
        self.exists(
            "SELECT 1 FROM staged_files WHERE node_id = ?1 AND closed_at IS NULL",
            node_id,
        )
    }

    fn exists(&self, sql: &str, id: &str) -> Result<bool, DbError> {
        Ok(self.conn.prepare_cached(sql)?.exists([id])?)
    }

    pub fn unfinished_staged_files(&self) -> Result<Vec<String>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT node_id FROM staged_files WHERE closed_at IS NULL")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// File yang sudah tertutup sampai `closed_before` dan belum punya job unggah.
    pub fn staged_files_to_queue(&self, closed_before: i64) -> Result<Vec<NodeRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.parent_id, n.name, n.kind, COALESCE(s.size, n.size_bytes), n.mime_type, n.blake3_hash, n.created_at, n.modified_at, n.deleted_at
             FROM staged_files s
             INNER JOIN nodes n ON n.id = s.node_id
             WHERE s.closed_at <= ?1
               AND NOT EXISTS (
                   SELECT 1 FROM transfer_jobs j
                   WHERE j.node_id = s.node_id AND j.direction = 'upload'
                     AND j.status NOT IN ('completed', 'cancelled'))
             ORDER BY s.closed_at, n.id",
        )?;
        let rows = stmt.query_map([closed_before], row_to_node)?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Isi drive virtual yang belum sampai ke Telegram.
    pub fn drive_backlog(&self) -> Result<DriveBacklog, DbError> {
        let mut backlog = DriveBacklog::default();
        let mut stmt = self.conn.prepare_cached(
            "SELECT n.name, s.closed_at IS NULL OR s.closed_at = ?1
             FROM staged_files s INNER JOIN nodes n ON n.id = s.node_id",
        )?;
        let mut rows = stmt.query([REWRITING])?;
        while let Some(row) = rows.next()? {
            if row.get(1)? {
                backlog.writing += 1;
            } else if !is_temp_name(row.get_ref(0)?.as_str().unwrap_or_default()) {
                backlog.waiting += 1;
            }
        }
        let failed: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM transfer_jobs WHERE status = 'failed' AND direction = 'upload'
             AND node_id IN (SELECT node_id FROM staged_files)",
            [],
            |row| row.get(0),
        )?;
        backlog.failed = usize::try_from(failed).unwrap_or_default();
        Ok(backlog)
    }

    /// Mengantrekan ulang semua unggahan dari drive virtual yang gagal.
    pub fn retry_failed_drive_uploads(&self, now: i64) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE transfer_jobs SET status = 'queued', error_message = NULL, updated_at = ?1
             WHERE status = 'failed' AND direction = 'upload'
             AND node_id IN (SELECT node_id FROM staged_files)",
            [now],
        )?;
        Ok(())
    }

    /// Apakah ada file di penampungan yang tertutup setelah `time`.
    pub fn has_staged_closed_after(&self, time: i64) -> Result<bool, DbError> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM staged_files WHERE closed_at > ?1 AND closed_at < ?2")?
            .exists([time, REWRITING])?)
    }

    /// Memastikan `job` milik file yang sedang ditulis ada di antrean. Job yang gagal
    /// diganti bila terakhir berubah sebelum `retry_before`. Mengembalikan `false`
    /// bila pengguna menjedanya.
    pub fn ensure_staged_upload(
        &self,
        job: &TransferJobRecord,
        retry_before: i64,
    ) -> Result<bool, DbError> {
        let last: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT status, updated_at FROM transfer_jobs
                 WHERE node_id = ?1 AND direction = 'upload' ORDER BY id DESC LIMIT 1",
                [&job.node_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((status, updated_at)) = last {
            match TransferStatus::parse(&status)? {
                TransferStatus::Paused => return Ok(false),
                TransferStatus::Failed if updated_at >= retry_before => return Ok(true),
                TransferStatus::Queued | TransferStatus::Running | TransferStatus::WaitingFlood => {
                    return Ok(true);
                }
                _ => self.conn.execute(
                    "DELETE FROM transfer_jobs WHERE node_id = ?1 AND direction = 'upload'",
                    [&job.node_id],
                )?,
            };
        }
        self.insert_transfer_job(job)?;
        Ok(true)
    }

    /// Apakah ada unggahan dari penampungan yang masih berjalan, selain milik
    /// `except`.
    pub fn has_active_uploads(&self, except: Option<&str>) -> Result<bool, DbError> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM transfer_jobs
                 WHERE direction = 'upload' AND node_id IS NOT NULL AND node_id IS NOT ?1
                   AND status IN ('queued', 'running', 'waiting_flood')",
            )?
            .exists([except])?)
    }

    /// Hash per segmen yang sudah diunggah.
    pub fn staged_segment_hashes(
        &self,
        node_id: &str,
    ) -> Result<std::collections::HashMap<u32, [u8; 32]>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT segment, hash FROM staged_segments WHERE node_id = ?1")?;
        let rows = stmt.query_map([node_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Lokasi segmen yang sudah berada di Telegram; `extent_index` adalah nomor
    /// segmennya. `true` bila segmen itu bagian isi lama yang dipakai lagi.
    pub fn staged_segments(&self, node_id: &str) -> Result<Vec<(FileExtentRecord, bool)>, DbError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT node_id, segment, blob_id, blob_offset, length,
                    EXISTS(SELECT 1 FROM file_extents e
                           WHERE e.node_id = s.node_id AND e.blob_id = s.blob_id)
             FROM staged_segments s WHERE node_id = ?1 ORDER BY segment",
        )?;
        let rows = stmt.query_map([node_id], |row| Ok((row_to_extent(row)?, row.get(5)?)))?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Mencatat satu segmen yang sudah berada di Telegram. `blob` kosong bila
    /// segmennya memakai blob isi lama. Bila filenya sudah dihapus permanen,
    /// pesannya diantrekan untuk dihapus dan hasilnya `false`.
    pub fn add_staged_segment(
        &mut self,
        node_id: &str,
        blob: Option<&BlobRecord>,
        extent: &FileExtentRecord,
        hash: &[u8; 32],
    ) -> Result<bool, DbError> {
        let tx = self.conn.transaction()?;
        let found = tx.execute(
            "INSERT INTO staged_segments (node_id, segment, hash, blob_id, blob_offset, length)
             SELECT node_id, ?2, ?3, ?4, ?5, ?6 FROM staged_files WHERE node_id = ?1",
            params![
                node_id,
                extent.extent_index,
                hash,
                extent.blob_id.as_slice(),
                to_i64(extent.blob_offset, "staged_segments.blob_offset")?,
                to_i64(extent.length, "staged_segments.length")?
            ],
        )? > 0;
        if let (Some(blob), true) = (blob, found) {
            insert_blob_row(&tx, blob)?;
        }
        tx.commit()?;
        if let (Some(blob), false) = (blob, found) {
            self.forget_uploaded_blob(blob)?;
        }
        Ok(found)
    }

    /// Mengantrekan penghapusan blob yang telanjur diunggah tetapi tidak dipakai.
    pub fn forget_uploaded_blob(&self, blob: &BlobRecord) -> Result<(), DbError> {
        self.enqueue_pending_telegram_deletes(
            blob.channel_id,
            &[blob.message_id],
            "blob",
            blob.created_at,
        )?;
        Ok(())
    }

    /// Membuang blob `ids` yang ternyata tidak dipakai file mana pun.
    pub fn drop_unused_blobs(
        &mut self,
        ids: &[[u8; BLOB_ID_LEN]],
        now: i64,
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        drop_orphan_blobs(&tx, ids.iter().copied(), now)?;
        tx.commit()?;
        Ok(())
    }

    /// Menyelesaikan file dari penampungan: seluruh isinya kini di Telegram, yaitu
    /// segmen yang sudah tercatat ditambah `rest`. Isi lama file yang diedit
    /// menjadi versi tersendiri di Sampah. `false` bila filenya sudah tidak ada di
    /// penampungan.
    pub fn finish_staged_file(
        &mut self,
        node_id: &str,
        blake3_hash: &[u8; 32],
        mime_type: &str,
        rest: StagedContent<'_>,
        now: i64,
    ) -> Result<bool, DbError> {
        let tx = self.conn.transaction()?;
        let edit: Option<Option<i64>> = tx
            .query_row(
                "SELECT base_modified_at FROM staged_files WHERE node_id = ?1",
                [node_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(edit) = edit else {
            return Ok(false);
        };
        if let Some(base_modified_at) = edit {
            let unchanged = tx
                .prepare("SELECT 1 FROM nodes WHERE id = ?1 AND blake3_hash = ?2")?
                .exists(params![node_id, blake3_hash])?;
            if unchanged {
                // Disimpan tanpa perubahan: isi lama tetap dipakai.
                drop_staged_segments(&tx, node_id, now)?;
                tx.execute("DELETE FROM staged_files WHERE node_id = ?1", [node_id])?;
                tx.commit()?;
                return Ok(true);
            }
            keep_old_version(&tx, node_id, base_modified_at, now)?;
            tx.execute("DELETE FROM thumbnails WHERE node_id = ?1", [node_id])?;
            tx.execute(
                "UPDATE nodes SET size_bytes = s.size
                 FROM staged_files s WHERE s.node_id = nodes.id AND nodes.id = ?1",
                [node_id],
            )?;
        }
        tx.execute(
            "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
             SELECT node_id, segment, blob_id, blob_offset, length
             FROM staged_segments WHERE node_id = ?1",
            [node_id],
        )?;
        match rest {
            StagedContent::Segments => {}
            StagedContent::Extent(extent) => {
                insert_extent_rows(&tx, node_id, std::slice::from_ref(extent))?;
            }
            StagedContent::SameAs(source_id) => {
                tx.execute(
                    "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
                     SELECT ?1, extent_index, blob_id, blob_offset, length
                     FROM file_extents WHERE node_id = ?2",
                    [node_id, source_id],
                )?;
            }
        }
        tx.execute("DELETE FROM staged_files WHERE node_id = ?1", [node_id])?;
        tx.execute(
            "UPDATE nodes SET blake3_hash = ?2, mime_type = ?3 WHERE id = ?1",
            params![node_id, blake3_hash, mime_type],
        )?;
        trim_versions(&tx, &latest_version(&tx, node_id)?, now)?;
        tx.commit()?;
        Ok(true)
    }

    /// Mencatat file yang sudah digantikan `successor_id` sebagai versi lamanya di
    /// Sampah, dengan folder dan nama yang dipakai sebelum digantikan.
    pub fn trash_as_version(
        &self,
        node_id: &str,
        (parent_id, name): (Option<&str>, &str),
        successor_id: &str,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if self.get_node(node_id)?.is_some() {
            tx.execute(
                "UPDATE nodes SET parent_id = ?2, name = ?3 WHERE id = ?1",
                params![node_id, parent_id, name],
            )?;
            self.soft_delete_node(node_id, now)?;
        }
        link_version(&tx, node_id, successor_id, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Mengekspor snapshot konsisten database ke `dest_path` memakai `VACUUM INTO`.
    pub fn vacuum_into(&self, dest_path: &Path) -> Result<(), DbError> {
        if dest_path.exists() {
            let _ = std::fs::remove_file(dest_path);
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

/// Isi file yang diselesaikan di luar segmen yang sudah tercatat.
pub enum StagedContent<'a> {
    /// Semua sudah tercatat sebagai segmen.
    Segments,
    Extent(&'a FileExtentRecord),
    /// Isinya sama persis dengan file ini.
    SameAs(&'a str),
}

fn awaits_first_upload(conn: &Connection, node_id: &str) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM staged_files WHERE node_id = ?1 AND base_modified_at IS NULL",
        )?
        .exists([node_id])?)
}

fn write_staged_size(
    conn: &Connection,
    node_id: &str,
    size: u64,
    base_len: u64,
) -> Result<(), DbError> {
    let size = to_i64(size, "staged_files.size")?;
    let edited = conn.execute(
        "UPDATE staged_files SET size = ?2, base_len = ?3
         WHERE node_id = ?1 AND base_modified_at IS NOT NULL",
        params![node_id, size, to_i64(base_len, "staged_files.base_len")?],
    )?;
    if edited == 0 {
        conn.execute(
            "UPDATE nodes SET size_bytes = ?2 WHERE id = ?1",
            params![node_id, size],
        )?;
    }
    Ok(())
}

/// Melupakan segmen yang sudah diunggah, termasuk blob-nya di Telegram.
fn drop_staged_segments(tx: &Transaction<'_>, node_id: &str, now: i64) -> Result<(), DbError> {
    let blobs = tx
        .prepare("SELECT blob_id FROM staged_segments WHERE node_id = ?1")?
        .query_map([node_id], |row| row.get(0))?
        .collect::<Result<Vec<[u8; BLOB_ID_LEN]>, _>>()?;
    tx.execute("DELETE FROM staged_segments WHERE node_id = ?1", [node_id])?;
    drop_orphan_blobs(tx, blobs, now)?;
    Ok(())
}

/// Memindahkan isi yang akan diganti ke node versi tersendiri di Sampah.
fn keep_old_version(
    tx: &Transaction<'_>,
    node_id: &str,
    modified_at: i64,
    now: i64,
) -> Result<(), DbError> {
    let id = Uuid::now_v7().to_string();
    // File kosong tidak punya isi yang perlu disimpan.
    let kept = tx.execute(
        "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at)
         SELECT ?1, n.parent_id, n.name, n.kind, n.size_bytes, n.mime_type, n.blake3_hash, n.created_at, ?3,
                MAX(?4, 1 + COALESCE((SELECT MAX(o.deleted_at) FROM nodes o
                                      WHERE o.parent_id IS n.parent_id AND o.name = n.name
                                        AND o.deleted_at >= ?4), 0))
         FROM nodes n WHERE n.id = ?2 AND n.size_bytes > 0",
        params![id, node_id, modified_at, now],
    )?;
    if kept > 0 {
        tx.execute(
            "UPDATE file_extents SET node_id = ?1 WHERE node_id = ?2",
            [&id, node_id],
        )?;
        tx.execute(
            "INSERT INTO file_versions (node_id, version_of) VALUES (?1, ?2)",
            [&id, &latest_version(tx, node_id)?],
        )?;
    }
    Ok(())
}

/// File yang menggantikan `node_id`, atau `node_id` sendiri bila belum digantikan.
fn latest_version(tx: &Transaction<'_>, node_id: &str) -> Result<String, DbError> {
    Ok(tx
        .query_row(
            "SELECT version_of FROM file_versions WHERE node_id = ?1",
            [node_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| node_id.to_owned()))
}

/// Menjadikan `node_id` beserta versi-versi lamanya milik `successor_id`.
fn link_version(
    tx: &Transaction<'_>,
    node_id: &str,
    successor_id: &str,
    now: i64,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT OR REPLACE INTO file_versions (node_id, version_of) VALUES (?1, ?2)",
        [node_id, successor_id],
    )?;
    tx.execute(
        "UPDATE file_versions SET version_of = ?2 WHERE version_of = ?1",
        [node_id, successor_id],
    )?;
    trim_versions(tx, successor_id, now)
}

/// Menghapus permanen versi lama `node_id` di luar [`MAX_FILE_VERSIONS`] terbaru.
fn trim_versions(tx: &Transaction<'_>, node_id: &str, now: i64) -> Result<(), DbError> {
    let extra = tx
        .prepare(
            "SELECT n.id FROM file_versions v INNER JOIN nodes n ON n.id = v.node_id
             WHERE v.version_of = ?1 AND n.deleted_at IS NOT NULL
             ORDER BY n.deleted_at DESC, n.id DESC LIMIT -1 OFFSET ?2",
        )?
        .query_map(params![node_id, MAX_FILE_VERSIONS as i64], |row| {
            Ok((row.get(0)?, 0))
        })?
        .collect::<Result<_, _>>()?;
    execute_purge_tx(tx, extra, now)?;
    Ok(())
}

/// Membuang blob yang tidak lagi dipakai file mana pun (aktif, Sampah, atau
/// penampungan) dan mengantrekan penghapusan pesannya di Telegram.
fn drop_orphan_blobs(
    tx: &Transaction<'_>,
    candidates: impl IntoIterator<Item = [u8; BLOB_ID_LEN]>,
    now: i64,
) -> Result<(Vec<[u8; BLOB_ID_LEN]>, usize), DbError> {
    let mut orphan_blob_ids = Vec::new();
    let mut queued_telegram_deletes = 0usize;
    for blob_id in candidates {
        let used = tx
            .prepare_cached(
                "SELECT 1 FROM file_extents WHERE blob_id = ?1
                 UNION ALL SELECT 1 FROM staged_segments WHERE blob_id = ?1",
            )?
            .exists([blob_id.as_slice()])?;
        if used {
            continue;
        }
        let msg_ref: Option<(i64, i64)> = tx
            .query_row(
                "SELECT channel_id, message_id FROM blobs WHERE id = ?1",
                params![blob_id.as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((channel_id, message_id)) = msg_ref {
            tx.execute(
                "DELETE FROM blobs WHERE id = ?1",
                params![blob_id.as_slice()],
            )?;
            queued_telegram_deletes += tx.execute(
                "INSERT OR IGNORE INTO pending_telegram_deletes (channel_id, message_id, reason, created_at)
                 VALUES (?1, ?2, 'blob', ?3)",
                params![channel_id, message_id, now],
            )?;
            orphan_blob_ids.push(blob_id);
        }
    }
    Ok((orphan_blob_ids, queued_telegram_deletes))
}

fn insert_blob_row(conn: &Connection, blob: &BlobRecord) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO blobs (id, channel_id, message_id, nonce_prefix, plain_size, cipher_size, is_packfile, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            blob.id.as_slice(),
            blob.channel_id,
            blob.message_id,
            blob.nonce_prefix.as_slice(),
            to_i64(blob.plain_size, "blobs.plain_size")?,
            to_i64(blob.cipher_size, "blobs.cipher_size")?,
            i64::from(blob.is_packfile),
            blob.created_at
        ],
    )?;
    Ok(())
}

fn insert_extent_rows(
    conn: &Connection,
    node_id: &str,
    extents: &[FileExtentRecord],
) -> Result<(), DbError> {
    let mut stmt = conn.prepare(
        "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for ext in extents {
        stmt.execute(params![
            node_id,
            i64::from(ext.extent_index),
            ext.blob_id.as_slice(),
            to_i64(ext.blob_offset, "file_extents.blob_offset")?,
            to_i64(ext.length, "file_extents.length")?,
        ])?;
    }
    Ok(())
}

fn execute_purge_tx(
    tx: &rusqlite::Transaction<'_>,
    target_depths: std::collections::HashMap<String, i64>,
    now: i64,
) -> Result<PurgeOutcome, DbError> {
    if target_depths.is_empty() {
        return Ok(PurgeOutcome::default());
    }

    // Re-parent setiap anak langsung yang TIDAK ikut terhapus ke root Vault
    // agar FK `parent_id ON DELETE RESTRICT` selalu aman (mis. file yang dihapus
    // lebih dulu pada timestamp berbeda atau anak aktif anomali dari versi lama).
    for target_id in target_depths.keys() {
        let children: Vec<(String, String, Option<i64>)> = {
            let mut stmt =
                tx.prepare("SELECT id, name, deleted_at FROM nodes WHERE parent_id = ?1")?;
            stmt.query_map(params![target_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for (child_id, child_name, child_deleted_at) in children {
            if target_depths.contains_key(&child_id) {
                continue;
            }
            if let Some(ts) = child_deleted_at {
                let mut next_ts = ts;
                loop {
                    let conflict: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id IS NULL AND name = ?1 AND deleted_at = ?2 AND id != ?3)",
                        params![child_name, next_ts, child_id],
                        |row| row.get(0),
                    )?;
                    if !conflict {
                        break;
                    }
                    next_ts = next_ts.saturating_add(1);
                }
                tx.execute(
                    "UPDATE nodes SET parent_id = NULL, deleted_at = ?1 WHERE id = ?2",
                    params![next_ts, child_id],
                )?;
            } else {
                let mut next_name = child_name.clone();
                let mut idx = 1u32;
                loop {
                    let conflict: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted_at IS NULL AND id != ?2)",
                        params![next_name, child_id],
                        |row| row.get(0),
                    )?;
                    if !conflict {
                        break;
                    }
                    next_name = format!("{child_name} (pulih {idx})");
                    idx = idx.saturating_add(1);
                }
                tx.execute(
                    "UPDATE nodes SET parent_id = NULL, name = ?1 WHERE id = ?2",
                    params![next_name, child_id],
                )?;
            }
        }
    }

    // Kumpulkan seluruh blob_id yang direferensikan oleh node target.
    let mut candidate_blobs: std::collections::HashSet<[u8; BLOB_ID_LEN]> =
        std::collections::HashSet::new();
    for target_id in target_depths.keys() {
        let mut stmt = tx.prepare(
            "SELECT blob_id FROM file_extents WHERE node_id = ?1
             UNION SELECT blob_id FROM staged_segments WHERE node_id = ?1",
        )?;
        let blob_rows = stmt.query_map(params![target_id], |row| row.get::<_, Vec<u8>>(0))?;
        for b in blob_rows {
            let raw = b?;
            if let Ok(arr) = <[u8; BLOB_ID_LEN]>::try_from(raw.as_slice()) {
                candidate_blobs.insert(arr);
            }
        }
    }

    // Urutkan bottom-up (depth DESC) sebelum DELETE dari `nodes`.
    let mut ordered: Vec<(String, i64)> = target_depths.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut purged_node_ids = Vec::with_capacity(ordered.len());
    for (id, _) in ordered {
        tx.execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
        purged_node_ids.push(id);
    }

    let (orphan_blob_ids, queued_telegram_deletes) = drop_orphan_blobs(tx, candidate_blobs, now)?;

    Ok(PurgeOutcome {
        purged_node_ids,
        orphan_blob_ids,
        queued_telegram_deletes,
    })
}

fn matches_category(node: &NodeRecord, category: &str) -> bool {
    let mime = node.mime_type.as_deref().unwrap_or("");
    let lower_name = node.name.to_ascii_lowercase();
    match category {
        "photos" => mime.starts_with("image/"),
        "videos" => mime.starts_with("video/"),
        "iso" => {
            mime == "application/x-iso9660-image"
                || mime == "application/zip"
                || mime == "application/x-7z-compressed"
                || [".iso", ".zip", ".7z", ".tar", ".gz", ".rar", ".xz", ".zst"]
                    .iter()
                    .any(|ext| lower_name.ends_with(ext))
        }
        _ => true,
    }
}

fn to_i64(val: u64, field: &'static str) -> Result<i64, DbError> {
    i64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
}

fn to_u64(val: i64, field: &'static str) -> Result<u64, DbError> {
    u64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
}

/// Memecah nama menjadi `(stem, ekstensi termasuk titik)`; folder dan dotfile
/// tidak punya ekstensi.
fn split_node_name(name: &str, kind: NodeKind) -> (&str, &str) {
    match name.rfind('.') {
        Some(pos) if pos > 0 && kind == NodeKind::File => name.split_at(pos),
        _ => (name, ""),
    }
}

fn row_to_node(row: &Row<'_>) -> rusqlite::Result<NodeRecord> {
    let kind_raw: String = row.get(3)?;
    let kind = NodeKind::parse(&kind_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let size_i64: i64 = row.get(4)?;
    let hash_opt: Option<Vec<u8>> = row.get(6)?;
    let blake3_hash = match hash_opt {
        Some(bytes) => {
            let arr: [u8; 32] = bytes.try_into().map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Blob,
                    Box::new(DbError::InvalidData("nodes.blake3_hash")),
                )
            })?;
            Some(arr)
        }
        None => None,
    };

    Ok(NodeRecord {
        id: row.get(0)?,
        parent_id: row.get(1)?,
        name: row.get(2)?,
        kind,
        size_bytes: to_u64(size_i64, "nodes.size_bytes").map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                4,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?,
        mime_type: row.get(5)?,
        blake3_hash,
        created_at: row.get(7)?,
        modified_at: row.get(8)?,
        deleted_at: row.get(9)?,
    })
}

fn row_to_blob(row: &Row<'_>) -> rusqlite::Result<BlobRecord> {
    let id_vec: Vec<u8> = row.get(0)?;
    let id: [u8; BLOB_ID_LEN] = id_vec.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Blob,
            Box::new(DbError::InvalidData("blobs.id")),
        )
    })?;
    let nonce_vec: Vec<u8> = row.get(3)?;
    let nonce_prefix: [u8; NONCE_PREFIX_LEN] = nonce_vec.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Blob,
            Box::new(DbError::InvalidData("blobs.nonce_prefix")),
        )
    })?;
    let plain_i64: i64 = row.get(4)?;
    let cipher_i64: i64 = row.get(5)?;
    let is_pack_i64: i64 = row.get(6)?;

    Ok(BlobRecord {
        id,
        channel_id: row.get(1)?,
        message_id: row.get(2)?,
        nonce_prefix,
        plain_size: to_u64(plain_i64, "blobs.plain_size").map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                4,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?,
        cipher_size: to_u64(cipher_i64, "blobs.cipher_size").map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?,
        is_packfile: is_pack_i64 != 0,
        created_at: row.get(7)?,
    })
}

fn row_to_extent(row: &Row<'_>) -> rusqlite::Result<FileExtentRecord> {
    let idx_i64: i64 = row.get(1)?;
    let blob_vec: Vec<u8> = row.get(2)?;
    let blob_id: [u8; BLOB_ID_LEN] = blob_vec.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Blob,
            Box::new(DbError::InvalidData("file_extents.blob_id")),
        )
    })?;
    let offset_i64: i64 = row.get(3)?;
    let len_i64: i64 = row.get(4)?;

    Ok(FileExtentRecord {
        node_id: row.get(0)?,
        extent_index: u32::try_from(idx_i64).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Integer,
                Box::new(DbError::IntegerOverflow("file_extents.extent_index")),
            )
        })?,
        blob_id,
        blob_offset: to_u64(offset_i64, "file_extents.blob_offset").map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?,
        length: to_u64(len_i64, "file_extents.length").map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                4,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?,
    })
}

fn row_to_thumbnail(row: &Row<'_>) -> rusqlite::Result<ThumbnailRecord> {
    let width_i64: i64 = row.get(1)?;
    let height_i64: i64 = row.get(2)?;
    Ok(ThumbnailRecord {
        node_id: row.get(0)?,
        width: u32::try_from(width_i64).unwrap_or(0),
        height: u32::try_from(height_i64).unwrap_or(0),
        encrypted_webp: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn row_to_transfer_job(row: &Row<'_>) -> rusqlite::Result<TransferJobRecord> {
    let dir_raw: String = row.get(1)?;
    let direction = TransferDirection::parse(&dir_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let status_raw: String = row.get(5)?;
    let status = TransferStatus::parse(&status_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let total_i64: i64 = row.get(6)?;
    let done_i64: i64 = row.get(7)?;
    Ok(TransferJobRecord {
        id: row.get(0)?,
        direction,
        node_id: row.get(2)?,
        local_path: row.get(3)?,
        target_parent: row.get(4)?,
        status,
        bytes_total: to_u64(total_i64, "transfer_jobs.bytes_total").unwrap_or(0),
        bytes_done: to_u64(done_i64, "transfer_jobs.bytes_done").unwrap_or(0),
        resume_state: row.get(8)?,
        error_message: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn row_to_bot_worker(row: &Row<'_>) -> rusqlite::Result<BotWorkerRecord> {
    let enabled_i64: i64 = row.get(4)?;
    Ok(BotWorkerRecord {
        id: row.get(0)?,
        display_name: row.get(1)?,
        bot_user_id: row.get(2)?,
        token_dpapi: row.get(3)?,
        enabled: enabled_i64 != 0,
        flood_until: row.get(5)?,
        last_error: row.get(6)?,
        created_at: row.get(7)?,
    })
}

#[cfg(test)]
#[path = "tests/db.rs"]
mod tests;
