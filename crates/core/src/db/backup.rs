//! Folder komputer yang dicadangkan otomatis ke vault. Hanya lokal: catatan ini
//! tidak ikut cadangan indeks maupun sync.

use std::collections::HashMap;

use uuid::Uuid;

use crate::transfer::{ensure_folder_id, new_upload_job, upload_item};

use super::staged::{keep_old_version, trim_versions};
use super::*;

/// Riwayat unggahan selesai yang disimpan; panel Transfer hanya menampilkan 100.
const KEPT_COMPLETED_UPLOADS: i64 = 500;

/// `modified_ns` untuk file yang harus diunggah bila ditemukan lagi.
const FORGOTTEN: i64 = -1;

pub(super) const BACKUP_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS backup_folders (
    id           TEXT PRIMARY KEY,
    path         TEXT NOT NULL UNIQUE,
    node_id      TEXT,
    last_scan_at INTEGER,
    missing      INTEGER NOT NULL DEFAULT 0,
    skipped      INTEGER NOT NULL DEFAULT 0
);
-- `size` dan `modified_ns` milik isi yang terakhir ditangani. `job_id` kosong (NULL)
-- bila sudah selesai, '' bila menunggu giliran, selain itu ID unggahannya.
CREATE TABLE IF NOT EXISTS backup_files (
    path        TEXT PRIMARY KEY,
    folder_id   TEXT NOT NULL REFERENCES backup_folders(id) ON DELETE CASCADE,
    node_id     TEXT,
    size        INTEGER NOT NULL,
    modified_ns INTEGER NOT NULL,
    job_id      TEXT
);
CREATE INDEX IF NOT EXISTS idx_backup_files_folder ON backup_files(folder_id);
CREATE INDEX IF NOT EXISTS idx_backup_files_node ON backup_files(node_id);
CREATE INDEX IF NOT EXISTS idx_backup_files_job ON backup_files(job_id) WHERE job_id IS NOT NULL;";

/// Satu folder komputer yang dicadangkan, beserta keadaannya.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFolder {
    pub id: String,
    pub path: String,
    pub last_scan_at: Option<i64>,
    /// Foldernya tidak ditemukan, misalnya karena diska USB dicabut.
    pub missing: bool,
    /// File atau folder yang tidak bisa dibaca pada pemeriksaan terakhir.
    pub skipped: usize,
    /// File yang sudah ada di vault.
    pub files: usize,
    /// File yang menunggu atau sedang diunggah.
    pub waiting: usize,
    pub failed: usize,
    pub paused: usize,
}

/// Ukuran dan waktu ubah file di komputer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: String,
    pub size: u64,
    pub modified_ns: i64,
}

/// Yang diketahui tentang satu file dari pemeriksaan sebelumnya.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownFile {
    pub size: u64,
    pub modified_ns: i64,
    /// Sudah punya unggahan yang belum berhasil.
    pub has_job: bool,
    /// Isinya sudah di vault, atau pengguna membatalkan unggahannya.
    pub settled: bool,
}

/// File lokal yang isinya sudah di Telegram dan tinggal dicatat.
pub struct UploadedFile<'a> {
    pub parent_id: Option<&'a str>,
    pub name: &'a str,
    pub size: u64,
    pub mime_type: Option<&'a str>,
    pub blake3_hash: &'a [u8; 32],
    pub modified_ns: Option<i64>,
    /// Unggahan asalnya; menentukan apakah file ini bagian dari cadangan folder.
    pub job_id: Option<&'a str>,
}

impl VaultDb {
    pub fn add_backup_folder(&self, path: &str) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO backup_folders (id, path) VALUES (?1, ?2)",
            params![Uuid::now_v7().to_string(), path],
        )?;
        Ok(())
    }

    /// Berhenti mencadangkan folder ini. File di vault tetap ada. Mengembalikan
    /// unggahannya yang belum selesai.
    pub fn remove_backup_folder(&self, folder_id: &str) -> Result<Vec<String>, DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let jobs = tx
            .prepare("SELECT job_id FROM backup_files WHERE folder_id = ?1 AND job_id != ''")?
            .query_map([folder_id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        tx.execute("DELETE FROM backup_folders WHERE id = ?1", [folder_id])?;
        tx.commit()?;
        Ok(jobs)
    }

    pub fn list_backup_folders(&self) -> Result<Vec<BackupFolder>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.path, f.last_scan_at, f.missing, f.skipped,
                    COUNT(b.node_id),
                    COUNT(b.job_id) FILTER (WHERE j.status IS NOT 'failed'),
                    COUNT(*) FILTER (WHERE j.status = 'failed'),
                    COUNT(*) FILTER (WHERE j.status = 'paused')
             FROM backup_folders f
             LEFT JOIN backup_files b ON b.folder_id = f.id
             LEFT JOIN transfer_jobs j ON j.id = b.job_id
             GROUP BY f.id ORDER BY f.id",
        )?;
        let rows = stmt.query_map([], |row| {
            let count = |idx| -> rusqlite::Result<usize> {
                Ok(usize::try_from(row.get::<_, i64>(idx)?).unwrap_or_default())
            };
            Ok(BackupFolder {
                id: row.get(0)?,
                path: row.get(1)?,
                last_scan_at: row.get(2)?,
                missing: row.get(3)?,
                skipped: count(4)?,
                files: count(5)?,
                waiting: count(6)?,
                failed: count(7)?,
                paused: count(8)?,
            })
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    pub fn known_backup_files(
        &self,
        folder_id: &str,
    ) -> Result<HashMap<String, KnownFile>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT path, size, modified_ns, job_id FROM backup_files WHERE folder_id = ?1",
        )?;
        let rows = stmt.query_map([folder_id], |row| {
            let job: Option<String> = row.get(3)?;
            Ok((
                row.get(0)?,
                KnownFile {
                    size: row.get::<_, i64>(1)? as u64,
                    modified_ns: row.get(2)?,
                    has_job: job.as_ref().is_some_and(|id| !id.is_empty()),
                    settled: job.is_none(),
                },
            ))
        })?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    /// Menandai file baru atau berubah supaya diunggah. File yang unggahannya masih
    /// berjalan atau dijeda dilewati; yang gagal dicoba lagi.
    pub fn mark_backup_files(&self, folder_id: &str, files: &[LocalFile]) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for file in files {
            tx.prepare_cached(
                "DELETE FROM transfer_jobs WHERE status IN ('failed', 'completed', 'cancelled')
                   AND id = (SELECT job_id FROM backup_files WHERE path = ?1)",
            )?
            .execute([&file.path])?;
            tx.prepare_cached(
                "INSERT INTO backup_files (path, folder_id, size, modified_ns, job_id)
                 VALUES (?1, ?2, ?3, ?4, '')
                 ON CONFLICT(path) DO UPDATE SET
                     size = excluded.size, modified_ns = excluded.modified_ns, job_id = ''
                 WHERE NOT EXISTS (SELECT 1 FROM transfer_jobs j WHERE j.id = backup_files.job_id)",
            )?
            .execute(params![
                file.path,
                folder_id,
                to_i64(file.size, "backup_files.size")?,
                file.modified_ns
            ])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Mencatat pemeriksaan yang selesai. `gone` adalah file belum terunggah yang
    /// sudah tidak ada di komputer.
    pub fn finish_backup_scan(
        &self,
        folder_id: &str,
        gone: &[String],
        skipped: usize,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for path in gone {
            tx.execute(
                "DELETE FROM transfer_jobs WHERE status = 'failed'
                   AND id = (SELECT job_id FROM backup_files WHERE path = ?1)",
                [path],
            )?;
            tx.execute(
                "UPDATE backup_files SET job_id = NULL, modified_ns = ?2
                 WHERE path = ?1
                   AND NOT EXISTS (SELECT 1 FROM transfer_jobs j WHERE j.id = backup_files.job_id)",
                params![path, FORGOTTEN],
            )?;
        }
        tx.execute(
            "UPDATE backup_folders SET last_scan_at = ?2, missing = 0, skipped = ?3 WHERE id = ?1",
            params![folder_id, now, to_i64(skipped as u64, "backup skipped")?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_backup_folder_missing(&self, folder_id: &str) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE backup_folders SET missing = 1 WHERE id = ?1",
            [folder_id],
        )?;
        Ok(())
    }

    /// Mengantrekan paling banyak `limit` file yang menunggu, ke
    /// `Backup/<device>/<nama folder>` di vault. Selama masih ada unggahan cadangan
    /// yang belum selesai atau dijeda, tidak ada yang ditambahkan.
    pub fn queue_backup_uploads(
        &self,
        device: &str,
        limit: usize,
        now: i64,
    ) -> Result<usize, DbError> {
        let unfinished = self
            .conn
            .prepare_cached(
                "SELECT 1 FROM transfer_jobs j INNER JOIN backup_files b ON b.job_id = j.id
                 WHERE j.status IN ('queued', 'running', 'waiting_flood', 'paused')",
            )?
            .exists([])?;
        if unfinished {
            return Ok(0);
        }
        let waiting = self
            .conn
            .prepare_cached(
                "SELECT b.path, f.id, f.path FROM backup_files b
                 INNER JOIN backup_folders f ON f.id = b.folder_id
                 WHERE b.job_id = '' AND f.missing = 0 ORDER BY b.rowid LIMIT ?1",
            )?
            .query_map([to_i64(limit as u64, "backup limit")?], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<(String, String, String)>, _>>()?;
        if waiting.is_empty() {
            return Ok(0);
        }

        let mut folders = HashMap::<std::path::PathBuf, String>::new();
        let mut jobs = Vec::with_capacity(waiting.len());
        for (path, folder_id, root) in &waiting {
            let (path, root) = (Path::new(path), Path::new(root));
            let dir = path.parent().unwrap_or(root);
            let parent = match folders.get(dir) {
                Some(id) => id.clone(),
                None => {
                    let mut id = self.backup_target_folder(folder_id, root, device, now)?;
                    for part in dir.strip_prefix(root).unwrap_or(Path::new("")) {
                        id = ensure_folder_id(self, Some(&id), &part.to_string_lossy(), now)?;
                    }
                    folders.insert(dir.to_owned(), id.clone());
                    id
                }
            };
            jobs.push(new_upload_job(&upload_item(path, Some(&parent)), now));
        }

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        for job in &jobs {
            self.insert_transfer_job(job)?;
            tx.execute(
                "UPDATE backup_files SET job_id = ?2 WHERE path = ?1",
                [&job.local_path, &job.id],
            )?;
        }
        tx.execute(
            "DELETE FROM transfer_jobs WHERE status = 'completed' AND direction = 'upload'
               AND id NOT IN (SELECT id FROM transfer_jobs
                              WHERE status = 'completed' AND direction = 'upload'
                              ORDER BY updated_at DESC, id DESC LIMIT ?1)",
            [KEPT_COMPLETED_UPLOADS],
        )?;
        tx.commit()?;
        Ok(jobs.len())
    }

    /// Folder vault untuk `root`. Folder yang sudah dipindah atau diganti namanya
    /// tetap dipakai; yang sudah dihapus dibuat lagi.
    fn backup_target_folder(
        &self,
        folder_id: &str,
        root: &Path,
        device: &str,
        now: i64,
    ) -> Result<String, DbError> {
        let saved: Option<String> = self.conn.query_row(
            "SELECT node_id FROM backup_folders WHERE id = ?1",
            [folder_id],
            |row| row.get(0),
        )?;
        if let Some(id) = saved
            && self.get_node(&id)?.is_some()
        {
            return Ok(id);
        }
        let top = ensure_folder_id(self, None, "Backup", now)?;
        let parent = ensure_folder_id(self, Some(&top), device, now)?;
        let name = match root.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            // Seluruh diska, misalnya `D:\`.
            None => {
                let letters = root.to_string_lossy();
                let letters = letters.trim_matches(|c| matches!(c, ':' | '\\' | '/'));
                if letters.is_empty() { "Root" } else { letters }.to_owned()
            }
        };
        // Dua folder bernama sama dari tempat berbeda tidak boleh bercampur.
        let existing = self.find_child_by_name(Some(&parent), &name)?;
        let free = existing.filter(|node| node.kind == NodeKind::Folder);
        let id = match free {
            Some(node)
                if !self.exists("SELECT 1 FROM backup_folders WHERE node_id = ?1", &node.id)? =>
            {
                node.id
            }
            _ => self.create_folder(Some(&parent), &name, now)?.id,
        };
        self.conn.execute(
            "UPDATE backup_folders SET node_id = ?2 WHERE id = ?1",
            [folder_id, &id],
        )?;
        Ok(id)
    }

    /// Pengguna membatalkan unggahannya: file ini dilewati sampai berubah lagi.
    pub fn skip_backup_upload(&self, job_id: &str) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE backup_files SET job_id = NULL WHERE job_id = ?1",
            [job_id],
        )?;
        Ok(())
    }

    /// Mencatat file lokal yang isinya sudah di Telegram. File cadangan folder menimpa
    /// file yang sama di vault dan isi lamanya menjadi versi; unggahan lain selalu
    /// menjadi file baru.
    pub fn store_upload(
        &self,
        file: &UploadedFile<'_>,
        content: StagedContent<'_>,
        now: i64,
    ) -> Result<NodeRecord, DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let target = self.backup_target(file)?;
        let modified_at = file
            .modified_ns
            .map_or(now, |ns| ns.div_euclid(1_000_000_000));
        let same = target
            .as_ref()
            .is_some_and(|node| node.blake3_hash.as_ref() == Some(file.blake3_hash));
        let id = match &target {
            Some(node) => node.id.clone(),
            None => {
                let (parent, name, mime) = (file.parent_id, file.name, file.mime_type);
                self.insert_file(parent, name, file.size, mime, file.blake3_hash, now)?
                    .id
            }
        };
        if let (Some(node), false) = (&target, same) {
            keep_old_version(&tx, &id, node.modified_at, now)?;
            // File kosong tidak disimpan sebagai versi, jadi isinya masih di sini.
            tx.execute("DELETE FROM file_extents WHERE node_id = ?1", [&id])?;
            tx.execute("DELETE FROM thumbnails WHERE node_id = ?1", [&id])?;
            tx.execute(
                "UPDATE nodes SET size_bytes = ?2, mime_type = ?3, blake3_hash = ?4 WHERE id = ?1",
                params![
                    id,
                    to_i64(file.size, "nodes.size_bytes")?,
                    file.mime_type,
                    file.blake3_hash.as_slice()
                ],
            )?;
        }
        if !same {
            match content {
                StagedContent::Segments => {}
                StagedContent::Extents(extents) => insert_extent_rows(&tx, &id, extents)?,
                StagedContent::SameAs(source_id) => {
                    let copied = tx.execute(
                        "INSERT INTO file_extents (node_id, extent_index, blob_id, blob_offset, length)
                         SELECT ?1, extent_index, blob_id, blob_offset, length
                         FROM file_extents WHERE node_id = ?2",
                        [&id, source_id],
                    )?;
                    if copied == 0 && file.size > 0 {
                        return Err(DbError::NodeNotFound(source_id.to_owned()));
                    }
                }
            }
        }
        tx.execute(
            "UPDATE nodes SET modified_at = ?2 WHERE id = ?1",
            params![id, modified_at],
        )?;
        if target.is_some() {
            trim_versions(&tx, &id, now)?;
        }
        if let Some(job_id) = file.job_id {
            tx.execute(
                "UPDATE backup_files SET node_id = ?2, size = ?3, modified_ns = ?4, job_id = NULL
                 WHERE job_id = ?1",
                params![
                    job_id,
                    id,
                    to_i64(file.size, "backup_files.size")?,
                    file.modified_ns.unwrap_or_default()
                ],
            )?;
        }
        let node = self
            .get_node(&id)?
            .ok_or_else(|| DbError::NodeNotFound(id.clone()))?;
        tx.commit()?;
        Ok(node)
    }

    /// File vault yang ditimpa oleh `file`, bila `file` berasal dari cadangan folder:
    /// hasil cadangan sebelumnya, atau file bernama sama di folder tujuannya.
    fn backup_target(&self, file: &UploadedFile<'_>) -> Result<Option<NodeRecord>, DbError> {
        let Some(job_id) = file.job_id else {
            return Ok(None);
        };
        let saved: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT node_id FROM backup_files WHERE job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(saved) = saved else {
            return Ok(None);
        };
        let mut target = match saved {
            Some(id) => self.get_node(&id)?,
            None => None,
        };
        if target.is_none() {
            // Folder tujuannya bisa sudah dihapus selagi file ini diunggah.
            if let Some(parent) = file.parent_id
                && self.get_node(parent)?.is_none()
            {
                return Err(DbError::NodeNotFound(parent.to_owned()));
            }
            target = self
                .find_child_by_name(file.parent_id, file.name)?
                .filter(|node| node.kind == NodeKind::File);
            // Milik file komputer lain, misalnya `a.txt` dan `A.txt` di Linux.
            if let Some(node) = &target
                && self.exists("SELECT 1 FROM backup_files WHERE node_id = ?1", &node.id)?
            {
                target = None;
            }
        }
        if let Some(node) = &target
            && self.is_staged(&node.id)?
        {
            return Err(DbError::FileBusy(node.name.clone()));
        }
        Ok(target)
    }
}
