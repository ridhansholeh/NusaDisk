//! Sampah, hapus permanen, dan antrean hapus pesan Telegram.

use std::collections::HashSet;

use uuid::Uuid;

use super::*;

impl VaultDb {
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
             SET deleted_at = ?1
             WHERE id IN (SELECT id FROM subtree)",
            params![ts, node_id],
        )?;
        Ok(())
    }

    /// [`Self::soft_delete_node`] untuk beberapa node sekaligus: semua atau tidak
    /// sama sekali. Node yang sudah terhapus, misalnya bersama foldernya, dilewati.
    pub fn soft_delete_nodes(&mut self, node_ids: &[String], now: i64) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for node_id in node_ids {
            match self.soft_delete_node(node_id, now) {
                Err(DbError::NodeNotFound(_)) => {}
                other => other?,
            }
        }
        tx.commit()?;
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
    pub fn restore_node(&mut self, node_id: &str) -> Result<NodeRecord, DbError> {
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
             SET deleted_at = NULL
             WHERE id IN (SELECT id FROM subtree)",
            params![node_id, orig_deleted_at],
        )?;
        tx.execute(
            "UPDATE nodes SET parent_id = ?1, name = ?2 WHERE id = ?3",
            params![target_parent.as_deref(), restored_name, node_id],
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
}

/// Membuang blob yang tidak lagi dipakai file mana pun (aktif, Sampah, atau
/// penampungan) dan mengantrekan penghapusan pesannya di Telegram.
pub(super) fn drop_orphan_blobs(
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
            queued_telegram_deletes += if sync::is_enabled(tx)? {
                sync::trash_blob(tx, channel_id, message_id)?
            } else {
                tx.execute(
                    "INSERT OR IGNORE INTO pending_telegram_deletes (channel_id, message_id, reason, created_at)
                     VALUES (?1, ?2, 'blob', ?3)",
                    params![channel_id, message_id, now],
                )?
            };
            orphan_blob_ids.push(blob_id);
        }
    }
    Ok((orphan_blob_ids, queued_telegram_deletes))
}

pub(super) fn execute_purge_tx(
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
