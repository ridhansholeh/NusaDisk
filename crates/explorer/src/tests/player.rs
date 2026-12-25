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
