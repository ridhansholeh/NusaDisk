//! File yang ditulis lewat drive virtual: penampungan, antrean unggah, dan versi lama.

use uuid::Uuid;

use crate::staging::is_temp_name;

use super::*;

impl VaultDb {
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

    /// Versi lama `node_id` yang isinya berbeda dari isi sekarang, terbaru lebih dulu.
    pub fn list_versions(&self, node_id: &str) -> Result<Vec<NodeRecord>, DbError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT n.id, n.parent_id, n.name, n.kind, n.size_bytes, n.mime_type, n.blake3_hash, n.created_at, n.modified_at, n.deleted_at
             FROM file_versions v
             INNER JOIN nodes n ON n.id = v.node_id
             INNER JOIN nodes c ON c.id = v.version_of
             WHERE v.version_of = ?1 AND n.deleted_at IS NOT NULL
               AND n.blake3_hash IS NOT NULL AND n.blake3_hash IS NOT c.blake3_hash
               AND NOT EXISTS (SELECT 1 FROM staged_files s WHERE s.node_id = n.id)
             ORDER BY n.deleted_at DESC, n.id DESC",
        )?;
        let versions = stmt.query_map([node_id], row_to_node)?;
        versions.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Mengembalikan isi dan waktu ubah `node_id` ke salah satu versi lamanya. Isi
    /// sekarang disimpan sebagai versi, jadi pemulihan bisa dibatalkan. Versi yang
    /// dipulihkan tetap di Sampah dan memakai blob yang sama.
    pub fn restore_version(
        &mut self,
        node_id: &str,
        version_id: &str,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if self.is_staged(node_id)? {
            return Err(DbError::FileBusy(node_id.to_owned()));
        }
        let current = self
            .get_node(node_id)?
            .ok_or_else(|| DbError::NodeNotFound(node_id.to_owned()))?;
        let versions = self.list_versions(node_id)?;
        let version = versions
            .iter()
            .find(|version| version.id == version_id)
            .ok_or_else(|| DbError::NodeNotFound(version_id.to_owned()))?;
        // Bolak-balik di antara dua versi tidak boleh mendesak versi lain keluar.
        let already_kept = tx
            .prepare(
                "SELECT 1 FROM file_versions v INNER JOIN nodes n ON n.id = v.node_id
                 WHERE v.version_of = ?1 AND n.deleted_at IS NOT NULL AND n.blake3_hash = ?2",
            )?
            .exists(params![node_id, current.blake3_hash])?;
        if !already_kept {
            keep_old_version(&tx, node_id, current.modified_at, now)?;
        }
        tx.execute("DELETE FROM file_extents WHERE node_id = ?1", [node_id])?;
        tx.execute(
            "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
             SELECT ?1, extent_index, blob_id, blob_offset, length
             FROM file_extents WHERE node_id = ?2",
            [node_id, version_id],
        )?;
        tx.execute(
            "UPDATE nodes SET size_bytes = ?2, mime_type = ?3, blake3_hash = ?4, modified_at = ?5
             WHERE id = ?1",
            params![
                node_id,
                to_i64(version.size_bytes, "nodes.size_bytes")?,
                version.mime_type,
                version.blake3_hash,
                version.modified_at,
            ],
        )?;
        tx.execute("DELETE FROM thumbnails WHERE node_id = ?1", [node_id])?;
        trim_versions(&tx, node_id, now)?;
        tx.commit()?;
        Ok(())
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
pub(super) fn link_version(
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
