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
