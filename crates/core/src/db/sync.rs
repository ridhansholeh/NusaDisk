//! Keadaan bersama untuk sync beberapa perangkat.
//!
//! `sync_nodes` adalah hasil menerapkan catatan channel menurut nomor pesan, jadi
//! isinya sama di semua perangkat. `nodes` adalah keadaan itu ditambah perubahan
//! lokal yang belum terkirim. Node yang punya perubahan lokal tidak ditimpa saat
//! catatan baru masuk; keadaan yang menjadi acuannya disimpan di `sync_base`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use uuid::Uuid;

use crate::sync::{Change, FileContent, NodeState, SyncExtent, SyncLog, SyncThumb};
use crate::vault::META_WRAPPED_ROOT_KEY;

use super::nodes::row_to_blob;
use super::*;

const META_ENABLED: &str = "sync_enabled";
/// Checkpoint pertama belum tentu sampai di channel.
const META_ACTIVATING: &str = "sync_activating";
const META_CURSOR: &str = "sync_cursor";
const META_OUTBOX: &str = "sync_outbox";
const META_KEY_CHANGED: &str = "sync_key_changed";
const META_UNSEEDED: &str = "sync_unseeded";
/// Nomor pesan terakhir yang tercakup checkpoint terbaru di channel.
const META_CHECKPOINT: &str = "sync_checkpoint_upto";
/// Waktu cadangan format lama terakhir dari perangkat tanpa sync.
const META_OLD_DEVICE: &str = "sync_old_device";

const MAX_LOG_CHANGES: usize = 2000;
const MAX_LOG_THUMB_BYTES: usize = 8 * 1024 * 1024;
const KEPT_OPS: i64 = 2000;

pub(super) const SYNC_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS sync_nodes (
    id TEXT PRIMARY KEY, parent_id TEXT, name TEXT NOT NULL, kind TEXT NOT NULL,
    created_at INTEGER NOT NULL, modified_at INTEGER NOT NULL, deleted_at INTEGER,
    version_of TEXT, content TEXT
);
-- Tanpa indeks nama, folder berisi ribuan file diperiksa satu per satu untuk tiap file.
CREATE INDEX IF NOT EXISTS idx_sync_nodes_name ON sync_nodes(parent_id, name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_nodes_name ON nodes(parent_id, name COLLATE NOCASE);
-- `state` kosong: node belum ada (atau sudah dihapus) pada acuannya.
CREATE TABLE IF NOT EXISTS sync_base (id TEXT PRIMARY KEY, state TEXT);
CREATE TABLE IF NOT EXISTS sync_dirty (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS sync_thumbs (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS sync_ops (op_id TEXT PRIMARY KEY, message_id INTEGER NOT NULL);
-- `since`: waktu pesan catatan penghapusnya. NULL belum dikirim, 0 sedang dikirim.
CREATE TABLE IF NOT EXISTS sync_blob_trash (
    channel_id INTEGER NOT NULL, message_id INTEGER NOT NULL, since INTEGER,
    PRIMARY KEY (channel_id, message_id)
);";

/// Tabel yang perubahannya ditandai, beserta kolom ID node dan tabel tandanya.
const WATCHED: [(&str, &str, &str); 4] = [
    ("nodes", "id", "sync_dirty"),
    ("file_extents", "node_id", "sync_dirty"),
    ("file_versions", "node_id", "sync_dirty"),
    ("thumbnails", "node_id", "sync_thumbs"),
];

type Touched = BTreeMap<String, Option<NodeState>>;

/// Yang berubah di tabel aplikasi setelah catatan diterapkan.
#[derive(Debug, Default)]
pub struct SyncApplied {
    pub changed: bool,
    pub orphan_blob_ids: Vec<[u8; BLOB_ID_LEN]>,
}

impl SyncApplied {
    pub fn merge(&mut self, other: Self) {
        self.changed |= other.changed;
        self.orphan_blob_ids.extend(other.orphan_blob_ids);
    }
}

impl VaultDb {
    /// Koneksi untuk menerapkan catatan. Foreign key mati karena baris node diganti
    /// utuh; tanpa itu `ON DELETE CASCADE` ikut menghapus file yang sedang ditulis.
    pub fn open_for_sync(path: &Path) -> Result<Self, DbError> {
        let db = Self::open(path)?;
        db.conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        Ok(db)
    }

    /// Memberi akhiran pada nama kembar buatan versi lama; yang tertua tetap.
    /// Folder berisi nama kembar tidak bisa dihapus.
    pub(super) fn rename_twins(&self) -> Result<(), DbError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let twins = tx
            .prepare(
                "SELECT n.id FROM nodes n WHERE n.deleted_at IS NULL AND EXISTS (
                     SELECT 1 FROM nodes o
                     WHERE o.parent_id IS n.parent_id AND o.name = n.name COLLATE NOCASE
                       AND o.deleted_at IS NULL AND o.id < n.id)",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<BTreeSet<String>, _>>()?;
        repair_tree(&tx, "nodes", &twins, &BTreeMap::new(), &mut |_| Ok(()))?;
        tx.commit()?;
        Ok(())
    }

    pub fn sync_enabled(&self) -> Result<bool, DbError> {
        is_enabled(&self.conn)
    }

    /// Nomor pesan terakhir yang sudah diterapkan.
    pub fn sync_cursor(&self) -> Result<i64, DbError> {
        self.meta_i64(META_CURSOR)
    }

    pub fn set_sync_cursor(&self, message_id: i64) -> Result<(), DbError> {
        self.set_meta(META_CURSOR, &message_id.to_le_bytes())
    }

    pub fn sync_checkpoint(&self) -> Result<i64, DbError> {
        self.meta_i64(META_CHECKPOINT)
    }

    pub fn set_sync_checkpoint(&self, upto: i64) -> Result<(), DbError> {
        let upto = upto.max(self.sync_checkpoint()?);
        self.set_meta(META_CHECKPOINT, &upto.to_le_bytes())
    }

    /// Perangkat versi lama masih mengunggah cadangan dalam sepekan terakhir.
    pub fn sync_old_device_seen(&self, now: i64) -> Result<bool, DbError> {
        const RECENT_SECS: i64 = 7 * 24 * 60 * 60;
        Ok(self.meta_i64(META_OLD_DEVICE)? > now - RECENT_SECS)
    }

    pub fn mark_old_device_seen(&self, date: i64) -> Result<(), DbError> {
        self.set_meta(META_OLD_DEVICE, &date.to_le_bytes())
    }

    /// Pesan catatan bernomor lebih besar dari `after` sampai `upto`.
    pub fn sync_log_messages(&self, after: i64, upto: i64) -> Result<Vec<i64>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT message_id FROM sync_ops WHERE message_id > ?1 AND message_id <= ?2",
        )?;
        let rows = stmt.query_map([after, upto], |row| row.get(0))?;
        rows.collect::<Result<_, _>>().map_err(Into::into)
    }

    fn meta_i64(&self, key: &str) -> Result<i64, DbError> {
        let raw = self.get_meta(key)?.and_then(|raw| raw.try_into().ok());
        Ok(raw.map(i64::from_le_bytes).unwrap_or_default())
    }

    /// Jumlah catatan sejak checkpoint terakhir.
    pub fn sync_logs_since_checkpoint(&self) -> Result<i64, DbError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM sync_ops WHERE message_id > ?1",
            [self.sync_checkpoint()?],
            |row| row.get(0),
        )?)
    }

    /// Passphrase baru harus sampai ke perangkat lain.
    pub fn mark_passphrase_changed(&self) -> Result<(), DbError> {
        if self.sync_enabled()? {
            self.set_meta(META_KEY_CHANGED, &[1])?;
        }
        Ok(())
    }

    /// Mengaktifkan sync di perangkat pertama: isi vault ini menjadi keadaan bersama.
    pub fn enable_sync(&mut self) -> Result<(), DbError> {
        let tx = self.write_tx()?;
        // Belum ada catatan apa pun sebelum pesan terbaru yang dikenal vault ini.
        let cursor: i64 = tx.query_row(
            "SELECT COALESCE(MAX(message_id), 0) FROM blobs",
            [],
            |row| row.get(0),
        )?;
        self.set_sync_cursor(cursor)?;
        self.set_sync_checkpoint(cursor)?;
        seed(&tx)?;
        self.set_meta(META_ENABLED, &[1])?;
        self.set_meta(META_ACTIVATING, &[1])?;
        tx.commit()?;
        Ok(())
    }

    pub fn sync_activating(&self) -> Result<bool, DbError> {
        Ok(self.get_meta(META_ACTIVATING)?.is_some())
    }

    /// Checkpoint pertama sudah ada di channel.
    pub fn finish_sync_activation(&self) -> Result<(), DbError> {
        self.delete_meta(META_ACTIVATING)
    }

    /// Mematikan sync tanpa mengubah isi vault.
    pub fn disable_sync(&mut self) -> Result<(), DbError> {
        let tx = self.write_tx()?;
        drop_triggers(&tx)?;
        tx.execute_batch(
            "DELETE FROM sync_nodes; DELETE FROM sync_base; DELETE FROM sync_dirty;
             DELETE FROM sync_thumbs; DELETE FROM sync_ops; DELETE FROM sync_blob_trash;
             DELETE FROM vault_meta WHERE key GLOB 'sync_*';",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Melengkapi database yang baru dipulihkan dari checkpoint.
    pub fn finish_sync_restore(&mut self) -> Result<(), DbError> {
        if self.get_meta(META_UNSEEDED)?.is_none() {
            return Ok(());
        }
        let tx = self.write_tx()?;
        seed(&tx)?;
        self.delete_meta(META_UNSEEDED)?;
        tx.commit()?;
        Ok(())
    }

    /// Mengubah salinan database menjadi isi checkpoint: hanya keadaan bersama, tanpa
    /// perubahan lokal yang belum terkirim.
    pub fn reduce_to_shared_state(&self) -> Result<(), DbError> {
        self.conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        let tx = self.write_tx()?;
        drop_triggers(&tx)?;
        tx.execute_batch(
            "DELETE FROM thumbnails WHERE node_id IN (
                 SELECT id FROM sync_dirty UNION SELECT id FROM sync_base);
             DELETE FROM bot_workers; DELETE FROM transfer_jobs;
             DELETE FROM backup_files; DELETE FROM backup_folders;
             DELETE FROM staged_segments; DELETE FROM staged_files;
             DELETE FROM file_versions; DELETE FROM file_extents;
             DELETE FROM nodes; DELETE FROM blobs;
             DELETE FROM pending_telegram_deletes;",
        )?;
        for id in shared_ids(&tx)? {
            if let Some(state) = shared_state(&tx, &id)? {
                insert_local(&tx, &state)?;
            }
        }
        tx.execute_batch(
            "DELETE FROM thumbnails WHERE node_id NOT IN (SELECT id FROM nodes);
             DELETE FROM sync_nodes; DELETE FROM sync_base; DELETE FROM sync_dirty;
             DELETE FROM sync_thumbs;
             DELETE FROM sync_blob_trash WHERE COALESCE(since, 0) = 0;",
        )?;
        for key in [
            META_OUTBOX,
            META_KEY_CHANGED,
            META_OLD_DEVICE,
            META_ACTIVATING,
        ] {
            self.delete_meta(key)?;
        }
        self.set_meta(META_UNSEEDED, &[1])?;
        tx.commit()?;
        self.conn.execute_batch("VACUUM;")?;
        Ok(())
    }

    /// Catatan berikutnya yang harus dikirim. Hasilnya disimpan dulu, sehingga
    /// pengiriman yang terputus diulang dengan `op_id` yang sama.
    pub fn next_sync_log(&mut self, now: i64) -> Result<Option<SyncLog>, DbError> {
        if let Some(raw) = self.get_meta(META_OUTBOX)? {
            return from_json(&raw).map(Some);
        }
        let tx = self.write_tx()?;
        let mut trashed = Vec::new();
        let mut others = Vec::new();
        for id in string_column(&tx, "SELECT id FROM sync_dirty")? {
            if !is_complete(&tx, &id)? {
                continue;
            }
            let base = acting_base(&tx, &id)?;
            let local = local_state(&tx, &id)?;
            if local == base {
                tx.execute("DELETE FROM sync_dirty WHERE id = ?1", [&id])?;
                continue;
            }
            let depth = depth_of(&tx, local.as_ref())?;
            let change = Change::between(id, base.as_ref(), local);
            // Isi folder masuk Sampah sebelum foldernya; selain itu induk lebih dulu.
            if change.is_removal() {
                trashed.push((Reverse(depth), change));
            } else {
                others.push((depth, change));
            }
        }
        trashed.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
        others.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
        let mut changes: Vec<Change> = trashed.into_iter().map(|(_, change)| change).collect();
        changes.extend(others.into_iter().map(|(_, change)| change));
        let more = changes.len() > MAX_LOG_CHANGES;
        changes.truncate(MAX_LOG_CHANGES);

        let thumbs = take_thumbs(&tx, &changes)?;
        let wrapped_root_key = match self.get_meta(META_KEY_CHANGED)? {
            Some(_) => self
                .get_meta(META_WRAPPED_ROOT_KEY)?
                .and_then(|raw| String::from_utf8(raw).ok()),
            None => None,
        };
        let empty = changes.is_empty() && thumbs.is_empty() && wrapped_root_key.is_none();
        if !more {
            // Tanpa catatan yang dikirim, blob-nya memang tidak pernah dikenal
            // perangkat lain.
            tx.execute(
                "UPDATE sync_blob_trash SET since = ?1 WHERE since IS NULL",
                [if empty { now } else { 0 }],
            )?;
        }
        if empty {
            tx.commit()?;
            return Ok(None);
        }
        let log = SyncLog {
            op_id: Uuid::now_v7().to_string(),
            changes,
            thumbs,
            wrapped_root_key,
        };
        self.set_meta(META_OUTBOX, to_json(&log)?.as_bytes())?;
        self.delete_meta(META_KEY_CHANGED)?;
        tx.commit()?;
        Ok(Some(log))
    }

    /// Menerapkan satu catatan dari channel. `date` adalah waktu pesannya.
    pub fn apply_sync_log(
        &mut self,
        log: &SyncLog,
        message_id: i64,
        date: i64,
    ) -> Result<SyncApplied, DbError> {
        let tx = self.write_tx()?;
        let mut applied = SyncApplied::default();
        let new = tx.execute(
            "INSERT OR IGNORE INTO sync_ops (op_id, message_id) VALUES (?1, ?2)",
            params![log.op_id, message_id],
        )? > 0;
        if new {
            let mine = self.outbox()?.is_some_and(|sent| sent.op_id == log.op_id);
            let mut touched = Touched::new();
            merge_changes(&tx, log, date, &mut touched)?;
            if mine {
                self.delete_meta(META_OUTBOX)?;
                tx.execute(
                    "UPDATE sync_blob_trash SET since = ?1 WHERE since = 0",
                    [date],
                )?;
            }
            applied = settle(&tx, touched, mine.then_some(log), date)?;
            if !mine {
                applied.changed |= store_thumbs(&tx, &log.thumbs)?;
                if let Some(key) = &log.wrapped_root_key
                    && self.get_meta(META_KEY_CHANGED)?.is_none()
                {
                    self.set_meta(META_WRAPPED_ROOT_KEY, key.as_bytes())?;
                }
            }
            tx.execute(
                "DELETE FROM sync_ops WHERE op_id IN (
                     SELECT op_id FROM sync_ops ORDER BY message_id DESC LIMIT -1 OFFSET ?1)",
                [KEPT_OPS],
            )?;
        }
        self.set_sync_cursor(message_id)?;
        tx.commit()?;
        Ok(applied)
    }

    fn outbox(&self) -> Result<Option<SyncLog>, DbError> {
        self.get_meta(META_OUTBOX)?
            .map(|raw| from_json(&raw))
            .transpose()
    }

    /// Node yang perubahannya ditahan (sedang ditulis lewat drive) dan sekarang sudah
    /// bebas mengikuti keadaan bersama.
    pub fn settle_held_nodes(&mut self, now: i64) -> Result<SyncApplied, DbError> {
        let tx = self.write_tx()?;
        let held = string_column(&tx, "SELECT id FROM sync_base")?;
        if held.is_empty() {
            return Ok(SyncApplied::default());
        }
        let touched = held.into_iter().map(|id| (id, None)).collect();
        let applied = settle(&tx, touched, None, now)?;
        tx.commit()?;
        Ok(applied)
    }

    /// Mengganti keadaan bersama dengan isi checkpoint, untuk perangkat yang
    /// tertinggal. Perubahan lokal yang belum terkirim tetap ada.
    pub fn reset_from_checkpoint(
        &mut self,
        checkpoint: &VaultDb,
        now: i64,
    ) -> Result<SyncApplied, DbError> {
        let incoming = checkpoint.all_states()?;
        let tx = self.write_tx()?;
        let mut touched = Touched::new();
        for id in shared_ids(&tx)? {
            if !incoming.contains_key(&id) {
                touch(&tx, &mut touched, &id)?;
                tx.execute("DELETE FROM sync_nodes WHERE id = ?1", [&id])?;
            }
        }
        for (id, state) in &incoming {
            let current = shared_state(&tx, id)?;
            if current.as_ref() != Some(state) {
                put_shared(&tx, state)?;
                touched.insert(id.clone(), current);
            }
        }
        self.copy_sync_bookkeeping(checkpoint)?;
        // Catatan sendiri bisa sudah diterapkan sebelum checkpoint itu dibuat.
        let delivered = match self.outbox()? {
            Some(log)
                if tx
                    .prepare("SELECT 1 FROM sync_ops WHERE op_id = ?1")?
                    .exists([&log.op_id])? =>
            {
                self.delete_meta(META_OUTBOX)?;
                tx.execute(
                    "UPDATE sync_blob_trash SET since = ?1 WHERE since = 0",
                    [now],
                )?;
                Some(log)
            }
            _ => None,
        };
        let mut applied = settle(&tx, touched, delivered.as_ref(), now)?;
        applied.changed |= copy_thumbs(&tx, checkpoint)?;
        if self.get_meta(META_KEY_CHANGED)?.is_none()
            && let Some(key) = checkpoint.get_meta(META_WRAPPED_ROOT_KEY)?
        {
            self.set_meta(META_WRAPPED_ROOT_KEY, &key)?;
        }
        tx.commit()?;
        Ok(applied)
    }

    /// Pesan blob yang hanya dikenal perangkat ini, menurut isi checkpoint.
    pub fn blobs_missing_from(&self, checkpoint: &VaultDb) -> Result<Vec<i64>, DbError> {
        let shared = checkpoint.all_states()?;
        let mut messages = BTreeSet::new();
        for (id, state) in self.all_states()? {
            if shared.get(&id).map(NodeState::hash) != Some(state.hash()) {
                messages.extend(state.message_ids());
            }
        }
        Ok(messages.into_iter().collect())
    }

    /// Bergabung ke vault yang sync-nya sudah aktif. Isi channel menjadi dasar; item
    /// yang hanya ada di sini ditambahkan, dan isi yang berbeda disimpan di Sampah.
    /// `lost` adalah pesan blob yang sudah tidak ada di Telegram. Mengembalikan jumlah
    /// file yang datanya sudah hilang sehingga tidak bisa ditambahkan.
    pub fn join_sync(
        &mut self,
        checkpoint: &VaultDb,
        lost: &HashSet<i64>,
        now: i64,
    ) -> Result<usize, DbError> {
        let shared = checkpoint.all_states()?;
        let tx = self.write_tx()?;
        drop_triggers(&tx)?;
        tx.execute_batch(
            "DELETE FROM sync_nodes; DELETE FROM sync_base; DELETE FROM sync_dirty;
             DELETE FROM sync_thumbs; DELETE FROM sync_ops;",
        )?;
        create_triggers(&tx)?;
        for state in shared.values() {
            put_shared(&tx, state)?;
        }
        self.copy_sync_bookkeeping(checkpoint)?;
        // Blob yang sudah dihapus di sini bisa masih dipakai perangkat lain.
        tx.execute(
            "INSERT OR IGNORE INTO sync_blob_trash (channel_id, message_id, since)
             SELECT channel_id, message_id, ?1 FROM pending_telegram_deletes WHERE reason = 'blob'",
            [now],
        )?;
        tx.execute(
            "DELETE FROM pending_telegram_deletes WHERE reason = 'blob'",
            [],
        )?;
        self.set_meta(META_ENABLED, &[1])?;

        let mut unavailable = 0;
        let mut touched: Touched = shared.keys().map(|id| (id.clone(), None)).collect();
        for (id, local) in self.all_states()? {
            let gone = local.message_ids().any(|message| lost.contains(&message));
            match shared.get(&id) {
                Some(other) => {
                    let replaced = other.hash() != local.hash() && local.size() > 0;
                    if replaced && gone {
                        unavailable += 1;
                    } else if replaced && !is_staged(&tx, &id)? {
                        let mut copy = local.clone();
                        copy.id = Uuid::now_v7().to_string();
                        copy.version_of = Some(id.clone());
                        copy.deleted_at = Some(next_trash_time(
                            &tx,
                            "nodes",
                            &copy.id,
                            &copy.parent_id,
                            &copy.name,
                            now,
                        )?);
                        insert_local(&tx, &copy)?;
                    }
                    touched.insert(id, Some(local));
                }
                None if gone => {
                    unavailable += 1;
                    touched.insert(id, Some(local));
                }
                None => {
                    tx.execute("INSERT OR IGNORE INTO sync_dirty (id) VALUES (?1)", [&id])?;
                    tx.execute("INSERT OR IGNORE INTO sync_thumbs (id) VALUES (?1)", [&id])?;
                }
            }
        }
        settle(&tx, touched, None, now)?;
        copy_thumbs(&tx, checkpoint)?;
        tx.commit()?;
        Ok(unavailable)
    }

    fn copy_sync_bookkeeping(&self, checkpoint: &VaultDb) -> Result<(), DbError> {
        let mut ops = checkpoint
            .conn
            .prepare("SELECT op_id, message_id FROM sync_ops")?;
        let mut rows = ops.query([])?;
        while let Some(row) = rows.next()? {
            self.conn.execute(
                "INSERT OR IGNORE INTO sync_ops (op_id, message_id) VALUES (?1, ?2)",
                params![row.get::<_, String>(0)?, row.get::<_, i64>(1)?],
            )?;
        }
        let mut trash = checkpoint
            .conn
            .prepare("SELECT channel_id, message_id, since FROM sync_blob_trash")?;
        let mut rows = trash.query([])?;
        while let Some(row) = rows.next()? {
            self.conn.execute(
                "INSERT OR IGNORE INTO sync_blob_trash (channel_id, message_id, since)
                 VALUES (?1, ?2, ?3)",
                [row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?],
            )?;
        }
        let cursor = checkpoint.sync_cursor()?;
        self.set_sync_cursor(cursor)?;
        self.set_sync_checkpoint(cursor)
    }

    /// Semua node yang isinya sudah lengkap di Telegram.
    pub(crate) fn all_states(&self) -> Result<BTreeMap<String, NodeState>, DbError> {
        let mut states = BTreeMap::new();
        for id in string_column(&self.conn, "SELECT id FROM nodes")? {
            if is_complete(&self.conn, &id)?
                && let Some(state) = local_state(&self.conn, &id)?
            {
                states.insert(id, state);
            }
        }
        Ok(states)
    }

    /// Ada blob yang mungkin sudah boleh dihapus menurut jam komputer ini.
    pub fn has_due_blobs(&self, cutoff: i64) -> Result<bool, DbError> {
        Ok(self
            .conn
            .prepare("SELECT 1 FROM sync_blob_trash WHERE since > 0 AND since <= ?1")?
            .exists([cutoff])?)
    }

    /// Mengantrekan penghapusan blob yang tidak dipakai sejak `cutoff` atau sebelumnya.
    /// Hanya boleh dipanggil saat semua catatan sudah diterapkan dan terkirim.
    pub fn release_due_blobs(&mut self, cutoff: i64, now: i64) -> Result<usize, DbError> {
        let tx = self.write_tx()?;
        let due: Vec<(i64, i64)> = tx
            .prepare(
                "SELECT channel_id, message_id FROM sync_blob_trash
                 WHERE since > 0 AND since <= ?1",
            )?
            .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if due.is_empty() {
            return Ok(0);
        }
        // Keadaan bersama ikut diperiksa: isi file yang sedang ditahan belum tentu ada
        // di tabel aplikasi.
        let mut used: HashSet<i64> = tx
            .prepare("SELECT message_id FROM blobs")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        for id in shared_ids(&tx)? {
            if let Some(state) = shared_state(&tx, &id)? {
                used.extend(state.message_ids());
            }
        }
        let mut released = 0;
        for (channel_id, message_id) in due {
            if !used.contains(&message_id) {
                released +=
                    self.enqueue_pending_telegram_deletes(channel_id, &[message_id], "blob", now)?;
            }
            tx.execute(
                "DELETE FROM sync_blob_trash WHERE channel_id = ?1 AND message_id = ?2",
                [channel_id, message_id],
            )?;
        }
        tx.commit()?;
        Ok(released)
    }

    fn write_tx(&self) -> Result<Transaction<'_>, DbError> {
        Ok(Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }
}

pub(super) fn is_enabled(conn: &Connection) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM vault_meta WHERE key = ?1")?
        .exists([META_ENABLED])?)
}

/// Menunda penghapusan pesan blob, karena perangkat lain bisa sedang memakainya.
pub(super) fn trash_blob(
    conn: &Connection,
    channel_id: i64,
    message_id: i64,
) -> Result<usize, DbError> {
    Ok(conn.execute(
        "INSERT OR REPLACE INTO sync_blob_trash (channel_id, message_id) VALUES (?1, ?2)",
        [channel_id, message_id],
    )?)
}

/// Menjadikan isi `nodes` sebagai keadaan bersama.
fn seed(tx: &Transaction<'_>) -> Result<(), DbError> {
    create_triggers(tx)?;
    tx.execute_batch(
        "DELETE FROM sync_nodes; DELETE FROM sync_base; DELETE FROM sync_dirty;
         DELETE FROM sync_thumbs;",
    )?;
    for id in string_column(tx, "SELECT id FROM nodes")? {
        if !is_complete(tx, &id)? {
            tx.execute("INSERT INTO sync_dirty (id) VALUES (?1)", [&id])?;
        } else if let Some(state) = local_state(tx, &id)? {
            put_shared(tx, &state)?;
        }
    }
    Ok(())
}

fn create_triggers(conn: &Connection) -> Result<(), DbError> {
    drop_triggers(conn)?;
    for (table, column, marks) in WATCHED {
        for (event, row) in [("INSERT", "NEW"), ("UPDATE", "NEW"), ("DELETE", "OLD")] {
            conn.execute_batch(&format!(
                "CREATE TRIGGER sync_{table}_{event} AFTER {event} ON {table} BEGIN
                     INSERT INTO {marks} (id) SELECT {row}.{column}
                     WHERE NOT EXISTS (SELECT 1 FROM {marks} WHERE id = {row}.{column});
                 END;"
            ))?;
        }
    }
    Ok(())
}

fn drop_triggers(conn: &Connection) -> Result<(), DbError> {
    for (table, _, _) in WATCHED {
        for event in ["INSERT", "UPDATE", "DELETE"] {
            conn.execute_batch(&format!("DROP TRIGGER IF EXISTS sync_{table}_{event};"))?;
        }
    }
    Ok(())
}

/// Menerapkan perubahan ke keadaan bersama. Hanya memakai isi catatan, waktu
/// pesannya, dan keadaan bersama, supaya hasilnya sama di semua perangkat.
fn merge_changes(
    tx: &Transaction<'_>,
    log: &SyncLog,
    date: i64,
    touched: &mut Touched,
) -> Result<(), DbError> {
    let mut check = BTreeSet::new();
    let mut left = Vec::new();
    for change in log.changes.iter().filter(|change| change.node.is_none()) {
        let Some(current) = shared_state(tx, &change.id)? else {
            continue;
        };
        let restored = change.base_deleted && current.deleted_at.is_none();
        if current.hash() != change.base_hash || restored {
            continue;
        }
        touch(tx, touched, &change.id)?;
        tx.execute("DELETE FROM sync_nodes WHERE id = ?1", [&change.id])?;
        left.push(change.id.clone());
    }
    for change in &log.changes {
        let Some(node) = &change.node else {
            continue;
        };
        let Some(mut current) = shared_state(tx, &change.id)? else {
            // Item yang sudah dihapus permanen hanya kembali bila isinya diedit.
            if change.new || change.edited {
                touch(tx, touched, &change.id)?;
                put_shared(tx, node)?;
                check.insert(change.id.clone());
            }
            continue;
        };
        touch(tx, touched, &change.id)?;
        let unseen = current.hash() != change.base_hash && current.hash() != node.hash();
        if change.trashed {
            // Penghapus belum melihat edit terbaru, jadi hasil edit dipertahankan.
            if node.deleted_at.is_some() && unseen && !change.edited {
                continue;
            }
            current.deleted_at = node.deleted_at;
            current.version_of.clone_from(&node.version_of);
            if node.deleted_at.is_some() {
                left.push(change.id.clone());
            }
        } else if change.edited && !change.base_deleted {
            current.deleted_at = None;
            current.version_of = None;
        }
        if change.edited {
            if unseen && current.size() > 0 {
                let mut lost = current.clone();
                lost.id = version_id(&log.op_id, &change.id);
                lost.version_of = Some(change.id.clone());
                lost.deleted_at = Some(date);
                touch(tx, touched, &lost.id)?;
                put_shared(tx, &lost)?;
                check.insert(lost.id);
            }
            current.content.clone_from(&node.content);
        }
        if change.moved {
            current.parent_id.clone_from(&node.parent_id);
            current.name.clone_from(&node.name);
        }
        current.created_at = node.created_at;
        current.modified_at = node.modified_at;
        put_shared(tx, &current)?;
        check.insert(change.id.clone());
    }
    for parent in left {
        let mut stmt = tx.prepare_cached("SELECT id FROM sync_nodes WHERE parent_id = ?1")?;
        for id in stmt.query_map([parent], |row| row.get(0))? {
            check.insert(id?);
        }
    }
    let previous = touched
        .iter()
        .filter_map(|(id, state)| Some((id.clone(), state.as_ref()?.parent_id.clone())))
        .collect();
    repair_tree(tx, "sync_nodes", &check, &previous, &mut |id| {
        touch(tx, touched, id)
    })
}

/// ID versi yang kalah, sama di semua perangkat.
fn version_id(op_id: &str, node_id: &str) -> String {
    let hash = blake3::hash(format!("{op_id}/{node_id}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    Uuid::from_bytes(bytes).to_string()
}

fn touch(tx: &Transaction<'_>, touched: &mut Touched, id: &str) -> Result<(), DbError> {
    if !touched.contains_key(id) {
        touched.insert(id.to_owned(), shared_state(tx, id)?);
    }
    Ok(())
}

type TreeRow = (Option<String>, String, String, Option<i64>);

/// Memperbaiki induk yang hilang, lingkaran folder, dan nama kembar pada `ids`.
/// `table` adalah `nodes` atau `sync_nodes`; `before` dipanggil sebelum tiap ubahan.
fn repair_tree(
    tx: &Transaction<'_>,
    table: &str,
    ids: &BTreeSet<String>,
    previous: &BTreeMap<String, Option<String>>,
    before: &mut dyn FnMut(&str) -> Result<(), DbError>,
) -> Result<(), DbError> {
    let row_sql = format!("SELECT parent_id, name, kind, deleted_at FROM {table} WHERE id = ?1");
    let row = |id: &str| -> Result<Option<TreeRow>, DbError> {
        Ok(tx
            .prepare_cached(&row_sql)?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?)
    };
    let valid_parent = |parent: &str, trashed: bool| -> Result<bool, DbError> {
        Ok(row(parent)?.is_some_and(|(_, _, kind, deleted)| {
            kind == "folder" && (trashed || deleted.is_none())
        }))
    };
    let in_loop = |id: &str| -> Result<bool, DbError> {
        let mut seen = HashSet::new();
        let mut next = row(id)?.and_then(|r| r.0);
        while let Some(parent) = next {
            if parent == id {
                return Ok(true);
            }
            next = row(&parent)?.and_then(|r| r.0);
            if !seen.insert(parent) {
                return Ok(false);
            }
        }
        Ok(false)
    };
    let set_parent = format!("UPDATE {table} SET parent_id = ?2 WHERE id = ?1");

    for id in ids {
        if let Some((Some(parent), _, _, deleted)) = row(id)?
            && !valid_parent(&parent, deleted.is_some())?
        {
            before(id)?;
            tx.execute(&set_parent, params![id, None::<String>])?;
        }
    }
    for id in ids {
        if !in_loop(id)? {
            continue;
        }
        before(id)?;
        let back = match previous.get(id).cloned().flatten() {
            Some(parent) if valid_parent(&parent, false)? => Some(parent),
            _ => None,
        };
        tx.execute(&set_parent, params![id, back])?;
        if in_loop(id)? {
            tx.execute(&set_parent, params![id, None::<String>])?;
        }
    }
    let taken_sql = format!(
        "SELECT 1 FROM {table} WHERE parent_id IS ?1 AND name = ?2 COLLATE NOCASE
         AND deleted_at IS NULL AND id != ?3"
    );
    for id in ids {
        let Some((parent, name, kind, deleted)) = row(id)? else {
            continue;
        };
        if let Some(time) = deleted {
            let free = next_trash_time(tx, table, id, &parent, &name, time)?;
            if free != time {
                shift_trash_time(tx, table, id, time, free, before)?;
            }
            continue;
        }
        let (stem, ext) = split_node_name(&name, NodeKind::parse(&kind)?);
        let mut candidate = name.clone();
        let mut idx = 2u32;
        while tx
            .prepare_cached(&taken_sql)?
            .exists(params![parent, candidate, id])?
        {
            candidate = format!("{stem} ({idx}){ext}");
            idx += 1;
        }
        if candidate != name {
            before(id)?;
            tx.execute(
                &format!("UPDATE {table} SET name = ?2 WHERE id = ?1"),
                params![id, candidate],
            )?;
        }
    }
    Ok(())
}

/// Waktu hapus bebas pertama: `nodes` tidak menerima dua item dengan induk, nama, dan
/// waktu hapus yang sama.
fn next_trash_time(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    parent: &Option<String>,
    name: &str,
    mut time: i64,
) -> Result<i64, DbError> {
    let sql = format!(
        "SELECT 1 FROM {table}
         WHERE parent_id IS ?1 AND name = ?2 COLLATE NOCASE AND name = ?2
           AND deleted_at = ?3 AND id != ?4"
    );
    while tx
        .prepare_cached(&sql)?
        .exists(params![parent, name, time, id])?
    {
        time += 1;
    }
    Ok(time)
}

/// Menggeser waktu hapus item beserta isinya; isi folder di Sampah dikenali dari
/// waktu hapus yang sama.
fn shift_trash_time(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    from: i64,
    to: i64,
    before: &mut dyn FnMut(&str) -> Result<(), DbError>,
) -> Result<(), DbError> {
    let members: Vec<String> = tx
        .prepare(&format!(
            "WITH RECURSIVE tree(id) AS (
                 SELECT ?1 UNION
                 SELECT n.id FROM {table} n INNER JOIN tree t ON n.parent_id = t.id
                 WHERE n.deleted_at = ?2)
             SELECT id FROM tree"
        ))?
        .query_map(params![id, from], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for member in members {
        before(&member)?;
        tx.execute(
            &format!("UPDATE {table} SET deleted_at = ?2 WHERE id = ?1"),
            params![member, to],
        )?;
    }
    Ok(())
}

/// Membawa node di `touched` ke keadaan bersama, kecuali yang punya perubahan lokal
/// atau sedang ditulis. `sent` adalah catatan sendiri yang baru saja sampai; `date`
/// awal jeda hapus untuk blob yang tidak dipakai lagi.
fn settle(
    tx: &Transaction<'_>,
    mut touched: Touched,
    sent: Option<&SyncLog>,
    date: i64,
) -> Result<SyncApplied, DbError> {
    let mut confirmed = BTreeMap::new();
    for change in sent.into_iter().flat_map(|log| &log.changes) {
        touch(tx, &mut touched, &change.id)?;
        confirmed.insert(change.id.as_str(), &change.node);
    }
    let mut ready = Vec::new();
    for (id, before) in &touched {
        let local = local_state(tx, id)?;
        let shared = shared_state(tx, id)?;
        let base = match confirmed.get(id.as_str()) {
            Some(node) => (*node).clone(),
            None => base_state(tx, id)?.unwrap_or_else(|| before.clone()),
        };
        if local == shared {
            forget(tx, id)?;
        } else if local == base && !is_staged(tx, id)? {
            ready.push((id, local, shared));
        } else {
            let base = base.as_ref().map(to_json).transpose()?;
            tx.execute(
                "INSERT OR REPLACE INTO sync_base (id, state) VALUES (?1, ?2)",
                params![id, base],
            )?;
        }
    }

    let mut blobs = BTreeMap::new();
    for (id, local, shared) in &ready {
        for extent in local.iter().flat_map(NodeState::extents) {
            blobs.insert(
                extent.blob.id,
                (extent.blob.channel_id, extent.blob.message_id),
            );
        }
        let same_content = matches!((local, shared), (Some(a), Some(b)) if a.hash() == b.hash());
        if !same_content {
            tx.execute("DELETE FROM thumbnails WHERE node_id = ?1", [id])?;
            tx.execute("DELETE FROM sync_thumbs WHERE id = ?1", [id])?;
        }
        tx.execute("DELETE FROM file_extents WHERE node_id = ?1", [id])?;
        tx.execute("DELETE FROM file_versions WHERE node_id = ?1", [id])?;
        tx.execute("DELETE FROM nodes WHERE id = ?1", [id])?;
    }
    for state in ready.iter().filter_map(|(_, _, shared)| shared.as_ref()) {
        if let Some(time) = state.deleted_at {
            // Hanya mungkin berbenturan dengan perubahan lokal yang belum terkirim.
            tx.execute(
                "UPDATE nodes SET deleted_at = deleted_at + 1
                 WHERE parent_id IS ?1 AND name = ?2 AND deleted_at = ?3",
                params![state.parent_id, state.name, time],
            )?;
        }
        insert_local(tx, state)?;
    }
    let (orphan_blob_ids, _) = drop_orphan_blobs(tx, blobs.keys().copied(), date)?;
    for id in &orphan_blob_ids {
        if let Some((channel_id, message_id)) = blobs.get(id) {
            tx.execute(
                "UPDATE sync_blob_trash SET since = ?3 WHERE channel_id = ?1 AND message_id = ?2",
                [*channel_id, *message_id, date],
            )?;
        }
    }
    for (id, _, _) in &ready {
        forget(tx, id)?;
    }

    let dirty: BTreeSet<String> = string_column(tx, "SELECT id FROM sync_dirty")?
        .into_iter()
        .collect();
    let mut previous = BTreeMap::new();
    for id in &dirty {
        let base = acting_base(tx, id)?;
        previous.insert(id.clone(), base.and_then(|state| state.parent_id));
    }
    repair_tree(tx, "nodes", &dirty, &previous, &mut |_| Ok(()))?;
    // File yang sedang ditulis bisa kehilangan foldernya.
    tx.execute(
        "UPDATE nodes SET parent_id = NULL WHERE id IN (SELECT id FROM sync_base)
         AND parent_id IS NOT NULL AND parent_id NOT IN (SELECT id FROM nodes)",
        [],
    )?;
    Ok(SyncApplied {
        changed: !ready.is_empty(),
        orphan_blob_ids,
    })
}

/// Node sudah sama dengan keadaan bersama.
fn forget(tx: &Transaction<'_>, id: &str) -> Result<(), DbError> {
    tx.execute("DELETE FROM sync_base WHERE id = ?1", [id])?;
    tx.execute("DELETE FROM sync_dirty WHERE id = ?1", [id])?;
    Ok(())
}

fn is_staged(conn: &Connection, id: &str) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM staged_files WHERE node_id = ?1")?
        .exists([id])?)
}

/// `false` untuk file yang isinya belum seluruhnya tercatat: file baru dari drive, dan
/// unggahan yang node dan extent-nya disimpan dalam transaksi terpisah.
fn is_complete(conn: &Connection, id: &str) -> Result<bool, DbError> {
    let complete = conn
        .prepare_cached(
            "SELECT kind = 'folder' OR (blake3_hash IS NOT NULL AND size_bytes = COALESCE(
                 (SELECT SUM(length) FROM file_extents WHERE node_id = nodes.id), 0))
             FROM nodes WHERE id = ?1",
        )?
        .query_row([id], |row| row.get(0))
        .optional()?;
    Ok(complete.unwrap_or(true))
}

/// Keadaan node di tabel aplikasi. File yang sedang diedit dilaporkan dengan isi dan
/// waktu lamanya.
fn local_state(conn: &Connection, id: &str) -> Result<Option<NodeState>, DbError> {
    let row = conn
        .prepare_cached(
            "SELECT n.parent_id, n.name, n.kind, n.created_at,
                    COALESCE(s.base_modified_at, n.modified_at), n.deleted_at, v.version_of,
                    n.size_bytes, n.mime_type, n.blake3_hash
             FROM nodes n LEFT JOIN file_versions v ON v.node_id = n.id
             LEFT JOIN staged_files s ON s.node_id = n.id WHERE n.id = ?1",
        )?
        .query_row([id], |row| {
            Ok((
                row_to_state(id, row)?,
                row.get::<_, i64>(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .optional()?;
    let Some((mut state, size, mime_type, hash)) = row else {
        return Ok(None);
    };
    if !state.folder {
        let extents = conn
            .prepare_cached(
                "SELECT b.id, b.channel_id, b.message_id, b.nonce_prefix, b.plain_size,
                        b.cipher_size, b.is_packfile, b.created_at, e.blob_offset, e.length
                 FROM file_extents e INNER JOIN blobs b ON b.id = e.blob_id
                 WHERE e.node_id = ?1 ORDER BY e.extent_index",
            )?
            .query_map([id], |row| {
                Ok(SyncExtent {
                    blob: row_to_blob(row)?,
                    offset: row.get::<_, i64>(8)? as u64,
                    length: row.get::<_, i64>(9)? as u64,
                })
            })?
            .collect::<Result<_, _>>()?;
        state.content = Some(FileContent {
            size: to_u64(size, "nodes.size_bytes")?,
            mime_type,
            hash,
            extents,
        });
    }
    Ok(Some(state))
}

/// Tujuh kolom pertama: induk, nama, jenis, dibuat, diubah, dihapus, versi dari.
fn row_to_state(id: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<NodeState> {
    Ok(NodeState {
        id: id.to_owned(),
        parent_id: row.get(0)?,
        name: row.get(1)?,
        folder: row.get::<_, String>(2)? == "folder",
        created_at: row.get(3)?,
        modified_at: row.get(4)?,
        deleted_at: row.get(5)?,
        version_of: row.get(6)?,
        content: None,
    })
}

fn kind_of(state: &NodeState) -> &'static str {
    if state.folder { "folder" } else { "file" }
}

fn insert_local(tx: &Transaction<'_>, state: &NodeState) -> Result<(), DbError> {
    tx.prepare_cached(
        "INSERT INTO nodes (id, parent_id, name, kind, size_bytes, mime_type, blake3_hash,
                            created_at, modified_at, deleted_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        state.id,
        state.parent_id,
        state.name,
        kind_of(state),
        to_i64(state.size(), "nodes.size_bytes")?,
        state.content.as_ref().and_then(|c| c.mime_type.as_deref()),
        state.hash(),
        state.created_at,
        state.modified_at,
        state.deleted_at
    ])?;
    let mut extents = Vec::new();
    for (index, extent) in state.extents().enumerate() {
        let known = tx
            .prepare_cached("SELECT 1 FROM blobs WHERE id = ?1")?
            .exists([extent.blob.id])?;
        if !known {
            insert_blob_row(tx, &extent.blob)?;
        }
        extents.push(FileExtentRecord {
            node_id: state.id.clone(),
            extent_index: index as u32,
            blob_id: extent.blob.id,
            blob_offset: extent.offset,
            length: extent.length,
        });
    }
    insert_extent_rows(tx, &state.id, &extents)?;
    if let Some(version_of) = &state.version_of {
        tx.execute(
            "INSERT INTO file_versions (node_id, version_of) VALUES (?1, ?2)",
            [&state.id, version_of],
        )?;
    }
    Ok(())
}

fn shared_state(conn: &Connection, id: &str) -> Result<Option<NodeState>, DbError> {
    let row = conn
        .prepare_cached(
            "SELECT parent_id, name, kind, created_at, modified_at, deleted_at, version_of, content
             FROM sync_nodes WHERE id = ?1",
        )?
        .query_row([id], |row| {
            Ok((row_to_state(id, row)?, row.get::<_, Option<String>>(7)?))
        })
        .optional()?;
    let Some((mut state, content)) = row else {
        return Ok(None);
    };
    state.content = content.map(|raw| from_json(raw.as_bytes())).transpose()?;
    Ok(Some(state))
}

fn put_shared(conn: &Connection, state: &NodeState) -> Result<(), DbError> {
    let content = state.content.as_ref().map(to_json).transpose()?;
    conn.prepare_cached(
        "INSERT OR REPLACE INTO sync_nodes
             (id, parent_id, name, kind, created_at, modified_at, deleted_at, version_of, content)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        state.id,
        state.parent_id,
        state.name,
        kind_of(state),
        state.created_at,
        state.modified_at,
        state.deleted_at,
        state.version_of,
        content
    ])?;
    Ok(())
}

/// `None` bila node tidak punya acuan tersendiri.
fn base_state(conn: &Connection, id: &str) -> Result<Option<Option<NodeState>>, DbError> {
    let raw: Option<Option<String>> = conn
        .prepare_cached("SELECT state FROM sync_base WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    raw.map(|state| state.map(|raw| from_json(raw.as_bytes())).transpose())
        .transpose()
}

/// Keadaan yang menjadi acuan perubahan lokal pada node ini.
fn acting_base(conn: &Connection, id: &str) -> Result<Option<NodeState>, DbError> {
    match base_state(conn, id)? {
        Some(base) => Ok(base),
        None => shared_state(conn, id),
    }
}

fn shared_ids(conn: &Connection) -> Result<Vec<String>, DbError> {
    string_column(conn, "SELECT id FROM sync_nodes")
}

fn string_column(conn: &Connection, sql: &str) -> Result<Vec<String>, DbError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    rows.collect::<Result<_, _>>().map_err(Into::into)
}

fn depth_of(conn: &Connection, state: Option<&NodeState>) -> Result<usize, DbError> {
    let mut seen = HashSet::new();
    let mut next = state.and_then(|state| state.parent_id.clone());
    while let Some(id) = next {
        next = conn
            .prepare_cached("SELECT parent_id FROM nodes WHERE id = ?1")?
            .query_row([&id], |row| row.get(0))
            .optional()?
            .flatten();
        if !seen.insert(id) {
            break;
        }
    }
    Ok(seen.len())
}

/// Thumbnail baru milik node yang sudah atau sedang dikirim.
fn take_thumbs(tx: &Transaction<'_>, changes: &[Change]) -> Result<Vec<SyncThumb>, DbError> {
    let sending: HashSet<&str> = changes.iter().map(|change| change.id.as_str()).collect();
    let mut thumbs = Vec::new();
    let mut bytes = 0;
    for id in string_column(tx, "SELECT id FROM sync_thumbs")? {
        let row = tx
            .prepare_cached(
                "SELECT t.width, t.height, t.encrypted_webp, t.updated_at, n.blake3_hash
                 FROM thumbnails t INNER JOIN nodes n ON n.id = t.node_id WHERE t.node_id = ?1",
            )?
            .query_row([&id], |row| {
                Ok(SyncThumb {
                    node_id: id.clone(),
                    width: row.get(0)?,
                    height: row.get(1)?,
                    webp: BASE64.encode(row.get::<_, Vec<u8>>(2)?),
                    updated_at: row.get(3)?,
                    hash: row.get(4)?,
                })
            })
            .optional()?;
        if let Some(thumb) = row {
            let shared = shared_state(tx, &id)?.and_then(|state| state.hash());
            if !sending.contains(id.as_str()) && shared != thumb.hash {
                continue;
            }
            if bytes >= MAX_LOG_THUMB_BYTES {
                break;
            }
            bytes += thumb.webp.len();
            thumbs.push(thumb);
        }
        tx.execute("DELETE FROM sync_thumbs WHERE id = ?1", [&id])?;
    }
    Ok(thumbs)
}

fn store_thumbs(tx: &Transaction<'_>, thumbs: &[SyncThumb]) -> Result<bool, DbError> {
    let mut stored = false;
    for thumb in thumbs {
        let webp = BASE64
            .decode(&thumb.webp)
            .map_err(|_| DbError::InvalidData("sync thumbnail"))?;
        stored |= tx.execute(
            "INSERT OR REPLACE INTO thumbnails (node_id, width, height, encrypted_webp, updated_at)
             SELECT id, ?2, ?3, ?4, ?5 FROM nodes WHERE id = ?1 AND blake3_hash IS ?6",
            params![
                thumb.node_id,
                thumb.width,
                thumb.height,
                webp,
                thumb.updated_at,
                thumb.hash
            ],
        )? > 0;
        tx.execute("DELETE FROM sync_thumbs WHERE id = ?1", [&thumb.node_id])?;
    }
    Ok(stored)
}

/// Menyalin thumbnail dari checkpoint untuk node yang belum punya.
fn copy_thumbs(tx: &Transaction<'_>, checkpoint: &VaultDb) -> Result<bool, DbError> {
    let mut stmt = checkpoint.conn.prepare(
        "SELECT t.node_id, t.width, t.height, t.encrypted_webp, t.updated_at, n.blake3_hash
         FROM thumbnails t INNER JOIN nodes n ON n.id = t.node_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut copied = false;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO thumbnails (node_id, width, height, encrypted_webp, updated_at)
             SELECT id, ?2, ?3, ?4, ?5 FROM nodes WHERE id = ?1 AND blake3_hash IS ?6",
            params![
                id,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<Vec<u8>>>(5)?
            ],
        )?;
        if added > 0 {
            copied = true;
            tx.execute("DELETE FROM sync_thumbs WHERE id = ?1", [&id])?;
        }
    }
    Ok(copied)
}

fn to_json<T: Serialize>(value: &T) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|_| DbError::InvalidData("sync state"))
}

fn from_json<T: serde::de::DeserializeOwned>(raw: &[u8]) -> Result<T, DbError> {
    serde_json::from_slice(raw).map_err(|_| DbError::InvalidData("sync state"))
}
