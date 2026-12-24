//! Pemutar video dan audio di dalam penampil file.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    MouseMoveEvent, ObjectFit, ParentElement as _, Pixels, Point, Render, RenderImage,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Subscription, Task, Window,
    anchored,
    assets::IconName as LucideIcon,
    base::{POPUP_PRIORITY, layer_priority},
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        slider::{Slider, SliderEvent, SliderState},
        spinner::Spinner,
        v_flex,
    },
    deferred, div, img,
    prelude::FluentBuilder as _,
    px,
};
use image::RgbaImage;
use nusadisk_core::thumbnail::find_ffmpeg_sidecar;
use nusadisk_shared::{TextKey, tr};

use crate::playback::{Playback, Start};
use crate::screen::ScreenOn;
use crate::viewer::render_image;

/// Lompatan tombol ←/→, dalam detik.
const SKIP: f64 = 5.0;
/// Lompatan beruntun digabung; tiap lompatan menjalankan ulang ffmpeg.
const SEEK_DELAY: Duration = Duration::from_millis(150);
/// Menunggu lebih singkat dari ini tidak ditampilkan.
const SHOW_WAITING_AFTER: Duration = Duration::from_millis(400);

/// Pada layar penuh, kontrol menghilang setelah tidak ada gerakan selama ini.
const HIDE_CONTROLS_AFTER: Duration = Duration::from_secs(3);

/// File yang siap dibaca ffmpeg. Membuangnya menutup alamatnya.
pub struct MediaSource {
    pub url: String,
    /// Mengambil kegagalan membaca terakhir, bila ada.
    pub take_error: Box<dyn Fn() -> Option<String>>,
}

pub type OpenMediaFuture = Pin<Box<dyn Future<Output = Result<MediaSource, String>>>>;
/// Menyiapkan file `node_id` untuk diputar tanpa menulisnya ke disk.
pub type OpenMediaSink = Rc<dyn Fn(String) -> OpenMediaFuture>;

pub(crate) struct Player {
    ffmpeg: Option<PathBuf>,
    source: Option<MediaSource>,
    playback: Option<Playback>,
    video: bool,
    image: Option<Arc<RenderImage>>,
    /// Gambar untuk posisi saat ini sudah tampil.
    fresh: bool,
    playing: bool,
    ended: bool,
    ticking: bool,
    /// Detik.
    position: f64,
    duration: Option<f64>,
    muted: bool,
    sound: bool,
    waiting_since: Option<Instant>,
    error: Option<String>,
    /// Terakhir kali pengguna menggerakkan tetikus atau menekan tombol.
    active: Instant,
    pointer: Point<Pixels>,
    seek: Entity<SliderState>,
    seeking: bool,
    volume: Entity<SliderState>,
    /// Jendela sedang tampil, tidak di tray atau diperkecil.
    visible: bool,
    /// Ada selama video diputar di jendela yang tampil.
    screen: Option<ScreenOn>,
    /// Menyiapkan file atau memulai pemutaran; menggantinya membatalkan.
    task: Task<()>,
    _subscriptions: [Subscription; 4],
}

impl Player {
    pub(crate) fn new(
        source: OpenMediaFuture,
        video: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Tekstur GPU tidak ikut terhapus saat gambar dibuang.
        cx.on_release(|this, cx| {
            if let Some(image) = this.image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let seek = cx.new(|_| SliderState::new().max(1.0).step(0.1));
        let volume = cx.new(|_| SliderState::new().max(1.0).step(0.05).default_value(1.0));
        let subscriptions = [
            cx.subscribe_in(&seek, window, |this, _, event, window, cx| match event {
                SliderEvent::Change(_) => {
                    this.seeking = true;
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    this.seeking = false;
                    this.seek_to(value.end().into(), window, cx);
                }
            }),
            cx.subscribe(&volume, |this, _, _: &SliderEvent, cx| {
                this.muted = false;
                this.apply_volume(cx);
            }),
            cx.observe_window_visibility(window, |this, _, window, cx| {
                this.visible = window.is_visible();
                cx.notify();
            }),
            // Setiap perubahan keadaan memanggil `notify`, juga saat jendela tidak digambar.
            cx.observe_self(|this, _| {
                let needed = this.playing && this.video && this.visible;
                if needed != this.screen.is_some() {
                    this.screen = needed.then(ScreenOn::new);
                }
            }),
        ];
        let mut this = Self {
            ffmpeg: find_ffmpeg_sidecar(),
            source: None,
            playback: None,
            video,
            image: None,
            fresh: false,
            playing: true,
            ended: false,
            ticking: false,
            position: 0.0,
            duration: None,
            muted: false,
            sound: true,
            waiting_since: None,
            error: None,
            active: Instant::now(),
            pointer: Point::default(),
            seek,
            seeking: false,
            volume,
            visible: window.is_visible(),
            screen: None,
            task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        if this.ffmpeg.is_none() {
            this.playing = false;
            this.error = Some(tr(cx, TextKey::ViewerPlayerMissing).to_owned());
            return this;
        }
        this.task = cx.spawn_in(window, async move |this, cx| {
            let source = source.await;
            let _ = this.update_in(cx, |this, window, cx| match source {
                Ok(source) => {
                    this.source = Some(source);
                    this.start(Duration::ZERO, window, cx);
                }
                Err(err) => this.fail(&err, cx),
            });
        });
        this
    }

    /// Menghentikan ffmpeg dan menutup file sekarang juga.
    pub(crate) fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = Task::ready(());
        self.playback = None;
        self.source = None;
        self.playing = false;
        self.screen = None;
        self.exit_fullscreen(window);
        if let Some(image) = self.image.take() {
            cx.drop_image(image, Some(window));
        }
    }

    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window) {
        if self.video && !self.exit_fullscreen(window) {
            window.toggle_fullscreen();
        }
    }

    /// `false` bila memang tidak sedang layar penuh.
    pub(crate) fn exit_fullscreen(&mut self, window: &mut Window) -> bool {
        let fullscreen = window.is_fullscreen();
        if fullscreen {
            window.toggle_fullscreen();
        }
        fullscreen
    }

    /// Menampilkan kontrol lagi setelah pengguna berbuat sesuatu.
    pub(crate) fn wake(&mut self, cx: &mut Context<Self>) {
        let hidden = !self.shows_controls();
        self.active = Instant::now();
        if hidden {
            cx.notify();
        }
    }

    /// Selama diputar, penunjuk waktu memicu gambar ulang yang menyembunyikannya.
    fn shows_controls(&self) -> bool {
        !self.playing
            || self.seeking
            || self.error.is_some()
            || self.active.elapsed() < HIDE_CONTROLS_AFTER
    }

    fn fail(&mut self, err: &str, cx: &mut Context<Self>) {
        self.error = Some(format!("{} {err}", tr(cx, TextKey::ViewerLoadError)));
        self.playing = false;
        cx.notify();
    }

    /// Memutar mulai dari `position`, menggantikan pemutaran yang berjalan.
    fn start(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.playback.take() {
            old.set_playing(false);
            cx.background_spawn(async move { drop(old) }).detach();
        }
        let (Some(source), Some(ffmpeg)) = (&self.source, self.ffmpeg.clone()) else {
            return;
        };
        let _ = (source.take_error)();
        let url = source.url.clone();
        let start = Start {
            at: self.position,
            video: self.video,
            playing: self.playing,
            volume: self.gain(cx),
            sound: self.sound,
        };
        self.fresh = false;
        self.ended = false;
        self.error = None;
        self.waiting_since = None;
        cx.notify();
        self.task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let playback = cx
                .background_spawn(async move { Playback::start(&ffmpeg, &url, start) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match playback {
                Ok(playback) => {
                    // Mungkin diubah selama ffmpeg dimulai.
                    playback.set_playing(this.playing);
                    playback.set_volume(this.gain(cx));
                    this.playback = Some(playback);
                    this.keep_ticking(window, cx);
                }
                Err(err) => this.fail(&err.to_string(), cx),
            });
        });
    }

    fn keep_ticking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needed = self.playing || (self.video && !self.fresh);
        if !needed || self.ticking || self.playback.is_none() {
            return;
        }
        self.ticking = true;
        // Lemah: pemutar yang sudah ditutup tidak boleh terus hidup lewat antrean ini.
        let this = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.ticking = false;
                this.tick(window, cx);
                this.keep_ticking(window, cx);
            });
        });
    }

    /// Dipanggil tiap kali layar digambar; hanya menggambar ulang bila ada yang berubah.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(playback) = &self.playback else {
            return;
        };
        if let Some(pixels) = playback.take_frame()
            && let Some(format) = playback.format()
            && let Some(buffer) = RgbaImage::from_raw(format.width, format.height, pixels)
        {
            self.fresh = true;
            if let Some(old) = self.image.replace(render_image(buffer)) {
                cx.drop_image(old, Some(window));
            }
            cx.notify();
        }

        if self.video && playback.is_sound_only() {
            self.video = false;
            cx.notify();
        }

        let was_waiting = self.is_waiting();
        self.waiting_since = playback
            .is_waiting()
            .then(|| self.waiting_since.unwrap_or_else(Instant::now));
        let duration = playback.duration().or(self.duration);
        let resized = duration != self.duration;
        if resized {
            self.duration = duration;
            if let Some(duration) = duration {
                // Langkah yang halus untuk klip pendek, satu detik untuk film.
                let step = (duration / 1000.0).clamp(0.05, 1.0);
                self.seek.update(cx, |seek, cx| {
                    seek.set_max(duration as f32, window, cx);
                    seek.set_step(step as f32, window, cx);
                });
            }
        }
        let (failure, finished) = (playback.failure(), playback.is_finished());
        let lost = playback.device_lost();
        let position = playback.position().max(0.0);
        // Dua kali per detik cukup untuk penunjuk waktu.
        let moved = (position * 2.0) as i64 != (self.position * 2.0) as i64;
        self.position = position;
        if (moved || resized) && !self.seeking {
            self.show_position(window, cx);
        }

        if let Some(log) = failure {
            let err = self.source.as_ref().and_then(|s| (s.take_error)());
            self.playback = None;
            self.fail(&err.unwrap_or(log), cx);
        } else if finished {
            self.playback = None;
            self.playing = false;
            if let Some(err) = self.source.as_ref().and_then(|s| (s.take_error)()) {
                self.fail(&err, cx);
            } else {
                self.ended = true;
                self.position = self.duration.unwrap_or(self.position);
                self.show_position(window, cx);
            }
        } else if lost {
            // Perangkat dicabut: pindah ke perangkat bawaan yang baru. Bila yang baru
            // pun langsung gagal, putar tanpa suara.
            self.sound = self.playback.as_ref().is_some_and(Playback::has_played);
            self.start(Duration::ZERO, window, cx);
        }
        if was_waiting != self.is_waiting() {
            cx.notify();
        }
    }

    fn show_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let position = self.position as f32;
        self.seek
            .update(cx, |seek, cx| seek.set_value(position, window, cx));
        cx.notify();
    }

    fn is_waiting(&self) -> bool {
        self.waiting_since
            .is_some_and(|since| since.elapsed() > SHOW_WAITING_AFTER)
    }

    pub(crate) fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.is_none() {
            return;
        }
        self.playing = !self.playing;
        if self.ended {
            self.position = 0.0;
        }
        if let Some(playback) = &self.playback {
            playback.set_playing(self.playing);
            self.keep_ticking(window, cx);
        } else if self.ended || self.error.is_some() {
            self.start(Duration::ZERO, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn skip(&mut self, step: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.seek_to(self.position + step * SKIP, window, cx);
    }

    fn seek_to(&mut self, position: f64, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.is_none() {
            return;
        }
        // Sedikit sebelum akhir, supaya masih ada gambar yang bisa tampil.
        let end = self.duration.map_or(f64::MAX, |d| (d - 0.5).max(0.0));
        self.position = position.clamp(0.0, end);
        self.show_position(window, cx);
        self.start(SEEK_DELAY, window, cx);
    }

    /// Telinga menangkap volume secara logaritmik; kuadrat mendekatinya.
    fn gain(&self, cx: &Context<Self>) -> f32 {
        let volume = self.volume.read(cx).value().end();
        if self.muted { 0.0 } else { volume * volume }
    }

    fn apply_volume(&mut self, cx: &mut Context<Self>) {
        if let Some(playback) = &self.playback {
            playback.set_volume(self.gain(cx));
        }
        cx.notify();
    }

    fn render_stage(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let loading = self.error.is_none() && !self.ended && self.playback.is_none();
        let first = self.playing && self.video && self.image.is_none();
        let muted = cx.theme().muted_foreground;
        let message = self.error.clone().map(|error| {
            let color = cx.theme().danger;
            div()
                .debug_selector(|| "player-error".to_owned())
                .max_w(px(460.0))
                .p_4()
                .rounded(cx.theme().radius)
                .bg(cx.theme().popover)
                .text_sm()
                .text_center()
                .text_color(color)
                .child(error)
                .into_any_element()
        });
        let spinner = (loading || first || self.is_waiting()).then(|| {
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .bg(cx.theme().popover)
                .text_sm()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(tr(cx, TextKey::ViewerLoading))
                .into_any_element()
        });
        let overlay = message.or(spinner);
        div()
            .id("player-stage")
            .debug_selector(|| "player-stage".to_owned())
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .map(|stage| match self.video {
                true => stage.bg(gpui_kit::black()),
                false => stage
                    .bg(cx.theme().muted)
                    .children(overlay.is_none().then(|| {
                        Icon::new(LucideIcon::Music)
                            .size(px(96.0))
                            .text_color(muted)
                    })),
            })
            .children(self.image.clone().map(|image| {
                img(image)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Contain)
            }))
            .children(overlay.map(|overlay| {
                h_flex()
                    .absolute()
                    .inset_0()
                    .justify_center()
                    .child(overlay)
            }))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                // Klik kedua dari klik ganda sekaligus membatalkan jeda klik pertama.
                this.toggle(window, cx);
                if event.click_count() == 2 {
                    this.toggle_fullscreen(window);
                }
            }))
    }

    fn render_controls(
        &self,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let button = |id: &'static str, icon, label| {
            Button::new(id)
                .debug_selector(move || id.to_owned())
                .small()
                .ghost()
                .cursor_pointer()
                .icon(Icon::new(icon))
                .tooltip(tr(cx, label))
                .accessibility_label(tr(cx, label))
        };
        let (play_icon, play_label) = match self.playing {
            true => (LucideIcon::Pause, TextKey::ViewerPause),
            false => (LucideIcon::Play, TextKey::ViewerPlay),
        };
        let (volume_icon, volume_label) = match self.muted {
            true => (LucideIcon::VolumeX, TextKey::ViewerUnmute),
            false => (LucideIcon::Volume2, TextKey::ViewerMute),
        };
        let (screen_icon, screen_label) = match fullscreen {
            true => (LucideIcon::Minimize, TextKey::ViewerExitFullscreen),
            false => (LucideIcon::Maximize, TextKey::ViewerFullscreen),
        };
        let position = match self.seeking {
            true => self.seek.read(cx).value().end().into(),
            false => self.position,
        };
        let duration = self.duration.map_or("--:--".to_owned(), format_time);
        h_flex()
            .w_full()
            .flex_none()
            // Ruang untuk pegangan volume di ujung kanan.
            .pr_2()
            .gap_3()
            .items_center()
            .child(
                button("player-toggle", play_icon, play_label)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
            )
            .child(
                div()
                    .debug_selector(|| "player-time".to_owned())
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{} / {duration}", format_time(position))),
            )
            .child(
                div()
                    .debug_selector(|| "player-seek".to_owned())
                    .flex_1()
                    .child(
                        Slider::new(&self.seek)
                            .disabled(self.duration.is_none())
                            .accessibility_label(tr(cx, TextKey::ViewerSeek)),
                    ),
            )
            .child(
                button("player-mute", volume_icon, volume_label).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.muted = !this.muted;
                        this.apply_volume(cx);
                    },
                )),
            )
            .child(
                div()
                    .debug_selector(|| "player-volume".to_owned())
                    .w(px(96.0))
                    .flex_none()
                    .child(
                        Slider::new(&self.volume)
                            .accessibility_label(tr(cx, TextKey::ViewerVolume)),
                    ),
            )
            .children(self.video.then(|| {
                button("player-fullscreen", screen_icon, screen_label)
                    .on_click(cx.listener(|this, _, window, _| this.toggle_fullscreen(window)))
            }))
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fullscreen = window.is_fullscreen();
        let stage = self.render_stage(cx);
        let controls = self.render_controls(fullscreen, cx);
        if !fullscreen {
            return v_flex()
                .size_full()
                .gap_2()
                .child(stage)
                .child(controls)
                .into_any_element();
        }
        // Digambar di atas dialog, karena dialog selalu menyisakan tepi. Tanpa
        // prioritas ini gambarnya tertutup dialog, walau kliknya tetap diterima.
        let screen = window.viewport_size();
        let bar = div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .px_4()
            .py_3()
            .bg(cx.theme().popover.opacity(0.9))
            // Tidak dibuang dari susunan, supaya fokus papan ketik tidak hilang.
            .when(!self.shows_controls(), |bar| bar.opacity(0.0))
            .child(controls);
        deferred(
            anchored().position(Point::default()).child(
                v_flex()
                    .w(screen.width)
                    .h(screen.height)
                    .occlude()
                    .relative()
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        // Windows juga mengirimnya saat tetikus diam.
                        if this.pointer != event.position {
                            this.pointer = event.position;
                            this.wake(cx);
                        }
                    }))
                    .child(stage)
                    .child(bar),
            ),
        )
        .priority(layer_priority(POPUP_PRIORITY))
        .into_any_element()
    }
}

/// `75.9` menjadi `1:15`, `3675.0` menjadi `1:01:15`.
fn format_time(seconds: f64) -> String {
    let total = seconds as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui_kit::{AppContext as _, WindowVisibility};

    use super::{Player, format_time};
    use crate::screen::is_held;

    #[gpui_kit::test]
    fn screen_stays_on_only_while_a_video_is_playing(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let cx = cx.add_empty_window();
        let open = |video, cx: &mut gpui_kit::VisualTestContext| {
            let player = cx.update(|window, cx| {
                let never = Box::pin(std::future::pending());
                cx.new(|cx| Player::new(never, video, window, cx))
            });
            // Tidak bergantung pada ada tidaknya ffmpeg di komputer ini.
            player.update(cx, |player, cx| {
                player.ffmpeg = Some(PathBuf::from("ffmpeg"));
                player.error = None;
                player.playing = true;
                cx.notify();
            });
            player
        };

        let audio = open(false, cx);
        assert!(!is_held(), "audio tidak butuh layar");
        drop(audio);

        let video = open(true, cx);
        assert!(is_held());
        video.update(cx, |player, cx| {
            player.playing = false;
            cx.notify();
        });
        assert!(!is_held(), "dijeda");
        video.update(cx, |player, cx| {
            player.playing = true;
            cx.notify();
        });
        assert!(is_held(), "dilanjutkan");
        cx.simulate_visibility_change(WindowVisibility::Hidden);
        assert!(!is_held(), "disembunyikan ke tray");
        cx.simulate_visibility_change(WindowVisibility::Visible);
        assert!(is_held(), "ditampilkan lagi");
        video.update(cx, |player, cx| player.fail("putus", cx));
        assert!(!is_held(), "gagal");

        // Pemutar lama yang terlambat dilepas tidak mematikan milik yang baru.
        let old = open(true, cx);
        let new = open(true, cx);
        drop(old);
        cx.run_until_parked();
        assert!(is_held());
        cx.update(|window, cx| new.update(cx, |player, cx| player.stop(window, cx)));
        assert!(!is_held(), "ditutup");
    }

    #[test]
    fn formats_time_like_a_media_player() {
        for (seconds, text) in [
            (0.0, "0:00"),
            (75.9, "1:15"),
            (3599.0, "59:59"),
            (3675.0, "1:01:15"),
        ] {
            assert_eq!(format_time(seconds), text);
        }
    }
}
