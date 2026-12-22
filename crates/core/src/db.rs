//! Database metadata SQLite (WAL) NusaDisk dan deduplikasi berbasis hash BLAKE3.
//!
//! Skema tabel dan index mengikuti spesifikasi §4 (`vault_meta`, `nodes`,
//! `blobs`, `file_extents`, `thumbnails`, `transfer_jobs`, `bot_workers`).

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::crypto::{BLOB_ID_LEN, NONCE_PREFIX_LEN};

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

CREATE INDEX IF NOT EXISTS idx_nodes_parent ON nodes(parent_id, kind, name) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_nodes_hash ON nodes(blake3_hash) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_extents_blob ON file_extents(blob_id);
CREATE INDEX IF NOT EXISTS idx_jobs_status ON transfer_jobs(status, updated_at);
"#;

/// Error operasi database SQLite vault.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("node not found: {0}")]
    NodeNotFound(String),
    #[error("expected file node for deduplication: {0}")]
    NotAFileNode(String),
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

/// Arah antrean transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    Upload,
    Download,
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
        self.set_meta(SCHEMA_VERSION_KEY, &SCHEMA_VERSION.to_le_bytes())?;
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
        let plain_i64 = to_i64(blob.plain_size, "blobs.plain_size")?;
        let cipher_i64 = to_i64(blob.cipher_size, "blobs.cipher_size")?;
        self.conn.execute(
            "INSERT INTO blobs (id, channel_id, message_id, nonce_prefix, plain_size, cipher_size, is_packfile, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                blob.id.as_slice(),
                blob.channel_id,
                blob.message_id,
                blob.nonce_prefix.as_slice(),
                plain_i64,
                cipher_i64,
                i64::from(blob.is_packfile),
                blob.created_at
            ],
        )?;
        Ok(())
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
        {
            let mut stmt = tx.prepare(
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
        }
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

    /// Menandai node sebagai terhapus secara logis (soft delete / trash).
    pub fn soft_delete_node(&self, node_id: &str, deleted_at: i64) -> Result<(), DbError> {
        let affected = self.conn.execute(
            "UPDATE nodes SET deleted_at = ?1, modified_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![deleted_at, node_id],
        )?;
        if affected == 0 {
            return Err(DbError::NodeNotFound(node_id.to_owned()));
        }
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
}

fn to_i64(val: u64, field: &'static str) -> Result<i64, DbError> {
    i64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
}

fn to_u64(val: i64, field: &'static str) -> Result<u64, DbError> {
    u64::try_from(val).map_err(|_| DbError::IntegerOverflow(field))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wal_mode_foreign_keys_and_idempotent_migration() {
        let dir = std::env::temp_dir().join(format!("nusadisk-db-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("vault.db");

        {
            let db = VaultDb::open(&db_path).expect("open WAL db");
            assert_eq!(db.journal_mode().unwrap().to_ascii_lowercase(), "wal");
            let ver = db.get_meta(SCHEMA_VERSION_KEY).unwrap().unwrap();
            assert_eq!(ver, SCHEMA_VERSION.to_le_bytes());

            // Migrasi ulang harus idempoten.
            db.migrate().expect("idempotent migrate");

            // Foreign key harus aktif (parent tidak ada -> ditolak).
            assert!(
                db.create_folder(Some("nonexistent-parent"), "Bad", 100)
                    .is_err()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_file_ordering_dedup_and_ref_count() {
        let mut db = VaultDb::open_in_memory().expect("open memory db");
        let root_folder = db.create_folder(None, "Foto", 1000).expect("folder");
        let _alpha_file = db
            .create_file_node(None, "alpha.txt", 10, Some("text/plain"), &[1u8; 32], 1001)
            .expect("alpha file");
        let _z_folder = db.create_folder(None, "arsip", 1002).expect("arsip folder");

        let root_children = db.list_children(None).expect("list root");
        let names: Vec<&str> = root_children.iter().map(|n| n.name.as_str()).collect();
        // Folder dulu (case-insensitive), baru file.
        assert_eq!(names, vec!["arsip", "Foto", "alpha.txt"]);

        let hash = [0x9Au8; 32];
        let blob_id = [0x7Bu8; BLOB_ID_LEN];
        let blob = BlobRecord {
            id: blob_id,
            channel_id: -1001234567890,
            message_id: 42,
            nonce_prefix: [0x5Cu8; NONCE_PREFIX_LEN],
            plain_size: 2048,
            cipher_size: 2064,
            is_packfile: false,
            created_at: 1010,
        };
        db.insert_blob(&blob).expect("insert blob");
        assert_eq!(db.get_blob(&blob_id).unwrap(), Some(blob));

        let file1 = db
            .create_file_node(
                Some(&root_folder.id),
                "liburan.jpg",
                2048,
                Some("image/jpeg"),
                &hash,
                1010,
            )
            .expect("file1");
        db.insert_file_extents(
            &file1.id,
            &[FileExtentRecord {
                node_id: file1.id.clone(),
                extent_index: 0,
                blob_id,
                blob_offset: 0,
                length: 2048,
            }],
        )
        .expect("insert extents");
        assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 1);

        let found = db
            .find_active_file_by_hash(&hash)
            .unwrap()
            .expect("should find by hash");
        assert_eq!(found.id, file1.id);

        // Deduplikasi tanpa upload ulang.
        let file2 = db
            .deduplicate_file(Some(&root_folder.id), "liburan-copy.jpg", &file1.id, 1020)
            .expect("dedup");
        assert_ne!(file2.id, file1.id);
        assert_eq!(file2.blake3_hash, Some(hash));
        assert_eq!(db.get_file_extents(&file2.id).unwrap().len(), 1);
        assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 2);

        // Soft delete file1 menurunkan ref_count ke 1.
        db.soft_delete_node(&file1.id, 1030).expect("soft delete");
        assert_eq!(db.blob_ref_count(&blob_id).unwrap(), 1);
        let children = db.list_children(Some(&root_folder.id)).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, file2.id);

        // Pencarian by hash kini menemukan file2.
        let found_after = db.find_active_file_by_hash(&hash).unwrap().unwrap();
        assert_eq!(found_after.id, file2.id);
    }
}
