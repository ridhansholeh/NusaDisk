//! Memutar video dan audio tanpa pustaka tambahan: `ffmpeg` berjalan sebagai proses
//! terpisah dan mengirim gambar serta suara mentah lewat pipa. Tidak mengenal GPUI.
//!
//! Jamnya adalah jumlah suara yang sudah diberikan ke perangkat, jadi gambar selalu
//! mengikuti suara. Tanpa suara atau tanpa perangkat, jam yang sama tetap berjalan.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};

/// Sisi terpanjang gambar yang diminta ke ffmpeg; video 4K diperkecil.
const MAX_SIDE: u32 = 1920;
/// Gambar yang disiapkan di depan; 1080p memakan 8 MB per gambar.
const QUEUED_FRAMES: usize = 4;
/// Suara dikirim per 20 ms dan disiapkan sampai 1 detik di depan.
const CHUNKS_PER_SECOND: usize = 50;
/// Gambar yang tertinggal lebih jauh dari ini (detik) membuat suara ikut menunggu.
const MAX_LAG: f64 = 1.0;
/// Hanya wadah yang isinya ada di file itu sendiri: daftar putar seperti HLS bisa
/// menyuruh ffmpeg membuka alamat lain.
const FORMATS: &str = "aac,ac3,aiff,amr,ape,asf,au,avi,caf,dsf,dts,dv,eac3,flac,flv,h264,\
hevc,ivf,m4v,matroska,mov,mp3,mpeg,mpegts,mpegvideo,mxf,nut,ogg,rm,tta,w64,wav,wv";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VideoFormat {
    pub(crate) width: u32,
    pub(crate) height: u32,
    fps: f64,
}

#[derive(Default)]
struct State {
    playing: bool,
    volume: f32,
    /// Detik yang sudah diberikan ke perangkat suara, termasuk `step` terakhir.
    clock: f64,
    step: f64,
    stepped_at: Option<Instant>,
    /// Jeda dari `stepped_at` sampai `step` itu benar-benar terdengar.
    latency: f64,
    duration: Option<f64>,
    format: Option<VideoFormat>,
    /// `(detik, piksel BGRA)`.
    frames: VecDeque<(f64, Vec<u8>)>,
    /// Waktu gambar terakhir yang selesai didekode.
    decoded: f64,
    /// Menunggu gambar: di awal, dan saat gambar tertinggal jauh.
    holding: bool,
    video_done: bool,
    audio_done: bool,
    /// Tidak ada suara sama sekali di file ini.
    silent: bool,
    device_lost: bool,
    closed: bool,
    log: String,
}

impl State {
    fn position(&self, now: Instant) -> f64 {
        let ahead = self.step + self.latency;
        let elapsed = self.stepped_at.map_or(0.0, |at| (now - at).as_secs_f64());
        self.clock - ahead + elapsed.min(ahead)
    }

    fn may_advance(&mut self) -> bool {
        self.holding = !self.video_done
            && if self.holding {
                self.frames.len() < QUEUED_FRAMES
            } else {
                self.clock - self.decoded > MAX_LAG
            };
        self.playing && !self.holding
    }

    /// Membuang gambar yang penggantinya juga sudah waktunya tampil.
    fn drop_stale_frames(&mut self, now: Instant) {
        let position = self.position(now);
        while self
            .frames
            .get(1)
            .is_some_and(|(time, _)| *time <= position)
        {
            self.frames.pop_front();
        }
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    room: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Menunggu tempat kosong, juga saat jendela tersembunyi dan tidak ada yang
    /// mengambil gambarnya. `false` bila pemutaran sudah ditutup.
    fn push_frame(&self, time: f64, pixels: Vec<u8>) -> bool {
        let mut state = self.lock();
        state.decoded = time;
        loop {
            state.drop_stale_frames(Instant::now());
            if state.closed || state.frames.len() < QUEUED_FRAMES {
                break;
            }
            let wait = self.room.wait_timeout(state, Duration::from_millis(50));
            state = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
        state.frames.push_back((time, pixels));
        !state.closed
    }
}

/// Mengisi permintaan perangkat suara dan memajukan jam.
struct Mixer {
    shared: Arc<Shared>,
    chunks: Receiver<Vec<f32>>,
    chunk: Vec<f32>,
    used: usize,
    channels: usize,
    rate: f64,
}

impl Mixer {
    fn fill(&mut self, out: &mut [f32], latency: Duration) {
        out.fill(0.0);
        let mut state = self.shared.lock();
        if !state.may_advance() {
            return;
        }
        let mut written = 0;
        while written < out.len() {
            if self.used == self.chunk.len() {
                match self.chunks.try_recv() {
                    Ok(chunk) => (self.chunk, self.used) = (chunk, 0),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // Jam terus berjalan untuk gambar yang masih tersisa.
                        state.audio_done = true;
                        written = out.len();
                        break;
                    }
                }
            }
            let count = (out.len() - written).min(self.chunk.len() - self.used);
            let from = &self.chunk[self.used..self.used + count];
            for (out, sample) in out[written..written + count].iter_mut().zip(from) {
                *out = sample * state.volume;
            }
            written += count;
            self.used += count;
        }
        if written > 0 {
            state.step = (written / self.channels) as f64 / self.rate;
            state.clock += state.step;
            state.latency = latency.as_secs_f64();
            state.stepped_at = Some(Instant::now());
        }
    }
}

/// Satu pemutaran mulai dari titik tertentu; melompat berarti membuat yang baru.
/// Membuangnya menghentikan ffmpeg dan suaranya.
pub(crate) struct Playback {
    shared: Arc<Shared>,
    children: Vec<Child>,
    _output: Option<cpal::Stream>,
}

pub(crate) struct Start {
    /// Detik.
    pub(crate) at: f64,
    pub(crate) video: bool,
    pub(crate) playing: bool,
    pub(crate) volume: f32,
    /// `false` memutar tanpa suara, setelah perangkatnya terbukti gagal.
    pub(crate) sound: bool,
}

impl Playback {
    /// Bisa memakan puluhan milidetik; jalankan di luar thread antarmuka.
    pub(crate) fn start(ffmpeg: &Path, url: &str, start: Start) -> io::Result<Self> {
        let at = start.at.max(0.0);
        let shared = Arc::new(Shared::default());
        *shared.lock() = State {
            playing: start.playing,
            volume: start.volume,
            clock: at,
            decoded: at,
            holding: start.video,
            video_done: !start.video,
            ..State::default()
        };
        let device = start
            .sound
            .then(|| cpal::default_host().default_output_device())
            .flatten()
            .and_then(|device| {
                let config = device.default_output_config().ok()?.config();
                Some((device, config))
            });
        let (rate, channels) = device.as_ref().map_or((48_000, 2), |(_, config)| {
            (config.sample_rate, config.channels)
        });

        let mut this = Self {
            shared: shared.clone(),
            children: Vec::new(),
            _output: None,
        };
        if start.video {
            let filter = format!(
                "fps=fps='round(min(source_fps,60)*100)/100':start_time=0,scale=iw*sar:ih,\
                 scale='min({MAX_SIDE},iw)':'min({MAX_SIDE},ih)':\
                 force_original_aspect_ratio=decrease,setsar=1"
            );
            let mut command = ffmpeg_command(ffmpeg, url, at, &["-hwaccel", "auto"]);
            command.args(["-map", "0:V:0", "-vf", &filter]);
            command.args(["-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
            let (format_tx, format_rx) = channel();
            let out = this.spawn(command, Some(format_tx))?;
            let shared = shared.clone();
            thread::spawn(move || read_video(out, &format_rx, &shared, at));
        }
        let mut command = ffmpeg_command(ffmpeg, url, at, &[]);
        command.args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0"]);
        command.args(["-ar", &rate.to_string(), "-ac", &channels.to_string()]);
        command.args(["-f", "f32le", "pipe:1"]);
        let out = this.spawn(command, None)?;
        let (chunks_tx, chunks) = sync_channel(CHUNKS_PER_SECOND);
        let samples = rate as usize / CHUNKS_PER_SECOND * usize::from(channels);
        let reader = shared.clone();
        thread::spawn(move || read_audio(out, &chunks_tx, &reader, samples));

        let mut mixer = Mixer {
            shared: shared.clone(),
            chunks,
            chunk: Vec::new(),
            used: 0,
            channels: channels.into(),
            rate: rate.into(),
        };
        let Some((device, config)) = device else {
            thread::spawn(move || run_without_device(&mut mixer));
            return Ok(this);
        };
        let on_error = {
            let shared = shared.clone();
            move |err: cpal::Error| {
                use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
                if !matches!(err.kind(), DeviceChanged | RealtimeDenied | Xrun) {
                    shared.lock().device_lost = true;
                }
            }
        };
        let output = device.build_output_stream(
            config,
            move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
                let time = info.timestamp();
                let latency = time.playback.saturating_duration_since(time.callback);
                mixer.fill(out, latency.min(Duration::from_millis(500)));
            },
            on_error,
            None,
        );
        match output.and_then(|output| output.play().map(|()| output)) {
            Ok(output) => this._output = Some(output),
            // Pemutar mengulang tanpa suara.
            Err(_) => shared.lock().device_lost = true,
        }
        Ok(this)
    }

    fn spawn(
        &mut self,
        mut command: Command,
        format: Option<Sender<VideoFormat>>,
    ) -> io::Result<ChildStdout> {
        let mut child = command.spawn()?;
        let (out, log) = (child.stdout.take(), child.stderr.take());
        self.children.push(child);
        let (Some(out), Some(log)) = (out, log) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        let shared = self.shared.clone();
        thread::spawn(move || read_log(BufReader::new(log), format, &shared));
        Ok(out)
    }

    pub(crate) fn set_playing(&self, playing: bool) {
        self.shared.lock().playing = playing;
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        self.shared.lock().volume = volume;
    }

    pub(crate) fn position(&self) -> f64 {
        self.shared.lock().position(Instant::now())
    }

    pub(crate) fn duration(&self) -> Option<f64> {
        self.shared.lock().duration
    }

    /// Ukuran gambar; `None` selama belum diketahui atau bila tidak ada gambar.
    pub(crate) fn format(&self) -> Option<VideoFormat> {
        self.shared.lock().format
    }

    /// Gambar yang sekarang waktunya tampil, bila ada yang baru.
    pub(crate) fn take_frame(&self) -> Option<Vec<u8>> {
        let mut state = self.shared.lock();
        let now = Instant::now();
        state.drop_stale_frames(now);
        let position = state.position(now);
        let (_, pixels) = state.frames.pop_front_if(|(time, _)| *time <= position)?;
        self.shared.room.notify_one();
        Some(pixels)
    }

    /// Sudah ada yang terdengar sejak mulai.
    pub(crate) fn has_played(&self) -> bool {
        self.shared.lock().stepped_at.is_some()
    }

    /// Sedang menunggu data, bukan dijeda.
    pub(crate) fn is_waiting(&self) -> bool {
        let state = self.shared.lock();
        let idle = |at: Instant| at.elapsed() > Duration::from_millis(100);
        state.playing && (state.holding || state.stepped_at.is_none_or(idle))
    }

    pub(crate) fn is_finished(&self) -> bool {
        let state = self.shared.lock();
        state.video_done && state.frames.is_empty() && state.audio_done
    }

    /// File video yang ternyata hanya berisi suara.
    pub(crate) fn is_sound_only(&self) -> bool {
        let state = self.shared.lock();
        state.video_done && state.format.is_none() && !state.silent
    }

    /// Alasan bila tidak ada gambar maupun suara yang bisa diputar.
    pub(crate) fn failure(&self) -> Option<String> {
        let state = self.shared.lock();
        let failed = state.video_done && state.format.is_none() && state.silent;
        failed.then(|| state.log.clone())
    }

    pub(crate) fn device_lost(&self) -> bool {
        self.shared.lock().device_lost
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.room.notify_all();
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn ffmpeg_command(ffmpeg: &Path, url: &str, at: f64, input: &[&str]) -> Command {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-nostats", "-loglevel", "info"])
        .args(["-protocol_whitelist", "http,tcp"])
        .args(["-format_whitelist", FORMATS])
        .args(input)
        .args(["-ss", &format!("{at:.3}"), "-i", url])
        // Proksi sistem tidak boleh melihat isi file.
        .env_remove("http_proxy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn read_video(mut out: impl Read, format: &Receiver<VideoFormat>, shared: &Shared, start: f64) {
    if let Ok(format) = format.recv() {
        let len = format.width as usize * format.height as usize * 4;
        for index in 0u64.. {
            let mut pixels = vec![0; len];
            let time = start + index as f64 / format.fps;
            if out.read_exact(&mut pixels).is_err() || !shared.push_frame(time, pixels) {
                break;
            }
        }
    }
    shared.lock().video_done = true;
}

/// `samples` adalah isi satu potongan, untuk semua kanal.
fn read_audio(mut out: impl Read, chunks: &SyncSender<Vec<f32>>, shared: &Shared, samples: usize) {
    let mut bytes = Vec::new();
    let mut heard = false;
    loop {
        bytes.clear();
        let read = (&mut out).take(samples as u64 * 4).read_to_end(&mut bytes);
        let chunk: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|sample| f32::from_le_bytes(*sample))
            .collect();
        if read.is_err() || chunk.is_empty() || chunks.send(chunk).is_err() {
            break;
        }
        heard = true;
    }
    if !heard {
        shared.lock().silent = true;
    }
}

fn read_log(log: impl io::BufRead, format: Option<Sender<VideoFormat>>, shared: &Shared) {
    let mut format = format;
    let mut in_output = false;
    for line in log.split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        in_output |= line.starts_with("Output #0");
        let mut state = shared.lock();
        if let Some(duration) = parse_duration(line) {
            state.duration = Some(duration);
        } else if in_output
            && let Some(video) = parse_video_format(line)
            && let Some(tx) = format.take()
        {
            state.format = Some(video);
            let _ = tx.send(video);
        }
        if !line.is_empty() {
            line.clone_into(&mut state.log);
        }
    }
}

/// `Duration: 01:02:03.45, start: …` menjadi detik; `N/A` menjadi `None`.
fn parse_duration(line: &str) -> Option<f64> {
    let time = line.strip_prefix("Duration: ")?.split(',').next()?;
    let seconds = time.split(':').try_fold(0.0, |total, part| {
        Some(total * 60.0 + part.parse::<f64>().ok()?)
    })?;
    (seconds > 0.0).then_some(seconds)
}

/// Baris `Stream #0:0: Video: rawvideo …, 1920x1080 [SAR 1:1 …], …, 29.97 fps, …`.
fn parse_video_format(line: &str) -> Option<VideoFormat> {
    let (_, details) = line.split_once("Video: ")?;
    let mut fields = details.split(", ").map(str::trim);
    let (width, height) = fields.find_map(|field| {
        let (width, height) = field.split(' ').next()?.split_once('x')?;
        Some((width.parse().ok()?, height.parse().ok()?))
    })?;
    let fps = fields.find_map(|field| field.strip_suffix(" fps")?.parse().ok())?;
    let sane = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height) && fps > 0.0;
    sane.then_some(VideoFormat { width, height, fps })
}

/// Pengganti perangkat suara: menjalankan jam dan membuang suaranya.
fn run_without_device(mixer: &mut Mixer) {
    let started = Instant::now();
    let mut done = 0;
    while !mixer.shared.lock().closed {
        thread::sleep(Duration::from_millis(10));
        let total = (started.elapsed().as_secs_f64() * mixer.rate) as usize;
        let mut out = vec![0.0; (total - done) * mixer.channels];
        done = total;
        mixer.fill(&mut out, Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_length_and_picture_size_from_the_ffmpeg_log() {
        let log = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'http://127.0.0.1:1/x':\n  \
            Duration: 01:02:03.45, start: 0.000000, bitrate: 12084 kb/s\n  \
            Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), \
            3840x2160 [SAR 1:1 DAR 16:9], 11946 kb/s, 60 fps, 60 tbr, 15360 tbn (default)\n\
            Output #0, rawvideo, to 'pipe:1':\r\n  \
            Stream #0:0(und): Video: rawvideo (BGRA / 0x41524742), bgra(pc, gbr/bt709/bt709, \
            progressive), 1920x1080 [SAR 1:1 DAR 16:9], q=2-31, 1491750 kb/s, 29.97 fps, \
            29.97 tbn (default)\nError submitting a packet\n\n";
        let shared = Shared::default();
        let (tx, rx) = channel();
        read_log(log.as_bytes(), Some(tx), &shared);
        let expected = VideoFormat {
            width: 1920,
            height: 1080,
            fps: 29.97,
        };
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [expected]);
        let state = shared.lock();
        assert_eq!(state.duration, Some(3723.45));
        assert_eq!(state.log, "Error submitting a packet");

        assert_eq!(parse_duration("Duration: N/A, start: 0"), None);
        for size in ["99999x99999", "0x10", "axb"] {
            let line = format!("Stream #0:0: Video: rawvideo, bgra, {size}, 25 fps, 25 tbn");
            assert_eq!(parse_video_format(&line), None);
        }
    }

    fn mixer(state: State) -> (Mixer, SyncSender<Vec<f32>>) {
        let (tx, chunks) = sync_channel(9);
        let shared = Arc::new(Shared::default());
        *shared.lock() = state;
        let mixer = Mixer {
            shared,
            chunks,
            chunk: Vec::new(),
            used: 0,
            channels: 2,
            rate: 10.0,
        };
        (mixer, tx)
    }

    /// Satu detik suara (10 sampel, 2 kanal) per panggilan; hasilnya jam sesudahnya.
    fn second(mixer: &mut Mixer) -> (Vec<f32>, f64) {
        let mut out = vec![9.0; 20];
        mixer.fill(&mut out, Duration::ZERO);
        let clock = mixer.shared.lock().clock;
        (out, clock)
    }

    #[test]
    fn the_clock_only_moves_with_sound_that_is_actually_played() {
        let (mut mixer, tx) = mixer(State {
            volume: 0.5,
            clock: 30.0,
            video_done: true,
            ..State::default()
        });
        tx.send(vec![1.0; 6]).unwrap();
        tx.send(vec![1.0; 24]).unwrap();
        // Dijeda: senyap dan diam di tempat.
        assert_eq!(second(&mut mixer), (vec![0.0; 20], 30.0));
        mixer.shared.lock().playing = true;
        assert_eq!(second(&mut mixer), (vec![0.5; 20], 31.0));
        // Data berikutnya terlambat: sisa setengah detik diputar, lalu menunggu.
        let (out, clock) = second(&mut mixer);
        assert_eq!((out[9], out[10], clock), (0.5, 0.0, 31.5));
        assert_eq!(second(&mut mixer).1, 31.5);
        assert!(!mixer.shared.lock().audio_done);
        // Suara habis: jam tetap berjalan untuk sisa gambar.
        drop(tx);
        assert_eq!(second(&mut mixer), (vec![0.0; 20], 32.5));
        assert!(mixer.shared.lock().audio_done);

        let state = mixer.shared.lock();
        let at = state.stepped_at.unwrap();
        assert_eq!(state.position(at), 31.5);
        assert_eq!(state.position(at + Duration::from_millis(250)), 31.75);
        assert_eq!(state.position(at + Duration::from_secs(9)), 32.5);
    }

    #[test]
    fn sound_waits_for_the_first_pictures_and_for_pictures_far_behind() {
        let (mut mixer, _tx) = mixer(State {
            playing: true,
            holding: true,
            ..State::default()
        });
        let shared = mixer.shared.clone();
        for index in 0..QUEUED_FRAMES {
            assert_eq!(second(&mut mixer).1, 0.0, "gambar ke-{index}");
            assert!(shared.push_frame(index as f64 / 10.0, vec![index as u8]));
        }
        drop(_tx);
        assert_eq!(second(&mut mixer).1, 1.0);
        assert_eq!(second(&mut mixer).1, 2.0);
        // Gambar terakhir di detik 0,3: suara berhenti sampai antrean penuh lagi.
        assert_eq!(second(&mut mixer).1, 2.0);

        let playback = Playback {
            shared: shared.clone(),
            children: Vec::new(),
            _output: None,
        };
        shared.lock().stepped_at = Some(Instant::now() - Duration::from_secs(5));
        // Hanya gambar terbaru yang sudah waktunya yang tampil.
        assert_eq!(playback.take_frame(), Some(vec![3]));
        assert_eq!(playback.take_frame(), None);
        for index in 0..QUEUED_FRAMES {
            assert_eq!(second(&mut mixer).1, 2.0);
            assert!(shared.push_frame(2.5 + index as f64 / 10.0, vec![7]));
        }
        assert_eq!(second(&mut mixer).1, 3.0);
        assert!(!playback.is_finished());
        shared.lock().video_done = true;
        shared.lock().stepped_at = Some(Instant::now() - Duration::from_secs(5));
        assert_eq!(playback.take_frame(), Some(vec![7]));
        assert!(playback.is_finished());

        assert!(playback.is_sound_only());
        shared.lock().format = parse_video_format("Video: rawvideo, 2x2, 25 fps");
        assert!(!playback.is_sound_only());

        // Pemutaran yang ditutup melepas pembaca yang sedang menunggu tempat.
        for _ in 0..QUEUED_FRAMES {
            assert!(shared.push_frame(99.0, Vec::new()));
        }
        let waiting = thread::spawn(move || shared.push_frame(99.0, Vec::new()));
        drop(playback);
        assert!(!waiting.join().unwrap());
    }
}
