//! Baca, tulis, dan enkripsi isi satu file di penampungan.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};

use blake3::Hasher;
use blake3::hazmat::{ChainingValue, HasherExt as _};
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};

use super::*;

impl StagedFile {
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn size(&self) -> u64 {
        self.state().size
    }

    /// Mendaftarkan penulis baru; `false` bila file baru saja selesai atau dihapus
    /// dan harus diambil ulang dari [`Staging`].
    pub fn begin_write(&self) -> bool {
        let mut state = self.state();
        if state.finished || state.discarded {
            return false;
        }
        state.writers += 1;
        true
    }

    /// Apakah file sedang diubah.
    pub fn is_open(&self) -> bool {
        self.state().phase == Phase::Open
    }

    /// Dipanggil sebelum mengubah isi atau ukuran file. Unggahan versi sebelumnya
    /// yang belum selesai diulang dari awal setelah file ditutup lagi.
    pub fn begin_change(&self, db: &mut VaultDb, now: i64) -> io::Result<()> {
        let mut state = self.state();
        if state.discarded || state.finished {
            return Err(io::ErrorKind::NotFound.into());
        }
        match state.phase {
            Phase::Open => return Ok(()),
            Phase::Clean => {
                // Sisa versi sebelumnya yang gagal terhapus tidak boleh terbaca.
                remove_dir(&self.dir, &self.used);
                if self.dir.exists() {
                    return Err(busy());
                }
            }
            Phase::Closed => {
                let gone = |(segment, reused): (&u32, &bool)| {
                    !reused && !self.segment_path(*segment).exists()
                };
                if state.uploaded.iter().any(gone) {
                    return Err(busy());
                }
            }
        }
        db.open_staged_file(&self.node_id, now)
            .map_err(io::Error::other)?;
        state.restarted |= state.uploading;
        state.uploaded.clear();
        state.leaving = None;
        state.rolling = false;
        state.phase = Phase::Open;
        Ok(())
    }

    /// Apakah unggahan yang sedang berjalan tidak lagi berguna.
    pub(crate) fn is_superseded(&self) -> bool {
        let state = self.state();
        state.restarted || state.discarded
    }

    /// Mencatat hasil unggahan bila file belum diubah lagi sejak itu.
    pub(super) fn commit(
        &self,
        record: impl FnOnce(&mut State) -> Result<bool, DbError>,
    ) -> Result<bool, DbError> {
        let mut state = self.state();
        if state.restarted || state.discarded {
            return Ok(false);
        }
        record(&mut state)
    }

    /// Mengizinkan segmen yang sudah penuh diunggah sebelum file selesai ditulis.
    pub fn start_rolling(&self) {
        self.state().rolling = true;
    }

    /// Apakah masih ada segmen yang akan atau sedang berangkat.
    pub fn can_free_space(&self) -> bool {
        let state = self.state();
        state.leaving.is_some() || next_segment(&state).is_some()
    }

    pub fn write_at(&self, mut buf: &[u8], start: u64) -> io::Result<()> {
        let mut state = self.state();
        let end = start + buf.len() as u64;
        self.ensure_local(&state, start, end)?;
        if self.partial_base(&state, start, end)?.is_some() {
            return Err(io::Error::other("old content of the file is not loaded"));
        }
        let mut offset = start;
        while !buf.is_empty() {
            let (slot, at) = locate(offset);
            let len = buf.len().min(SLOT_SIZE - at);
            if len == SLOT_SIZE {
                if state.hot.as_ref().is_some_and(|hot| hot.slot == slot) {
                    state.hot = None;
                }
                self.store_slot(slot, &buf[..len])?;
            } else {
                let hot = self.load_hot(&mut state, slot)?;
                if hot.data.len() < at + len {
                    hot.data.resize(at + len, 0);
                }
                hot.data[at..at + len].copy_from_slice(&buf[..len]);
                hot.dirty = true;
            }
            offset += len as u64;
            state.size = state.size.max(offset);
            buf = &buf[len..];
        }
        if start <= state.contiguous {
            state.contiguous = state.contiguous.max(end);
        }
        Ok(())
    }

    /// Membaca sebanyak mungkin sampai akhir file atau sampai segmen yang isinya
    /// sudah di Telegram.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<StagedRead> {
        let mut state = self.state();
        if state.discarded {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            if at >= state.size {
                break;
            }
            let segment = segment_of(at);
            let remote = match state.uploaded.get(&segment) {
                Some(false) => !self.segment_path(segment).exists(),
                _ => state.finished,
            };
            if remote {
                if done == 0 {
                    return Ok(StagedRead::Uploaded);
                }
                break;
            }
            let (slot, in_slot) = locate(at);
            let left = usize::try_from(state.size - at).unwrap_or(usize::MAX);
            let len = (buf.len() - done).min(SLOT_SIZE - in_slot).min(left);
            let out = &mut buf[done..done + len];
            if !self.has_slot(&state, slot)? {
                if at < state.base_len {
                    if done == 0 {
                        return Ok(StagedRead::Base(len.min((state.base_len - at) as usize)));
                    }
                    break;
                }
                out.fill(0);
                done += len;
                continue;
            }
            let data = &self.load_hot(&mut state, slot)?.data;
            let stored = data.len().saturating_sub(in_slot).min(len);
            if stored > 0 {
                out[..stored].copy_from_slice(&data[in_slot..in_slot + stored]);
            }
            // Bagian yang belum pernah ditulis dibaca sebagai nol.
            out[stored..].fill(0);
            done += len;
        }
        Ok(StagedRead::Local(done))
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        let mut state = self.state();
        if size < state.size {
            self.ensure_local(&state, size, state.size)?;
            self.flush_hot(&mut state)?;
            state.hot = None;
            let (slot, keep) = locate(size);
            let mut data = self.load_slot(slot)?.unwrap_or_default();
            data.truncate(keep);
            let segment = segment_of(size);
            for later in segment + 1..=segment_of(state.size) {
                self.remove_segment(later);
            }
            // Slot sesudahnya dibuang supaya isinya tidak muncul lagi bila file
            // diperbesar kembali.
            if let Ok(file) = OpenOptions::new()
                .write(true)
                .open(self.segment_path(segment))
            {
                let old = file.metadata()?.len();
                let new = old.min((slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK);
                file.set_len(new)?;
                self.used.fetch_sub(old - new, Ordering::AcqRel);
            }
            if !data.is_empty() {
                self.store_slot(slot, &data)?;
            }
            state.contiguous = state.contiguous.min(size);
            state.base_len = state.base_len.min(size);
        }
        state.size = size;
        Ok(())
    }

    /// Menulis isi yang masih di RAM ke disk.
    pub fn flush(&self) -> io::Result<()> {
        self.flush_hot(&mut self.state())
    }

    /// Segmen yang isinya sudah berangkat tidak bisa diubah lagi.
    // ponytail: hanya terjadi saat disk hampir penuh dan aplikasi menulis mundur;
    // unduh ulang segmennya bila ternyata ada aplikasi yang membutuhkannya.
    fn ensure_local(&self, state: &State, start: u64, end: u64) -> io::Result<()> {
        let range = segment_of(start)..=segment_of(end.max(start + 1) - 1);
        if state.finished
            || state.discarded
            || state
                .leaving
                .is_some_and(|segment| range.contains(&segment))
            || state.uploaded.range(range).next().is_some()
        {
            return Err(busy());
        }
        Ok(())
    }

    /// Panjang isi lama yang masih berlaku.
    pub fn base_len(&self) -> u64 {
        self.state().base_len
    }

    /// Letak isi lama (offset, panjang) yang harus dimuat lewat
    /// [`Self::fill_base`] sebelum `start..end` boleh ditulis.
    pub fn missing_base(&self, start: u64, end: u64) -> io::Result<Option<(u64, usize)>> {
        self.partial_base(&self.state(), start, end)
    }

    /// Hanya slot pertama dan terakhir yang bisa tertulis sebagian.
    fn partial_base(
        &self,
        state: &State,
        start: u64,
        end: u64,
    ) -> io::Result<Option<(u64, usize)>> {
        if state.base_len == 0 || start >= end {
            return Ok(None);
        }
        for slot in [locate(start).0, locate(end - 1).0] {
            let (from, to) = base_in_slot(state, slot);
            let covered = from >= to || (start <= from && end >= to);
            if !covered && !self.has_slot(state, slot)? {
                return Ok(Some((from, (to - from) as usize)));
            }
        }
        Ok(None)
    }

    /// Menyimpan isi lama yang dimulai di awal slot `offset`. Slot yang sudah ada
    /// isinya tidak ditimpa.
    pub fn fill_base(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        let state = self.state();
        if state.finished || state.discarded {
            return Err(io::ErrorKind::NotFound.into());
        }
        for (slot, data) in (locate(offset).0..).zip(data.chunks(SLOT_SIZE)) {
            let (from, to) = base_in_slot(&state, slot);
            let len = data.len().min(to.saturating_sub(from) as usize);
            if len > 0 && !self.has_slot(&state, slot)? {
                self.store_slot(slot, &data[..len])?;
            }
        }
        Ok(())
    }

    /// Isi lama di `segment` yang belum ada di penampungan, paling banyak
    /// [`BASE_CHUNK`] sekaligus.
    pub(super) fn next_missing(&self, segment: u32) -> io::Result<Option<(u64, usize)>> {
        let state = self.state();
        let first = u64::from(segment) * SLOTS_PER_SEGMENT;
        let mut found: Option<(u64, u64)> = None;
        for slot in first..first + SLOTS_PER_SEGMENT {
            let (from, to) = base_in_slot(&state, slot);
            let missing = from < to && !self.has_slot(&state, slot)?;
            found = match (found, missing) {
                (None, true) => Some((from, to)),
                (Some((start, _)), true) if to - start <= BASE_CHUNK => Some((start, to)),
                (Some(_), _) => break,
                (None, false) => None,
            };
        }
        Ok(found.map(|(from, to)| (from, (to - from) as usize)))
    }

    /// Apakah seluruh `segment` masih sama dengan isi lama.
    pub(super) fn is_unchanged(&self, segment: u32) -> bool {
        let state = self.state();
        let start = u64::from(segment) * SEGMENT_SIZE;
        (start + SEGMENT_SIZE).min(state.size) <= state.base_len
            && !state
                .hot
                .as_ref()
                .is_some_and(|hot| hot.segment() == segment)
            && !self.segment_path(segment).exists()
    }

    pub(super) fn drop_local(&self, state: &mut State, segment: u32) {
        if state
            .hot
            .as_ref()
            .is_some_and(|hot| hot.segment() == segment)
        {
            state.hot = None;
        }
        self.remove_segment(segment);
    }

    fn segment_path(&self, segment: u32) -> PathBuf {
        self.dir.join(format!("{segment}.seg"))
    }

    fn remove_segment(&self, segment: u32) {
        let path = self.segment_path(segment);
        let size = fs::metadata(&path).map_or(0, |meta| meta.len());
        if fs::remove_file(&path).is_ok() {
            self.used.fetch_sub(size, Ordering::AcqRel);
        }
    }

    pub(super) fn flush_hot(&self, state: &mut State) -> io::Result<()> {
        if let Some(hot) = state.hot.as_mut().filter(|hot| hot.dirty) {
            self.store_slot(hot.slot, &hot.data)?;
            hot.dirty = false;
        }
        Ok(())
    }

    fn load_hot<'s>(&self, state: &'s mut State, slot: u64) -> io::Result<&'s mut Hot> {
        if state.hot.as_ref().is_none_or(|hot| hot.slot != slot) {
            self.flush_hot(state)?;
            state.hot = Some(Hot {
                slot,
                data: self.load_slot(slot)?.unwrap_or_default(),
                dirty: false,
            });
        }
        state
            .hot
            .as_mut()
            .ok_or_else(|| io::Error::other("staging slot is not loaded"))
    }

    fn aad(&self, slot: u64) -> Vec<u8> {
        [self.node_id.as_bytes(), &slot.to_le_bytes()].concat()
    }

    fn store_slot(&self, slot: u64, data: &[u8]) -> io::Result<()> {
        // Slot yang sama bisa ditulis berkali-kali, jadi nonce selalu baru.
        let mut nonce = [0u8; NONCE_LEN];
        rand::fill(&mut nonce);
        let sealed = XChaCha20Poly1305::new(&Key::from(*self.key))
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: data,
                    aad: &self.aad(slot),
                },
            )
            .map_err(|_| io::Error::other("staging encryption failed"))?;
        let mut record = Vec::with_capacity(SLOT_HEADER + sealed.len());
        record.extend_from_slice(&nonce);
        record.extend_from_slice(&(data.len() as u32).to_le_bytes());
        record.extend_from_slice(&sealed);

        fs::create_dir_all(&self.dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.segment_path((slot / SLOTS_PER_SEGMENT) as u32))?;
        let old = file.metadata()?.len();
        file.seek(SeekFrom::Start((slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK))?;
        let written = file.write_all(&record);
        let new = file.metadata()?.len();
        self.used
            .fetch_add(new.saturating_sub(old), Ordering::AcqRel);
        written
    }

    fn has_slot(&self, state: &State, slot: u64) -> io::Result<bool> {
        Ok(state.hot.as_ref().is_some_and(|hot| hot.slot == slot)
            || self.open_slot(slot)?.is_some())
    }

    /// Berkas segmen yang siap membaca isi `slot`, beserta header-nya; `None` bila
    /// belum pernah ditulis.
    fn open_slot(&self, slot: u64) -> io::Result<Option<(File, [u8; SLOT_HEADER])>> {
        let mut file = match File::open(self.segment_path((slot / SLOTS_PER_SEGMENT) as u32)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            file => file?,
        };
        let start = (slot % SLOTS_PER_SEGMENT) * SLOT_ON_DISK;
        if start >= file.metadata()?.len() {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut header = [0u8; SLOT_HEADER];
        file.read_exact(&mut header)?;
        Ok((header != [0u8; SLOT_HEADER]).then_some((file, header)))
    }

    /// Isi satu slot; `None` bila belum pernah ditulis.
    fn load_slot(&self, slot: u64) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let Some((mut file, header)) = self.open_slot(slot)? else {
            return Ok(None);
        };
        let (mut nonce, mut len) = ([0u8; NONCE_LEN], [0u8; 4]);
        nonce.copy_from_slice(&header[..NONCE_LEN]);
        len.copy_from_slice(&header[NONCE_LEN..]);
        let len = u32::from_le_bytes(len) as usize;
        if len > SLOT_SIZE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut sealed = vec![0u8; len + TAG_LEN];
        file.read_exact(&mut sealed)?;
        XChaCha20Poly1305::new(&Key::from(*self.key))
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed,
                    aad: &self.aad(slot),
                },
            )
            .map(|data| Some(Zeroizing::new(data)))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "staged data is damaged"))
    }

    /// Hash satu segmen, siap digabung dengan segmen lain. Untuk file satu segmen
    /// ini sudah hash akhirnya.
    pub(super) fn hash_segment(self: &Arc<Self>, segment: u32) -> io::Result<ChainingValue> {
        let (start, size) = (u64::from(segment) * SEGMENT_SIZE, self.size());
        let mut reader = self.reader();
        reader.seek(SeekFrom::Start(start))?;
        let mut reader = reader.take(SEGMENT_SIZE);
        let mut hasher = segment_hasher(segment);
        let mut buf = Zeroizing::new(vec![0u8; SLOT_SIZE]);
        loop {
            match reader.read(&mut buf)? {
                0 => break,
                len => hasher.update(&buf[..len]),
            };
        }
        Ok(finish_segment(&hasher, size))
    }

    pub fn reader(self: &Arc<Self>) -> StagedReader {
        StagedReader {
            file: Arc::clone(self),
            pos: 0,
        }
    }
}

/// Membaca isi penampungan sebagai aliran biasa.
pub struct StagedReader {
    file: Arc<StagedFile>,
    pos: u64,
}

impl Read for StagedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.file.read_at(buf, self.pos)? {
            StagedRead::Local(len) => {
                self.pos += len as u64;
                Ok(len)
            }
            StagedRead::Uploaded | StagedRead::Base(_) => {
                Err(io::Error::other("staged data is not local"))
            }
        }
    }
}

impl Seek for StagedReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(by) => self.pos.checked_add_signed(by),
            SeekFrom::End(by) => self.file.size().checked_add_signed(by),
        };
        self.pos = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// Segmen berikutnya yang boleh diunggah. Selama file masih ditulis, segmen
/// pertama ditahan karena banyak format menulis ulang header di akhir.
pub(super) fn next_segment(state: &State) -> Option<u32> {
    let mut range = if state.phase == Phase::Open {
        1..(state.contiguous / SEGMENT_SIZE) as u32
    } else {
        0..segment_count(state.size)
    };
    range.find(|segment| !state.uploaded.contains_key(segment))
}

impl Hot {
    fn segment(&self) -> u32 {
        (self.slot / SLOTS_PER_SEGMENT) as u32
    }
}

/// Bagian slot yang masih diisi oleh isi lama file.
fn base_in_slot(state: &State, slot: u64) -> (u64, u64) {
    let start = slot * SLOT_SIZE as u64;
    (start, (start + SLOT_SIZE as u64).min(state.base_len))
}

fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        "this part of the file has already been uploaded",
    )
}

pub(super) fn segment_hasher(segment: u32) -> Hasher {
    let mut hasher = Hasher::new();
    hasher.set_input_offset(u64::from(segment) * SEGMENT_SIZE);
    hasher
}

pub(super) fn finish_segment(hasher: &Hasher, size: u64) -> ChainingValue {
    if size <= SEGMENT_SIZE {
        *hasher.finalize().as_bytes()
    } else {
        hasher.finalize_non_root()
    }
}
