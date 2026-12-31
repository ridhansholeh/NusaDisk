//! Folder, file, blob, letak isi file, dan thumbnail.

use std::collections::HashSet;

use rusqlite::Row;
use uuid::Uuid;

use super::*;

impl VaultDb {
    /// Membuat folder baru dengan ID UUIDv7 stabil. Nama yang terpakai diberi akhiran.
    pub fn create_folder(
        &self,
        parent_id: Option<&str>,
        name: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let id = Uuid::now_v7().to_string();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let name = self.resolve_unique_name(parent_id, name, NodeKind::Folder, None)?;
        tx.execute(
            "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash, created_at, modified_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, 0, NULL, NULL, ?5, ?5, NULL)",
            params![id, parent_id, name, NodeKind::Folder.as_str(), now],
        )?;
        tx.commit()?;
        Ok(NodeRecord {
            id,
            parent_id: parent_id.map(str::to_owned),
            name,
            kind: NodeKind::Folder,
            size_bytes: 0,
            mime_type: None,
            blake3_hash: None,
            created_at: now,
            modified_at: now,
            deleted_at: None,
        })
    }

    /// Membuat entri file baru dengan ID UUIDv7 stabil. Nama yang terpakai diberi akhiran.
    pub fn create_file_node(
        &self,
        parent_id: Option<&str>,
        name: &str,
        size_bytes: u64,
        mime_type: Option<&str>,
        blake3_hash: &[u8; 32],
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let node = self.insert_file(parent_id, name, size_bytes, mime_type, blake3_hash, now)?;
        tx.commit()?;
        Ok(node)
    }

    /// Bagian [`Self::create_file_node`] yang berjalan di transaksi pemanggil.
    pub(super) fn insert_file(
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
        let name = self.resolve_unique_name(parent_id, name, NodeKind::File, None)?;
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
            name,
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
    /// `source_node_id` dalam satu transaksi tanpa mengunggah ulang blob. Nama yang
    /// terpakai diberi akhiran.
    pub fn deduplicate_file(
        &mut self,
        parent_id: Option<&str>,
        name: &str,
        source_node_id: &str,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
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
        let name = self.resolve_unique_name(parent_id, name, NodeKind::File, None)?;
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
            name,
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

    /// Mengembalikan hash BLAKE3 milik sebuah node file, termasuk versi lama di Sampah.
    pub fn find_node_blake3_hash(&self, node_id: &str) -> Result<Option<[u8; 32]>, DbError> {
        let bytes_opt: Option<Option<Vec<u8>>> = self
            .conn
            .query_row(
                "SELECT blake3_hash FROM nodes WHERE id = ?1",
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

    /// Mengganti nama node aktif. Nama yang terpakai diberi akhiran, dan waktu ubah
    /// node tidak berganti.
    pub fn rename_node(&self, node_id: &str, new_name: &str) -> Result<NodeRecord, DbError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidData("nodes.name"));
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut node = self
            .get_node(node_id)?
            .ok_or_else(|| DbError::NodeNotFound(node_id.to_owned()))?;
        node.name =
            self.resolve_unique_name(node.parent_id.as_deref(), trimmed, node.kind, Some(node_id))?;
        tx.execute(
            "UPDATE nodes SET name = ?1 WHERE id = ?2",
            params![node.name, node_id],
        )?;
        tx.commit()?;
        Ok(node)
    }

    /// Memindahkan sekumpulan node aktif ke `target_parent_id` (`None` = root)
    /// secara atomik. Nama yang bentrok diberi akhiran ` (2)`, ` (3)`, dan
    /// seterusnya; node yang sudah berada di tujuan dilewati tanpa perubahan. Waktu
    /// ubah node tidak berganti.
    pub fn move_nodes(
        &mut self,
        node_ids: &[String],
        target_parent_id: Option<&str>,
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
            let name = self.resolve_unique_name(target_parent_id, &node.name, node.kind, None)?;
            tx.execute(
                "UPDATE nodes SET parent_id = ?1, name = ?2 WHERE id = ?3",
                params![target_parent_id, name, node_id],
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
    /// Nama milik `own_id` sendiri tidak dianggap terpakai.
    fn resolve_unique_name(
        &self,
        parent_id: Option<&str>,
        name: &str,
        kind: NodeKind,
        own_id: Option<&str>,
    ) -> Result<String, DbError> {
        let mut taken = self.conn.prepare_cached(
            "SELECT 1 FROM nodes WHERE parent_id IS ?1 AND name = ?2 COLLATE NOCASE
             AND deleted_at IS NULL AND id IS NOT ?3",
        )?;
        let (stem, ext) = split_node_name(name, kind);
        let mut candidate = name.to_owned();
        let mut idx = 2u32;
        while taken.exists(params![parent_id, candidate, own_id])? {
            candidate = format!("{stem} ({idx}){ext}");
            idx += 1;
        }
        Ok(candidate)
    }

    /// Mengambil satu node (aktif maupun di sampah) berdasarkan `node_id`.
    pub fn get_node_any(&self, node_id: &str) -> Result<Option<NodeRecord>, DbError> {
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
}

pub(super) fn insert_blob_row(conn: &Connection, blob: &BlobRecord) -> Result<(), DbError> {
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

pub(super) fn insert_extent_rows(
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

/// Memecah nama menjadi `(stem, ekstensi termasuk titik)`; folder dan dotfile
/// tidak punya ekstensi.
pub(crate) fn split_node_name(name: &str, kind: NodeKind) -> (&str, &str) {
    match name.rfind('.') {
        Some(pos) if pos > 0 && kind == NodeKind::File => name.split_at(pos),
        _ => (name, ""),
    }
}

pub(super) fn row_to_node(row: &Row<'_>) -> rusqlite::Result<NodeRecord> {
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

pub(super) fn row_to_blob(row: &Row<'_>) -> rusqlite::Result<BlobRecord> {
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

pub(super) fn row_to_extent(row: &Row<'_>) -> rusqlite::Result<FileExtentRecord> {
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
