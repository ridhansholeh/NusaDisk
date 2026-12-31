//! Antrean transfer dan daftar bot.

use rusqlite::Row;

use super::*;

impl VaultDb {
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
    /// Cadangan folder berjalan setelah unggahan yang dimulai pengguna.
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
             id IN (SELECT job_id FROM backup_files WHERE job_id IS NOT NULL) ASC,
             id ASC
             LIMIT ?1",
        )?;
        let limit_i64 = i64::try_from(limit).unwrap_or(100);
        let rows = stmt.query_map(params![limit_i64], row_to_transfer_job)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// `true` bila unduhan yang belum selesai akan menulis ke `local_path`.
    pub fn is_download_target(&self, local_path: &str) -> Result<bool, DbError> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM transfer_jobs
                 WHERE direction = 'download' AND local_path = ?1 COLLATE NOCASE
                   AND status NOT IN ('completed', 'cancelled')",
            )?
            .exists(params![local_path])?)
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
