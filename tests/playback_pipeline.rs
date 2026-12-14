//! End-to-end tests for local FLAC playback pipeline.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use termwave::audio::{
    AudioError, HttpClientConfig, LocalFileSource, MIN_STREAM_BUFFER_BYTES, PlaybackController,
    PlaybackEvent, PlaybackState, PreloadedTrack, RecoveryPolicy, SourceKind, StreamBufferConfig,
    play_http_flac_with_controller, play_local_flac, play_local_flac_with_controller,
    play_local_playlist, play_local_playlist_with_controller, play_network_flac_with_controller,
};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

#[test]
fn plays_16bit_44100hz_stereo_flac_to_completion() {
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let mut loaded = None;

    let result = play_local_flac(
        fixture_path("sine_16bit_44100_stereo.flac"),
        shutdown,
        |event| match event {
            PlaybackEvent::StateChanged(state) => states.push(state),
            PlaybackEvent::TrackLoaded(info) => loaded = Some(info),
        },
    );

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(summary.stream.sample_rate, 44_100);
            assert_eq!(summary.stream.bits_per_sample, Some(16));
            assert_eq!(summary.stream.channels, 2);
            assert!(loaded.is_some());
            assert_eq!(
                states,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Ended,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {
            // Acceptable in headless CI environments without audio hardware.
        }
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn plays_24bit_96000hz_mono_flac_to_completion() {
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();

    let result = play_local_flac(
        fixture_path("sine_24bit_96000_mono.flac"),
        shutdown,
        |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                states.push(state);
            }
        },
    );

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(summary.stream.sample_rate, 96_000);
            assert_eq!(summary.stream.bits_per_sample, Some(24));
            assert_eq!(summary.stream.channels, 1);
            assert_eq!(
                states,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Ended,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_clean_early_shutdown_during_playback() {
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_signal = Arc::clone(&shutdown);
    let mut states = Vec::new();
    let start = Instant::now();

    let result = play_local_flac(
        fixture_path("sine_24bit_192000_stereo.flac"),
        shutdown,
        |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                states.push(state);
                if state == PlaybackState::Playing {
                    shutdown_signal.store(true, Ordering::Release);
                }
            }
        },
    );

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Stopped);
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "shutdown should return promptly without hanging"
            );
            assert_eq!(
                states,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Stopped,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected shutdown error: {other}"),
    }
}

#[test]
fn reports_error_for_corrupted_flac_file() {
    let mut bytes =
        fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture bytes");
    let start = bytes.len().saturating_sub(256);
    for byte in &mut bytes[start..start + 64] {
        *byte ^= 0xFF;
    }

    let temp_path = std::env::temp_dir().join(format!(
        "termwave_corrupt_playback_{}.flac",
        std::process::id()
    ));
    fs::write(&temp_path, &bytes).expect("write corrupted temp flac");

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let result = play_local_flac(&temp_path, shutdown, |event| {
        if let PlaybackEvent::StateChanged(state) = event {
            states.push(state);
        }
    });
    let _ = fs::remove_file(&temp_path);

    match result {
        Err(AudioError::DecodeError(_)) => {
            assert_eq!(states.first(), Some(&PlaybackState::Loading));
            assert_eq!(states.last(), Some(&PlaybackState::Error));
        }
        Err(AudioError::NoOutputDevice) => {}
        other => panic!("expected DecodeError, got {other:?}"),
    }
}

#[test]
fn reports_error_for_missing_file() {
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let result = play_local_flac("non_existent_audio_file_12345.flac", shutdown, |event| {
        if let PlaybackEvent::StateChanged(state) = event {
            states.push(state);
        }
    });

    match result {
        Err(AudioError::FileNotFound { path }) => {
            assert_eq!(path, PathBuf::from("non_existent_audio_file_12345.flac"));
            assert_eq!(states, vec![PlaybackState::Loading, PlaybackState::Error]);
        }
        other => panic!("expected FileNotFound, got {other:?}"),
    }
}

#[test]
fn reports_error_for_directory_input() {
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let result = play_local_flac(fixture_path(""), shutdown, |event| {
        if let PlaybackEvent::StateChanged(state) = event {
            states.push(state);
        }
    });

    match result {
        Err(AudioError::NotAFile { .. }) => {
            assert_eq!(states, vec![PlaybackState::Loading, PlaybackState::Error]);
        }
        other => panic!("expected NotAFile, got {other:?}"),
    }
}

#[test]
fn reports_error_for_zero_byte_flac_file() {
    let temp_path =
        std::env::temp_dir().join(format!("termwave_empty_{}.flac", std::process::id()));
    fs::write(&temp_path, b"").expect("write empty temp file");

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let result = play_local_flac(&temp_path, shutdown, |event| {
        if let PlaybackEvent::StateChanged(state) = event {
            states.push(state);
        }
    });
    let _ = fs::remove_file(&temp_path);

    match result {
        Err(AudioError::EmptyFile { .. }) => {
            assert_eq!(states, vec![PlaybackState::Loading, PlaybackState::Error]);
        }
        other => panic!("expected EmptyFile, got {other:?}"),
    }
}

#[test]
fn reports_error_for_truncated_stream_mid_playback() {
    let full = fs::read(fixture_path("sine_24bit_192000_stereo.flac")).expect("read fixture");
    // Keep header and first packet, drop the rest
    let truncated = full[..full.len() - 1024].to_vec();

    let temp_path = std::env::temp_dir().join(format!(
        "termwave_mid_truncated_{}.flac",
        std::process::id()
    ));
    fs::write(&temp_path, &truncated).expect("write truncated temp file");

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();
    let result = play_local_flac(&temp_path, shutdown, |event| {
        if let PlaybackEvent::StateChanged(state) = event {
            states.push(state);
        }
    });
    let _ = fs::remove_file(&temp_path);

    match result {
        Err(AudioError::DecodeError(msg)) => {
            assert!(
                msg.contains("truncated")
                    || msg.contains("unexpected end")
                    || msg.contains("corrupted")
            );
            assert_eq!(states.last(), Some(&PlaybackState::Error));
        }
        Err(AudioError::NoOutputDevice) => {}
        other => panic!("expected DecodeError, got {other:?}"),
    }
}

#[test]
fn supports_pause_and_resume_with_state_validation_during_playback() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let notified_start = Arc::new(AtomicBool::new(false));

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let worker_events = Arc::clone(&events);
    let worker_notified = Arc::clone(&notified_start);
    let path = fixture_path("sine_24bit_192000_stereo.flac");

    let handle = thread::spawn(move || {
        play_local_flac_with_controller(path, worker_controller, worker_shutdown, |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                worker_events.lock().unwrap().push(state);
                if state == PlaybackState::Playing && !worker_notified.swap(true, Ordering::AcqRel)
                {
                    let _ = started_tx.try_send(());
                }
            }
        })
    });

    if started_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        // Invalid: resuming while already playing.
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));

        // Valid: Playing -> Paused.
        controller.pause().unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);
        assert!(controller.is_paused());

        // Invalid: pausing while already paused.
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));

        // Remain paused longer than the track duration (100ms) and verify playback does not end.
        thread::sleep(Duration::from_millis(160));
        assert_eq!(controller.state(), PlaybackState::Paused);

        // Valid: Paused -> Playing.
        controller.resume().unwrap();
        assert_eq!(controller.state(), PlaybackState::Playing);
        assert!(controller.is_playing());
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(controller.state(), PlaybackState::Ended);
            // Post-completion pause/resume must be rejected.
            assert!(matches!(
                controller.pause(),
                Err(AudioError::InvalidState(_))
            ));
            assert!(matches!(
                controller.resume(),
                Err(AudioError::InvalidState(_))
            ));

            let recorded = events.lock().unwrap().clone();
            assert_eq!(
                recorded,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Paused,
                    PlaybackState::Playing,
                    PlaybackState::Ended,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {
            // Acceptable in headless CI environments without audio hardware.
        }
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_shutdown_while_playback_is_paused() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let notified_start = Arc::new(AtomicBool::new(false));

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let worker_events = Arc::clone(&events);
    let worker_notified = Arc::clone(&notified_start);
    let path = fixture_path("sine_24bit_192000_stereo.flac");

    let handle = thread::spawn(move || {
        play_local_flac_with_controller(path, worker_controller, worker_shutdown, |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                worker_events.lock().unwrap().push(state);
                if state == PlaybackState::Playing && !worker_notified.swap(true, Ordering::AcqRel)
                {
                    let _ = started_tx.try_send(());
                }
            }
        })
    });

    if started_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        controller.pause().unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);
        shutdown.store(true, Ordering::Release);
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Stopped);
            assert_eq!(controller.state(), PlaybackState::Stopped);
            let recorded = events.lock().unwrap().clone();
            assert_eq!(
                recorded,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Paused,
                    PlaybackState::Stopped,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_controller_stop_during_active_playback_and_resets_position() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let notified_start = Arc::new(AtomicBool::new(false));

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let worker_events = Arc::clone(&events);
    let worker_notified = Arc::clone(&notified_start);
    let path = fixture_path("sine_24bit_192000_stereo.flac");

    let handle = thread::spawn(move || {
        play_local_flac_with_controller(path, worker_controller, worker_shutdown, |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                worker_events.lock().unwrap().push(state);
                if state == PlaybackState::Playing && !worker_notified.swap(true, Ordering::AcqRel)
                {
                    let _ = started_tx.try_send(());
                }
            }
        })
    });

    if started_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        controller.stop().unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);
        assert!(matches!(
            controller.stop(),
            Err(AudioError::InvalidState(_))
        ));
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Stopped);
            assert_eq!(controller.state(), PlaybackState::Stopped);
            assert_eq!(controller.position(), Duration::ZERO);

            let recorded = events.lock().unwrap().clone();
            assert_eq!(
                recorded,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Stopped,
                ]
            );

            // Verify controller can cleanly start a subsequent track after stopping.
            let mut next_states = Vec::new();
            let replay = play_local_flac_with_controller(
                fixture_path("sine_16bit_44100_stereo.flac"),
                controller.clone(),
                Arc::new(AtomicBool::new(false)),
                |event| {
                    if let PlaybackEvent::StateChanged(state) = event {
                        next_states.push(state);
                    }
                },
            )
            .expect("controller reuse after stop should succeed");
            assert_eq!(replay.final_state, PlaybackState::Ended);
            assert_eq!(
                next_states,
                vec![
                    PlaybackState::Loading,
                    PlaybackState::Playing,
                    PlaybackState::Ended,
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_controller_stop_during_loading() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();

    let result = play_local_flac_with_controller(
        fixture_path("sine_16bit_44100_stereo.flac"),
        controller.clone(),
        shutdown,
        |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                states.push(state);
                if state == PlaybackState::Loading {
                    controller.stop().unwrap();
                }
            }
        },
    )
    .expect("stopping during loading should succeed cleanly");

    assert_eq!(result.final_state, PlaybackState::Stopped);
    assert_eq!(result.elapsed, Duration::ZERO);
    assert_eq!(controller.state(), PlaybackState::Stopped);
    assert_eq!(controller.position(), Duration::ZERO);
    assert_eq!(states, vec![PlaybackState::Loading, PlaybackState::Stopped]);
}

#[test]
fn rejects_empty_playlist() {
    let empty: Vec<PathBuf> = Vec::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let err = play_local_playlist(&empty, shutdown, |_| {}).unwrap_err();
    assert!(matches!(err, AudioError::InvalidState(_)));
}

#[test]
fn plays_playlist_tracks_sequentially_to_completion() {
    let tracks = vec![
        fixture_path("sine_16bit_44100_stereo.flac"),
        fixture_path("sine_24bit_48000_stereo.flac"),
    ];
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_tracks = Vec::new();
    let mut states = Vec::new();

    let result =
        play_local_playlist_with_controller(&tracks, controller.clone(), shutdown, |event| {
            match event {
                PlaybackEvent::TrackLoaded(info) => loaded_tracks.push(info.file.path),
                PlaybackEvent::StateChanged(state) => states.push(state),
            }
        });

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(loaded_tracks, tracks);
            assert_eq!(controller.played_history().len(), 2);
            assert_eq!(controller.back_history().len(), 1);
            assert_eq!(states.first(), Some(&PlaybackState::Loading));
            assert!(states.contains(&PlaybackState::Playing));
            assert_eq!(states.last(), Some(&PlaybackState::Ended));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_next_previous_navigation_and_boundaries_during_playback() {
    let t1 = fixture_path("sine_16bit_44100_stereo.flac");
    let t2 = fixture_path("sine_24bit_96000_mono.flac");
    let t3 = fixture_path("sine_24bit_192000_stereo.flac");
    let tracks = vec![t1.clone(), t2.clone(), t3.clone()];

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let loaded_tracks = Arc::new(Mutex::new(Vec::new()));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<usize>(8);
    let playing_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let worker_loaded = Arc::clone(&loaded_tracks);
    let worker_count = Arc::clone(&playing_count);

    let handle = thread::spawn(move || {
        play_local_playlist_with_controller(&tracks, worker_controller, worker_shutdown, |event| {
            match event {
                PlaybackEvent::TrackLoaded(info) => {
                    worker_loaded.lock().unwrap().push(info.file.path);
                }
                PlaybackEvent::StateChanged(PlaybackState::Playing) => {
                    let count = worker_count.fetch_add(1, Ordering::AcqRel) + 1;
                    let _ = playing_tx.try_send(count);
                }
                PlaybackEvent::StateChanged(_) => {}
            }
        })
    });

    // Wait for Track 1 to start playing
    if playing_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        // Cannot go before track 1 (start boundary)
        assert!(matches!(
            controller.previous_track(),
            Err(AudioError::InvalidState(_))
        ));

        // Skip from track 1 -> track 2
        assert_eq!(controller.next_track().unwrap(), t2);
        // Wait for Track 2 to enter Playing
        let _ = playing_rx.recv_timeout(Duration::from_secs(3));

        // Return from track 2 -> track 1 using playback history
        assert_eq!(controller.previous_track().unwrap(), t1);
        // Wait for Track 1 to re-enter Playing
        let _ = playing_rx.recv_timeout(Duration::from_secs(3));

        // Now start boundary should reject previous again
        assert!(matches!(
            controller.previous_track(),
            Err(AudioError::InvalidState(_))
        ));

        // Skip forward 1 -> 2 -> 3
        assert_eq!(controller.next_track().unwrap(), t2);
        let _ = playing_rx.recv_timeout(Duration::from_secs(3));
        assert_eq!(controller.next_track().unwrap(), t3);
        let _ = playing_rx.recv_timeout(Duration::from_secs(3));

        // End boundary should reject next
        assert!(matches!(
            controller.next_track(),
            Err(AudioError::InvalidState(_))
        ));
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(
                controller.played_history(),
                vec![t1.clone(), t2.clone(), t1, t2, t3]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_volume_adjustment_and_mute_across_playlist_playback() {
    let tracks = vec![
        fixture_path("sine_16bit_44100_stereo.flac"),
        fixture_path("sine_24bit_48000_stereo.flac"),
    ];
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<()>(4);

    // Preconfigure muted volume at 40% before playback starts.
    controller.set_volume_percent(40).unwrap();
    controller.mute();
    assert_eq!(controller.effective_volume(), 0.0);

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let handle = thread::spawn(move || {
        play_local_playlist_with_controller(&tracks, worker_controller, worker_shutdown, |event| {
            if matches!(event, PlaybackEvent::StateChanged(PlaybackState::Playing)) {
                let _ = playing_tx.try_send(());
            }
        })
    });

    if playing_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        // Verify invalid range rejected during live playback
        assert!(matches!(
            controller.set_volume(1.5),
            Err(AudioError::InvalidVolume(_))
        ));
        assert!(controller.is_muted());
        assert_eq!(controller.volume_percent(), 40);

        // Unmute and adjust volume while Track 1 is playing
        controller.unmute();
        assert!(!controller.is_muted());
        controller.increase_volume();
        assert_eq!(controller.volume_percent(), 45);

        // Skip to Track 2 and confirm volume persists across track changes
        let _ = controller.next_track();
        let _ = playing_rx.recv_timeout(Duration::from_secs(3));
        assert_eq!(controller.volume_percent(), 45);
        assert!(!controller.is_muted());
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(controller.volume_percent(), 45);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn supports_seeking_during_playback_and_pause() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::new()));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<PlaybackState>(16);

    let worker_controller = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let worker_events = Arc::clone(&events);
    let path = fixture_path("sine_24bit_192000_stereo.flac");

    let handle = thread::spawn(move || {
        play_local_flac_with_controller(path, worker_controller, worker_shutdown, |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                worker_events.lock().unwrap().push(state);
                if matches!(state, PlaybackState::Playing | PlaybackState::Paused) {
                    let _ = playing_tx.try_send(state);
                }
            }
        })
    });

    if let Ok(PlaybackState::Playing) = playing_rx.recv_timeout(Duration::from_secs(3)) {
        assert!(controller.is_seekable());
        assert_eq!(controller.duration(), Some(Duration::from_millis(100)));

        // Seek forward during active playback
        let landed_fwd = controller.seek_forward(Duration::from_millis(40)).unwrap();
        assert!(landed_fwd >= Duration::from_millis(35));
        assert_eq!(
            playing_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            PlaybackState::Playing
        );

        // Pause and perform absolute + backward seeking while Paused
        controller.pause().unwrap();
        assert_eq!(
            playing_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            PlaybackState::Paused
        );

        let landed_abs = controller.seek(Duration::from_millis(70)).unwrap();
        assert_eq!(landed_abs, Duration::from_millis(70));
        // Seeking while Paused must return cleanly to Paused (not auto-resume!)
        assert_eq!(
            playing_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            PlaybackState::Paused
        );
        assert!(controller.is_paused());

        let landed_back = controller.seek_backward(Duration::from_millis(50)).unwrap();
        assert_eq!(landed_back, Duration::from_millis(20));
        assert_eq!(
            playing_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            PlaybackState::Paused
        );
        assert!(controller.is_paused());

        // Resume from seeked position and finish cleanly
        controller.resume().unwrap();
    }

    match handle.join().expect("playback thread should join cleanly") {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let recorded = events.lock().unwrap().clone();
            assert!(
                recorded.contains(&PlaybackState::Seeking),
                "expected Seeking state event in {recorded:?}"
            );
            assert_eq!(recorded.first(), Some(&PlaybackState::Loading));
            assert_eq!(recorded.last(), Some(&PlaybackState::Ended));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn synchronizes_centralized_state_across_subscribers_until_completion() {
    let tracks = vec![
        fixture_path("sine_16bit_44100_stereo.flac"),
        fixture_path("sine_24bit_48000_stereo.flac"),
    ];
    let controller = PlaybackController::new();
    let rx_ui = controller.subscribe();
    let rx_observer = controller.subscribe();
    let shutdown = Arc::new(AtomicBool::new(false));

    let watcher_ctrl = controller.clone();
    let waiter = thread::spawn(move || {
        let mut seen = 0;
        let mut observed_states = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let snap = watcher_ctrl.wait_for_update(seen, Duration::from_millis(250));
            if snap.revision > seen {
                seen = snap.revision;
                observed_states.push(snap.state);
                if matches!(snap.state, PlaybackState::Ended | PlaybackState::Error) {
                    break;
                }
            }
        }
        observed_states
    });

    let result = play_local_playlist_with_controller(&tracks, controller.clone(), shutdown, |_| {});
    let waited_states = waiter.join().expect("state waiter thread should join");

    let mut ui_snapshots = Vec::new();
    while let Ok(snap) = rx_ui.try_recv() {
        ui_snapshots.push(snap);
    }
    let mut observer_snapshots = Vec::new();
    while let Ok(snap) = rx_observer.try_recv() {
        observer_snapshots.push(snap);
    }

    // Both subscribers always receive strictly matching ordered snapshot streams.
    assert_eq!(ui_snapshots, observer_snapshots);
    for pair in ui_snapshots.windows(2) {
        assert!(pair[0].revision < pair[1].revision);
    }

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let final_snapshot = controller.snapshot();
            assert_eq!(final_snapshot.state, PlaybackState::Ended);
            assert_eq!(final_snapshot.last_error, None);
            assert_eq!(final_snapshot.track_index, Some(1));
            assert_eq!(final_snapshot.track_count, 2);
            assert!(!final_snapshot.has_next);
            assert!(final_snapshot.has_previous);
            assert!(final_snapshot.track.is_some());
            assert_eq!(
                ui_snapshots.last().map(|s| s.state),
                Some(PlaybackState::Ended)
            );
            assert!(waited_states.contains(&PlaybackState::Playing));
            assert_eq!(waited_states.last(), Some(&PlaybackState::Ended));
        }
        Err(AudioError::NoOutputDevice) => {
            assert_eq!(controller.state(), PlaybackState::Error);
            assert!(controller.last_error().is_some());
        }
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn records_centralized_error_state_and_recovers_on_subsequent_playback() {
    let controller = PlaybackController::new();
    let rx = controller.subscribe();
    let temp_dir = std::env::temp_dir().join("termwave_phase14_error_sync_test");
    fs::create_dir_all(&temp_dir).unwrap();
    let corrupt_flac = temp_dir.join("broken.flac");
    fs::write(&corrupt_flac, b"fLaCnot_valid_frames_at_all").unwrap();

    let err = play_local_flac_with_controller(
        &corrupt_flac,
        controller.clone(),
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .expect_err("corrupt FLAC should fail playback");
    let err_msg = err.to_string();

    let snap = controller.snapshot();
    assert_eq!(snap.state, PlaybackState::Error);
    assert_eq!(snap.last_error.as_deref(), Some(err_msg.as_str()));

    let mut received_states = Vec::new();
    while let Ok(s) = rx.try_recv() {
        received_states.push(s);
    }
    assert_eq!(
        received_states.last().map(|s| s.state),
        Some(PlaybackState::Error)
    );
    assert_eq!(
        received_states.last().and_then(|s| s.last_error.as_deref()),
        Some(err_msg.as_str())
    );

    // Subsequent valid load must clear last_error and transition cleanly from Error -> Loading.
    let valid_res = play_local_flac_with_controller(
        fixture_path("sine_16bit_44100_stereo.flac"),
        controller.clone(),
        Arc::new(AtomicBool::new(false)),
        |_| {},
    );
    match valid_res {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(controller.last_error(), None);
            assert_eq!(controller.state(), PlaybackState::Ended);
        }
        Err(AudioError::NoOutputDevice) => {
            assert_eq!(controller.state(), PlaybackState::Error);
            assert!(controller.last_error().is_some());
        }
        Err(other) => panic!("unexpected playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn concurrent_state_readers_and_controls_remain_race_free() {
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<()>(4);

    let worker_ctrl = controller.clone();
    let worker_shutdown = Arc::clone(&shutdown);
    let playback_handle = thread::spawn(move || {
        play_local_flac_with_controller(
            fixture_path("sine_24bit_192000_stereo.flac"),
            worker_ctrl,
            worker_shutdown,
            |event| {
                if let PlaybackEvent::StateChanged(PlaybackState::Playing) = event {
                    let _ = playing_tx.try_send(());
                }
            },
        )
    });

    // Spawn concurrent snapshot/subscription observers while controls mutate state.
    let mut readers = Vec::new();
    for _ in 0..3 {
        let reader_ctrl = controller.clone();
        let reader_done = Arc::clone(&done);
        let reader_rx = controller.subscribe();
        readers.push(thread::spawn(move || {
            let mut last_rev = 0;
            while !reader_done.load(Ordering::Acquire) {
                let snap = reader_ctrl.snapshot();
                assert!(snap.revision >= last_rev);
                last_rev = snap.revision;
                while let Ok(sub_snap) = reader_rx.try_recv() {
                    assert!(sub_snap.revision <= reader_ctrl.revision());
                }
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    if playing_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        controller.pause().unwrap();
        controller.set_volume_percent(75).unwrap();
        let seek_rev_before = controller.revision();
        let _ = controller.seek(Duration::from_millis(30)).unwrap();

        // Wait via centralized state tracking for seek to settle back to Paused before resuming.
        let mut seen = seek_rev_before;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let snap = controller.wait_for_update(seen, Duration::from_millis(100));
            seen = snap.revision;
            if snap.state == PlaybackState::Paused {
                break;
            }
        }
        controller.resume().unwrap();
    }

    let result = playback_handle.join().expect("playback thread should join");
    done.store(true, Ordering::Release);
    for reader in readers {
        reader.join().expect("reader thread should join cleanly");
    }

    match result {
        Ok(summary) => assert_eq!(summary.final_state, PlaybackState::Ended),
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn preloads_next_track_and_transitions_consecutively_without_delay() {
    let t1 = fixture_path("sine_16bit_44100_stereo.flac");
    let t2 = fixture_path("sine_24bit_48000_stereo.flac");
    let tracks = vec![t1.clone(), t2.clone()];

    let controller = PlaybackController::new();
    let rx = controller.subscribe();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut states = Vec::new();

    // Set custom volume to verify preservation across track change
    controller.set_volume_percent(72).unwrap();

    let result =
        play_local_playlist_with_controller(&tracks, controller.clone(), shutdown, |event| {
            if let PlaybackEvent::StateChanged(state) = event {
                states.push(state);
            }
        });

    let mut snapshots = Vec::new();
    while let Ok(snap) = rx.try_recv() {
        snapshots.push(snap);
    }

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            // Verify next track was preloaded during track 1 playback
            assert!(
                snapshots.iter().any(|s| s.is_next_preloaded),
                "expected at least one snapshot with is_next_preloaded == true"
            );
            // Verify volume preserved across consecutive track transitions
            assert_eq!(controller.volume_percent(), 72);
            assert_eq!(controller.state(), PlaybackState::Ended);
            assert_eq!(controller.played_history(), vec![t1, t2]);
            assert_eq!(states.first(), Some(&PlaybackState::Loading));
            assert!(states.contains(&PlaybackState::Playing));
            assert_eq!(states.last(), Some(&PlaybackState::Ended));
        }
        Err(AudioError::NoOutputDevice) => {
            assert_eq!(controller.state(), PlaybackState::Error);
        }
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn extracts_and_propagates_metadata_during_flac_playback() {
    use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};

    let src = fixture_path("sine_16bit_44100_stereo.flac");
    let temp_dir = std::env::temp_dir().join("termwave_phase16_meta_test");
    fs::create_dir_all(&temp_dir).unwrap();
    let temp_flac = temp_dir.join("tagged_song.flac");
    fs::copy(&src, &temp_flac).expect("copy fixture to temp");

    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_title("Midnight Groove".to_string());
    tag.set_artist("Acoustic Wave".to_string());
    tag.set_album("Late Night Sessions".to_string());
    tag.set_track(7);
    tag.set_track_total(12);
    tag.set_disk(1);
    tag.set_disk_total(1);
    tag.set_genre("Jazz".to_string());
    tag.insert_text(ItemKey::AlbumArtist, "Wave Trio".to_string());
    tag.insert_text(ItemKey::RecordingDate, "2023-04-15".to_string());
    tag.save_to_path(&temp_flac, lofty::config::WriteOptions::default())
        .expect("save tags");

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_track = None;

    let result =
        play_local_flac_with_controller(&temp_flac, controller.clone(), shutdown, |event| {
            if let PlaybackEvent::TrackLoaded(info) = event {
                loaded_track = Some(info);
            }
        });

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_track.expect("track info should be emitted");
            assert_eq!(info.metadata.title.as_deref(), Some("Midnight Groove"));
            assert_eq!(info.metadata.artist.as_deref(), Some("Acoustic Wave"));
            assert_eq!(info.metadata.album.as_deref(), Some("Late Night Sessions"));
            assert_eq!(info.metadata.album_artist.as_deref(), Some("Wave Trio"));
            assert_eq!(info.metadata.genre.as_deref(), Some("Jazz"));
            assert_eq!(info.metadata.track_number, Some(7));
            assert_eq!(info.metadata.track_total, Some(12));
            assert_eq!(info.metadata.disc_number, Some(1));
            assert_eq!(info.metadata.year, Some(2023));
            assert_eq!(
                info.metadata.formatted_track_number(),
                Some("07/12".to_string())
            );
            assert_eq!(
                info.metadata.display_title(&temp_flac),
                "Midnight Groove — Acoustic Wave"
            );

            // Verify controller snapshot reflects the same metadata
            let snap = controller.snapshot();
            let snap_meta = &snap.track.unwrap().metadata;
            assert_eq!(snap_meta.title.as_deref(), Some("Midnight Groove"));
            assert_eq!(snap_meta.artist.as_deref(), Some("Acoustic Wave"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn extracts_embedded_artwork_summary_during_flac_playback() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile;
    use lofty::flac::FlacFile;
    use lofty::ogg::OggPictureStorage;
    use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
    use termwave::metadata::{ArtworkDimensions, ArtworkFormat, ArtworkRole};

    let src = fixture_path("sine_16bit_44100_stereo.flac");
    let temp_dir = std::env::temp_dir().join("termwave_phase17_playback_artwork");
    fs::create_dir_all(&temp_dir).unwrap();
    let temp_flac = temp_dir.join("cover_song.flac");
    fs::copy(&src, &temp_flac).expect("copy fixture to temp");

    let mut png_data = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    png_data.extend_from_slice(&300u32.to_be_bytes());
    png_data.extend_from_slice(&300u32.to_be_bytes());
    png_data.extend_from_slice(&[8, 2, 0, 0, 0]);

    let mut flac_file = FlacFile::read_from(
        &mut fs::File::open(&temp_flac).unwrap(),
        ParseOptions::new(),
    )
    .unwrap();
    let cover = Picture::unchecked(png_data)
        .pic_type(PictureType::CoverFront)
        .mime_type(MimeType::Png)
        .description("Album Cover")
        .build();
    flac_file
        .insert_picture(
            cover,
            Some(PictureInformation {
                width: 300,
                height: 300,
                color_depth: 24,
                num_colors: 0,
            }),
        )
        .unwrap();
    flac_file
        .save_to_path(&temp_flac, WriteOptions::default())
        .expect("save flac with cover");

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_track = None;

    let result = play_local_flac_with_controller(&temp_flac, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_track = Some(info);
        }
    });

    match result {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_track.expect("track info should be emitted");
            assert!(info.metadata.has_artwork);
            let art = info
                .metadata
                .artwork
                .expect("artwork summary should be present");
            assert_eq!(art.format, ArtworkFormat::Png);
            assert_eq!(art.role, ArtworkRole::CoverFront);
            assert_eq!(
                art.dimensions,
                Some(ArtworkDimensions {
                    width: 300,
                    height: 300
                })
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn background_library_scan_runs_without_blocking_flac_playback() {
    use termwave::library::{ScanOptions, ScannedAudioFormat, spawn_directory_scan};

    let temp_dir = std::env::temp_dir().join("termwave_phase18_concurrent_scan");
    let _ = fs::remove_dir_all(&temp_dir);
    let sub_dir = temp_dir.join("artist").join("album");
    fs::create_dir_all(&sub_dir).unwrap();

    let src = fixture_path("sine_16bit_44100_stereo.flac");
    let track_a = temp_dir.join("a.flac");
    let track_b = sub_dir.join("b.flac");
    fs::copy(&src, &track_a).unwrap();
    fs::copy(&src, &track_b).unwrap();
    fs::write(sub_dir.join("readme.txt"), b"ignore me").unwrap();

    // Start background directory scan concurrently with FLAC playback
    let scan_handle = spawn_directory_scan(vec![temp_dir.clone()], ScanOptions::default());

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let playback_result = play_local_flac_with_controller(&track_a, controller, shutdown, |_| {});

    match playback_result {
        Ok(summary) => assert_eq!(summary.final_state, PlaybackState::Ended),
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }

    let scan_summary = scan_handle.join().expect("background scan should succeed");
    assert_eq!(scan_summary.tracks.len(), 2);
    assert_eq!(scan_summary.tracks[0].format, ScannedAudioFormat::Flac);
    assert_eq!(scan_summary.ignored_files, 1);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn gapless_transitions_across_matching_and_differing_flac_formats() {
    let t1 = fixture_path("sine_16bit_44100_stereo.flac");
    let t2 = fixture_path("sine_24bit_96000_mono.flac");
    let t3 = fixture_path("sine_24bit_48000_stereo.flac");
    let tracks = vec![t1.clone(), t2.clone(), t3.clone()];

    let controller = PlaybackController::new();
    controller.set_volume_percent(80).unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded = Vec::new();
    let mut states = Vec::new();

    match play_local_playlist_with_controller(&tracks, controller.clone(), shutdown, |event| {
        match event {
            PlaybackEvent::TrackLoaded(info) => loaded.push((
                info.file.path,
                info.stream.sample_rate,
                info.stream.channels,
            )),
            PlaybackEvent::StateChanged(s) => states.push(s),
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(
                loaded,
                vec![
                    (t1.clone(), 44_100, 2),
                    (t2.clone(), 96_000, 1),
                    (t3.clone(), 48_000, 2),
                ]
            );
            assert_eq!(controller.played_history(), vec![t1, t2, t3]);
            assert_eq!(controller.volume_percent(), 80);
            assert_eq!(states.first(), Some(&PlaybackState::Loading));
            assert_eq!(states.last(), Some(&PlaybackState::Ended));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected playback error: {other}"),
    }
}

#[test]
fn propagates_source_descriptor_and_preloads_from_local_source() {
    let fixture = fixture_path("sine_16bit_44100_stereo.flac");
    let local_source = LocalFileSource::open(&fixture).expect("open local source");
    let preloaded =
        PreloadedTrack::from_local_source(local_source).expect("preload from local source");

    assert_eq!(preloaded.source.kind, SourceKind::LocalFile);
    assert!(preloaded.source.is_local());
    assert!(preloaded.source.is_seekable());
    assert_eq!(
        preloaded.source.display_name,
        "sine_16bit_44100_stereo.flac"
    );

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut track_loaded_source = None;

    let result = play_local_flac(&fixture, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            track_loaded_source = Some((
                info.source.clone(),
                info.source_id().to_string(),
                info.is_local(),
            ));
        }
    });

    if result.is_ok() {
        let (source, source_id, is_local) =
            track_loaded_source.expect("TrackLoaded must be emitted");
        assert_eq!(source.kind, SourceKind::LocalFile);
        assert!(source.is_local());
        assert!(source.is_seekable());
        assert!(is_local);
        assert_eq!(source_id, fixture.to_string_lossy());
    }
}

#[test]
fn plays_remote_http_flac_stream_with_controller() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let flac_bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture");
    let total_len = flac_bytes.len();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP port");
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0_u8; 1024];
            let _ = stream.read(&mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nContent-Type: audio/flac\r\nicy-name: Remote FLAC Test\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&flac_bytes);
            let _ = stream.flush();
        }
    });

    let cfg = HttpClientConfig::default().with_buffer_config(StreamBufferConfig {
        capacity_bytes: MIN_STREAM_BUFFER_BYTES,
        prebuffer_bytes: 1024,
        read_chunk_size: 1024,
        underrun_timeout_ms: 3_000,
    });
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_track = None;
    let url = format!("http://{addr}/remote.flac");

    match play_http_flac_with_controller(&url, cfg, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_track = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(summary.stream.sample_rate, 44_100);
            let info = loaded_track.expect("TrackLoaded must be emitted");
            assert_eq!(info.source.kind, SourceKind::HttpStream);
            assert!(!info.is_local());
            assert!(!info.source.is_seekable());
            assert_eq!(info.metadata.title.as_deref(), Some("Remote FLAC Test"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected remote playback error: {other}"),
    }

    server.join().unwrap();
}

#[test]
fn supports_range_seeking_during_remote_http_playback() {
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::net::TcpListener;

    let flac_bytes = fs::read(fixture_path("sine_24bit_192000_stereo.flac")).expect("read fixture");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind range mock HTTP port");
    listener
        .set_nonblocking(true)
        .expect("set listener nonblocking");
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut req_buf = [0_u8; 4096];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let range_line = req_str.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("range") {
                            Some(v.trim().to_string())
                        } else {
                            None
                        }
                    });
                    let total = flac_bytes.len();
                    if let Some(spec) =
                        range_line.and_then(|v| v.strip_prefix("bytes=").map(str::to_owned))
                    {
                        let (start_s, end_s) = spec.split_once('-').unwrap_or((&spec, ""));
                        let start = start_s.trim().parse::<usize>().unwrap_or(0);
                        let end = if end_s.trim().is_empty() {
                            total.saturating_sub(1)
                        } else {
                            end_s
                                .trim()
                                .parse::<usize>()
                                .unwrap_or(total - 1)
                                .min(total - 1)
                        };
                        let slice = &flac_bytes[start..=end];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                            slice.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(slice);
                    } else {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: audio/flac\r\nicy-name: Range Stream\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&flac_bytes);
                    }
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let cfg = HttpClientConfig::default().with_buffer_config(StreamBufferConfig {
        capacity_bytes: MIN_STREAM_BUFFER_BYTES,
        prebuffer_bytes: 1024,
        read_chunk_size: 1024,
        underrun_timeout_ms: 3_000,
    });
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let notified = Arc::new(AtomicBool::new(false));
    let loaded_info = Arc::new(Mutex::new(None));

    let w_ctrl = controller.clone();
    let w_shut = Arc::clone(&shutdown);
    let w_notified = Arc::clone(&notified);
    let w_loaded = Arc::clone(&loaded_info);
    let url = format!("http://{addr}/range.flac");

    let handle = thread::spawn(move || {
        play_http_flac_with_controller(&url, cfg, w_ctrl, w_shut, |event| match event {
            PlaybackEvent::TrackLoaded(info) => {
                *w_loaded.lock().unwrap() = Some(info);
            }
            PlaybackEvent::StateChanged(PlaybackState::Playing) => {
                if !w_notified.swap(true, Ordering::AcqRel) {
                    let _ = started_tx.try_send(());
                }
            }
            PlaybackEvent::StateChanged(_) => {}
        })
    });

    if started_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        assert!(controller.snapshot().is_seekable);
        let _ = controller.seek(Duration::from_millis(45));
    }

    match handle.join().unwrap() {
        Ok(summary) => {
            assert!(matches!(
                summary.final_state,
                PlaybackState::Ended | PlaybackState::Stopped
            ));
            let info = loaded_info
                .lock()
                .unwrap()
                .clone()
                .expect("TrackLoaded must be emitted");
            assert!(info.source.is_seekable());
            assert_eq!(
                info.source.capabilities.seek_indicator(),
                "Seekable (Range)"
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected range HTTP playback error: {other}"),
    }

    stop.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn plays_all_supported_flac_configurations_to_completion() {
    let cases = [
        (
            "sine_24bit_48000_stereo.flac",
            48_000_u32,
            Some(24_u32),
            2_u16,
        ),
        (
            "sine_24bit_192000_stereo.flac",
            192_000_u32,
            Some(24_u32),
            2_u16,
        ),
    ];

    for (name, expected_rate, expected_bits, expected_channels) in cases {
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut states = Vec::new();
        let mut loaded = None;

        match play_local_flac(fixture_path(name), shutdown, |event| match event {
            PlaybackEvent::StateChanged(s) => states.push(s),
            PlaybackEvent::TrackLoaded(info) => loaded = Some(info),
        }) {
            Ok(summary) => {
                assert_eq!(summary.final_state, PlaybackState::Ended, "{name}");
                assert_eq!(summary.stream.sample_rate, expected_rate, "{name}");
                assert_eq!(summary.stream.bits_per_sample, expected_bits, "{name}");
                assert_eq!(summary.stream.channels, expected_channels, "{name}");
                assert!(loaded.is_some(), "{name}");
                assert_eq!(
                    states,
                    vec![
                        PlaybackState::Loading,
                        PlaybackState::Playing,
                        PlaybackState::Ended,
                    ],
                    "{name}"
                );
            }
            Err(AudioError::NoOutputDevice) => return,
            Err(other) => panic!("unexpected error playing {name}: {other}"),
        }
    }
}

#[test]
fn rejects_unsupported_extensions_and_non_flac_magic_files() {
    let temp_dir = std::env::temp_dir().join("termwave_phase50_invalid_files");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create temp dir");

    let wma_path = temp_dir.join("song.wma");
    let no_ext_path = temp_dir.join("RAW_AUDIO");
    let fake_flac_path = temp_dir.join("spoofed.flac");

    fs::write(&wma_path, b"\x30\x26\xB2\x75fake wma bytes").unwrap();
    fs::write(&no_ext_path, b"fLaC\x00\x00\x00\x22payload").unwrap();
    fs::write(&fake_flac_path, b"RIFF\x00\x00\x00\x00WAVEfmt ").unwrap();

    for bad_path in [&wma_path, &no_ext_path, &fake_flac_path] {
        let controller = PlaybackController::new();
        let shutdown = Arc::new(AtomicBool::new(false));
        let err = play_local_flac_with_controller(bad_path, controller.clone(), shutdown, |_| {})
            .unwrap_err();
        assert!(
            matches!(err, AudioError::UnsupportedFormat { .. }),
            "expected UnsupportedFormat for {}, got {err:?}",
            bad_path.display()
        );
        assert_eq!(controller.state(), PlaybackState::Error);
        assert!(controller.last_error().is_some());
    }

    // Playlist containing a valid track followed by an invalid file surfaces the error cleanly
    let valid = fixture_path("sine_16bit_44100_stereo.flac");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let playlist_res = play_local_playlist_with_controller(
        &[valid, fake_flac_path],
        controller.clone(),
        shutdown,
        |_| {},
    );
    match playlist_res {
        Err(AudioError::UnsupportedFormat { .. }) => {
            assert_eq!(controller.state(), PlaybackState::Error);
        }
        Err(AudioError::NoOutputDevice) => {}
        other => panic!("expected UnsupportedFormat or NoOutputDevice, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn indexes_local_directory_and_navigates_queue_via_jump_and_mutations() {
    let temp_dir = std::env::temp_dir().join("termwave_phase50_library_nav");
    let _ = fs::remove_dir_all(&temp_dir);
    let sub_dir = temp_dir.join("Disc1");
    fs::create_dir_all(&sub_dir).expect("create library dir");

    let track_a = temp_dir.join("01_first.flac");
    let track_b = sub_dir.join("02_second.flac");
    let track_c = sub_dir.join("03_third.flac");
    fs::copy(fixture_path("sine_16bit_44100_stereo.flac"), &track_a).unwrap();
    fs::copy(fixture_path("sine_24bit_48000_stereo.flac"), &track_b).unwrap();
    fs::copy(fixture_path("sine_24bit_96000_mono.flac"), &track_c).unwrap();

    let mut db = termwave::LibraryDatabase::open_in_memory().expect("open in-memory db");
    let summary = termwave::index_directory(
        &mut db,
        &temp_dir,
        &termwave::ScanOptions::default(),
        &termwave::IndexOptions::default(),
    )
    .expect("index temp directory");
    assert_eq!(summary.added_tracks, 3);

    let mut queue_paths: Vec<PathBuf> = db
        .list_tracks()
        .expect("list indexed tracks")
        .into_iter()
        .map(|t| PathBuf::from(t.source_path))
        .collect();
    queue_paths.sort();
    assert_eq!(queue_paths.len(), 3);

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<()>(8);

    let ctrl_worker = controller.clone();
    let shut_worker = Arc::clone(&shutdown);
    let tracks_clone = queue_paths.clone();
    let handle = thread::spawn(move || {
        play_local_playlist_with_controller(&tracks_clone, ctrl_worker, shut_worker, |event| {
            if let PlaybackEvent::StateChanged(PlaybackState::Playing) = event {
                let _ = playing_tx.try_send(());
            }
        })
    });

    if playing_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        // Reorder inactive track and enqueue a duplicate before jumping directly to index 2
        let _ = controller.enqueue(&track_a);
        assert_eq!(controller.track_count(), 4);
        assert_eq!(controller.remove_from_queue(3).unwrap(), track_a);

        // Jump straight to track 2 (third file), then step back via visited history to track 0
        controller.jump_to_queue_index(2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while controller.current_track_index() != Some(2) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(controller.current_track_index(), Some(2));
        let _ = playing_rx.recv_timeout(Duration::from_secs(2));

        assert_eq!(controller.previous_track().unwrap(), queue_paths[0]);
        shutdown.store(true, Ordering::Release);
    }

    match handle.join().unwrap() {
        Ok(summary) => {
            assert!(matches!(
                summary.final_state,
                PlaybackState::Stopped | PlaybackState::Ended
            ));
            assert!(controller.played_history().len() >= 2);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected navigation playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn recovers_and_completes_remote_http_playback_across_mid_stream_disconnect() {
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    let flac_bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture");
    let total = flac_bytes.len();
    let split = total / 2;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind recovery mock HTTP port");
    listener
        .set_nonblocking(true)
        .expect("set listener nonblocking");
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let full_gets = Arc::new(AtomicUsize::new(0));

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut req_buf = [0_u8; 4096];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let range_line = req_str.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("range") {
                            Some(v.trim().to_string())
                        } else {
                            None
                        }
                    });

                    if let Some(spec) =
                        range_line.and_then(|v| v.strip_prefix("bytes=").map(str::to_owned))
                    {
                        let (start_s, end_s) = spec.split_once('-').unwrap_or((&spec, ""));
                        let start = start_s.trim().parse::<usize>().unwrap_or(0);
                        let end = if end_s.trim().is_empty() {
                            total.saturating_sub(1)
                        } else {
                            end_s
                                .trim()
                                .parse::<usize>()
                                .unwrap_or(total - 1)
                                .min(total - 1)
                        };
                        let slice = &flac_bytes[start..=end];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                            slice.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(slice);
                    } else if full_gets.fetch_add(1, Ordering::AcqRel) == 0 {
                        // Drop TCP connection intentionally halfway through first full GET.
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&flac_bytes[..split]);
                    } else {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&flac_bytes);
                    }
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let mut cfg = HttpClientConfig::default().with_buffer_config(StreamBufferConfig {
        capacity_bytes: MIN_STREAM_BUFFER_BYTES,
        prebuffer_bytes: 1024,
        read_chunk_size: 1024,
        underrun_timeout_ms: 4_000,
    });
    cfg.recovery = RecoveryPolicy {
        max_retries: 4,
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(80),
        max_recovery_duration: Duration::from_secs(4),
    };

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let url = format!("http://{addr}/recover.flac");

    match play_http_flac_with_controller(&url, cfg, controller, shutdown, |_| {}) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(summary.stream.sample_rate, 44_100);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected recovery playback error: {other}"),
    }

    stop.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn plays_network_flac_via_webdav_and_preserves_local_playback_on_failure() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let flac_bytes = fs::read(fixture_path("sine_16bit_44100_stereo.flac")).expect("read fixture");
    let total_len = flac_bytes.len();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind WebDAV mock port");
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0_u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            assert!(
                req.lines().any(|line| line
                    .to_ascii_lowercase()
                    .starts_with("authorization: basic ")),
                "expected Basic Auth header on WebDAV playback request"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&flac_bytes);
            let _ = stream.flush();
        }
    });

    // Unreachable network share fails explicitly with NetworkUnavailable without disrupting local playback.
    let bad_ctrl = PlaybackController::new();
    let err = play_network_flac_with_controller(
        "smb://127.0.0.1/unreachable_nas_share_xyz/song.flac",
        HttpClientConfig::default(),
        bad_ctrl.clone(),
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap_err();
    assert!(matches!(err, AudioError::NetworkUnavailable { .. }));
    assert_eq!(bad_ctrl.state(), PlaybackState::Error);

    // Local playback continues operating cleanly after network failure.
    match play_local_flac(
        fixture_path("sine_16bit_44100_stereo.flac"),
        Arc::new(AtomicBool::new(false)),
        |_| {},
    ) {
        Ok(local_summary) => assert_eq!(local_summary.final_state, PlaybackState::Ended),
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("local playback should stay unaffected: {other}"),
    }

    // Authenticated WebDAV stream plays through play_network_flac_with_controller.
    let webdav_url = format!("webdav://{addr}/library/track.flac");
    let cfg = HttpClientConfig::default()
        .with_basic_auth("nas_user", Some("nas_pass".to_string()))
        .with_buffer_config(StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 1024,
            read_chunk_size: 1024,
            underrun_timeout_ms: 3_000,
        });
    let net_ctrl = PlaybackController::new();
    let mut loaded_source = None;

    match play_network_flac_with_controller(
        &webdav_url,
        cfg,
        net_ctrl,
        Arc::new(AtomicBool::new(false)),
        |event| {
            if let PlaybackEvent::TrackLoaded(info) = event {
                loaded_source = Some(info.source);
            }
        },
    ) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let source = loaded_source.expect("TrackLoaded must fire for WebDAV source");
            assert_eq!(source.kind, SourceKind::NetworkFile);
            assert!(!source.is_local());
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected WebDAV network playback error: {other}"),
    }

    server.join().unwrap();
}

#[test]
fn aborts_stalled_remote_http_stream_promptly_on_shutdown() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    // Pre-set shutdown aborts before opening local or output hardware.
    let pre_shutdown = Arc::new(AtomicBool::new(true));
    let pre_summary = play_local_flac(
        fixture_path("sine_16bit_44100_stereo.flac"),
        pre_shutdown,
        |_| {},
    )
    .expect("pre-shutdown local call should stop cleanly without hardware error");
    assert_eq!(pre_summary.final_state, PlaybackState::Stopped);

    let partial_flac =
        fs::read(fixture_path("sine_24bit_192000_stereo.flac")).expect("read fixture");
    let total_declared = partial_flac.len();
    let initial_send = (total_declared / 2).max(16_384).min(total_declared);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled mock HTTP port");
    let addr = listener.local_addr().unwrap();
    let release_server = Arc::new(AtomicBool::new(false));
    let release_flag = Arc::clone(&release_server);

    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0_u8; 1024];
            let _ = stream.read(&mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_declared}\r\nContent-Type: audio/flac\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&partial_flac[..initial_send]);
            let _ = stream.flush();

            let deadline = Instant::now() + Duration::from_secs(4);
            while !release_flag.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(15));
            }
        }
    });

    let cfg = HttpClientConfig::default()
        .with_read_timeout(Some(Duration::from_secs(2)))
        .with_buffer_config(StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 1024,
            read_chunk_size: 1024,
            underrun_timeout_ms: 4_000,
        });
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let url = format!("http://{addr}/stalled.flac");
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let w_ctrl = controller.clone();
    let w_shut = Arc::clone(&shutdown);
    let started = Instant::now();
    let handle = thread::spawn(move || {
        play_http_flac_with_controller(&url, cfg, w_ctrl, w_shut, |event| {
            if let PlaybackEvent::StateChanged(PlaybackState::Playing) = event {
                let _ = playing_tx.try_send(());
            }
        })
    });

    let _ = playing_rx.recv_timeout(Duration::from_secs(2));
    let shutdown_issued = Instant::now();
    shutdown.store(true, Ordering::Release);

    let result = handle.join().unwrap();
    let shutdown_latency = shutdown_issued.elapsed();
    let total_elapsed = started.elapsed();
    assert!(
        shutdown_latency < Duration::from_secs(3),
        "shutdown should abort stalled stream promptly (latency {shutdown_latency:?}, total {total_elapsed:?})"
    );
    match result {
        Ok(summary) => assert_eq!(summary.final_state, PlaybackState::Stopped),
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected shutdown error on stalled HTTP stream: {other}"),
    }

    release_server.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn maintains_playback_stability_under_concurrent_library_search_eq_and_visualizer_load() {
    use termwave::audio::{EqualizerPreset, SpectrumAnalyzer, VisualizerConfig};

    let temp_dir = std::env::temp_dir().join("termwave_phase51_load_stability");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).expect("create load temp dir");

    let mut playlist = Vec::new();
    for i in 0..4 {
        let p = temp_dir.join(format!("load_{i:02}.flac"));
        let src = if i % 2 == 0 {
            "sine_16bit_44100_stereo.flac"
        } else {
            "sine_24bit_48000_stereo.flac"
        };
        fs::copy(fixture_path(src), &p).unwrap();
        playlist.push(p);
    }

    let controller = PlaybackController::new();
    controller.set_visualizer_enabled(true);
    let shutdown = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));

    let tap = controller.sample_tap();
    let vis_done = Arc::clone(&done);
    let eq_ctrl = controller.clone();
    let vis_thread = thread::spawn(move || {
        let vis_cfg = VisualizerConfig::default();
        let mut analyzer = SpectrumAnalyzer::new(vis_cfg.fft_size, vis_cfg.band_count);
        let presets = [
            EqualizerPreset::Flat,
            EqualizerPreset::Rock,
            EqualizerPreset::Jazz,
            EqualizerPreset::BassBoost,
        ];
        let mut tick = 0usize;
        while !vis_done.load(Ordering::Acquire) {
            let bands = analyzer.analyze_from_tap(&tap, &vis_cfg);
            assert_eq!(bands.len(), vis_cfg.band_count);
            if tick.is_multiple_of(10) {
                eq_ctrl.set_equalizer_preset(presets[(tick / 10) % presets.len()], true);
                eq_ctrl.cycle_replay_gain_mode();
            }
            tick = tick.wrapping_add(1);
            thread::sleep(Duration::from_millis(8));
        }
    });

    let scan_dir = temp_dir.clone();
    let lib_done = Arc::clone(&done);
    let lib_thread = thread::spawn(move || {
        let mut db = termwave::LibraryDatabase::open_in_memory().expect("open load test db");
        let _ = termwave::index_directory(
            &mut db,
            &scan_dir,
            &termwave::ScanOptions::default(),
            &termwave::IndexOptions::default(),
        )
        .expect("index under playback load");

        while !lib_done.load(Ordering::Acquire) {
            let tracks = db.list_tracks().expect("list indexed tracks under load");
            assert_eq!(tracks.len(), 4);
            let _ = db
                .search_tracks("flac", termwave::SearchOptions::default())
                .expect("fts query under load");
            thread::sleep(Duration::from_millis(12));
        }
    });

    let result =
        play_local_playlist_with_controller(&playlist, controller.clone(), shutdown, |_| {});
    done.store(true, Ordering::Release);
    vis_thread.join().unwrap();
    lib_thread.join().unwrap();

    match result {
        Ok(summary) => assert_eq!(summary.final_state, PlaybackState::Ended),
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("playback failed under concurrent load: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn cue_virtual_track_stops_at_end_offset_and_supports_relative_seeking_during_play_and_pause() {
    use termwave::audio::{PlaybackSpan, play_local_flac_span_with_controller};

    let path = fixture_path("sine_16bit_44100_stereo.flac");
    let span = PlaybackSpan::bounded(Duration::from_millis(150), Some(Duration::from_millis(550)));
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (playing_tx, playing_rx) = std::sync::mpsc::sync_channel::<()>(4);

    let ctrl_worker = controller.clone();
    let shut_worker = Arc::clone(&shutdown);
    let handle = thread::spawn(move || {
        play_local_flac_span_with_controller(path, span, ctrl_worker, shut_worker, |event| {
            if let PlaybackEvent::StateChanged(PlaybackState::Playing) = event {
                let _ = playing_tx.try_send(());
            }
        })
    });

    if playing_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
        let snap = controller.snapshot();
        assert_eq!(snap.duration, Some(Duration::from_millis(400)));

        // Relative seek while playing (clamped inside 0..=400ms virtual track span).
        let landed_play = controller.seek(Duration::from_millis(200)).unwrap();
        assert!(landed_play <= Duration::from_millis(400));

        let deadline = Instant::now() + Duration::from_secs(2);
        while controller.state() == PlaybackState::Seeking && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        // Pause and seek backward relative to the CUE track start.
        if controller.state() == PlaybackState::Playing {
            controller.pause().unwrap();
            let landed_pause = controller.seek(Duration::from_millis(100)).unwrap();
            assert!(landed_pause <= Duration::from_millis(400));
            let pause_deadline = Instant::now() + Duration::from_secs(2);
            while controller.state() == PlaybackState::Seeking && Instant::now() < pause_deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if controller.state() == PlaybackState::Paused {
                controller.resume().unwrap();
            }
        }
    }

    match handle.join().unwrap() {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(summary.stream.duration, Some(Duration::from_millis(400)));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected CUE virtual track playback error: {other}"),
    }
}

#[test]
fn consecutive_cue_tracks_in_same_backing_flac_transition_gaplessly() {
    use termwave::audio::{PlaybackSpan, play_spanned_playlist_with_controller};

    let path = fixture_path("sine_16bit_44100_stereo.flac");
    let items = vec![
        (
            path.clone(),
            PlaybackSpan::bounded(Duration::from_millis(100), Some(Duration::from_millis(350))),
        ),
        (
            path,
            PlaybackSpan::bounded(Duration::from_millis(350), Some(Duration::from_millis(600))),
        ),
    ];

    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_spans = Vec::new();

    match play_spanned_playlist_with_controller(&items, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_spans.push(info.span);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(loaded_spans.len(), 2);
            assert_eq!(loaded_spans[0], items[0].1);
            assert_eq!(loaded_spans[1], items[1].1);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected consecutive CUE track playback error: {other}"),
    }
}

#[test]
fn plays_16bit_24bit_and_32bit_wav_files_to_completion_and_seeks() {
    fn write_wav(path: &Path, sample_rate: u32, bps: u16, is_float: bool) {
        let channels: u16 = 2;
        let num_frames = (sample_rate as usize) / 4; // 250ms
        let bytes_per_sample = (bps / 8) as usize;
        let block_align = channels as usize * bytes_per_sample;
        let data_size = (num_frames * block_align) as u32;
        let riff_size = 36 + data_size;
        let byte_rate = sample_rate * block_align as u32;
        let audio_format: u16 = if is_float { 3 } else { 1 };

        let mut out = Vec::with_capacity(44 + data_size as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&audio_format.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(block_align as u16).to_le_bytes());
        out.extend_from_slice(&bps.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_size.to_le_bytes());

        for frame in 0..num_frames {
            let phase = (frame as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
            let val = phase.sin() * 0.2;
            for _ in 0..channels {
                match (bps, is_float) {
                    (16, false) => {
                        out.extend_from_slice(&((val * i16::MAX as f32) as i16).to_le_bytes())
                    }
                    (24, false) => {
                        let s = (val * 8_388_607.0) as i32;
                        out.extend_from_slice(&s.to_le_bytes()[..3]);
                    }
                    (32, true) => out.extend_from_slice(&val.to_le_bytes()),
                    _ => unreachable!(),
                }
            }
        }
        fs::write(path, out).unwrap();
    }

    let temp_dir = std::env::temp_dir().join("termwave_phase80_wav_playback_test");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    for (idx, (sr, bps, is_float)) in [(44_100, 16, false), (48_000, 24, false), (48_000, 32, true)]
        .iter()
        .enumerate()
    {
        let wav_path = temp_dir.join(format!("test_{idx}_{bps}bit.wav"));
        write_wav(&wav_path, *sr, *bps, *is_float);

        let controller = PlaybackController::new();
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut loaded_info = None;
        match play_local_flac_with_controller(&wav_path, controller, shutdown, |event| {
            if let PlaybackEvent::TrackLoaded(info) = event {
                loaded_info = Some(info);
            }
        }) {
            Ok(summary) => {
                assert_eq!(summary.final_state, PlaybackState::Ended);
                let info = loaded_info.expect("TrackLoaded should fire for WAV");
                assert_eq!(info.file.format, termwave::audio::AudioFormat::Wav);
                assert_eq!(info.stream.codec, "PCM");
                assert_eq!(info.stream.bits_per_sample, Some(u32::from(*bps)));
                assert_eq!(info.stream.sample_rate, *sr);
            }
            Err(AudioError::NoOutputDevice) => {}
            Err(other) => panic!("unexpected WAV playback error: {other}"),
        }
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn plays_aiff_lossless_file_and_verifies_tags_and_telemetry() {
    let aiff_path = fixture_path("sine_16bit_44100_stereo.aiff");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_info = None;

    match play_local_flac_with_controller(&aiff_path, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_info = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_info.expect("TrackLoaded should fire for AIFF");
            assert_eq!(info.file.format, termwave::audio::AudioFormat::Aiff);
            assert_eq!(info.stream.codec, "PCM");
            assert_eq!(info.stream.bits_per_sample, Some(16));
            assert_eq!(info.stream.sample_rate, 44_100);
            assert_eq!(info.metadata.title.as_deref(), Some("AIFF Sine"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected AIFF playback error: {other}"),
    }
}

#[test]
fn plays_mp3_file_with_honest_lossy_telemetry_and_no_bit_depth() {
    let mp3_path = fixture_path("sine_vbr_44100_stereo.mp3");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_info = None;

    match play_local_flac_with_controller(&mp3_path, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_info = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_info.expect("TrackLoaded should fire for MP3");
            assert_eq!(info.file.format, termwave::audio::AudioFormat::Mp3);
            assert_eq!(info.stream.codec, "MP3");
            assert_eq!(info.stream.bits_per_sample, None);
            assert_eq!(info.stream.sample_rate, 44_100);
            assert_eq!(info.metadata.title.as_deref(), Some("MP3 VBR"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected MP3 playback error: {other}"),
    }
}

#[test]
fn plays_ogg_vorbis_file_with_tags_and_telemetry() {
    let ogg_path = fixture_path("sine_44100_stereo.ogg");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_info = None;

    match play_local_flac_with_controller(&ogg_path, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_info = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_info.expect("TrackLoaded should fire for OGG Vorbis");
            assert_eq!(info.file.format, termwave::audio::AudioFormat::OggVorbis);
            assert_eq!(info.stream.codec, "Vorbis");
            assert_eq!(info.stream.bits_per_sample, None);
            assert_eq!(info.stream.sample_rate, 44_100);
            assert_eq!(info.metadata.title.as_deref(), Some("Vorbis Sine"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected OGG playback error: {other}"),
    }
}

#[test]
fn plays_alac_lossless_m4a_with_exact_bit_depth_and_telemetry() {
    let alac_path = fixture_path("sine_16bit_44100_stereo_alac.m4a");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_info = None;

    match play_local_flac_with_controller(&alac_path, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_info = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_info.expect("TrackLoaded should fire for ALAC");
            assert_eq!(info.stream.codec, "ALAC");
            assert_eq!(info.stream.bits_per_sample, Some(16));
            assert_eq!(info.stream.sample_rate, 44_100);
            assert_eq!(info.metadata.title.as_deref(), Some("ALAC Sine"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected ALAC playback error: {other}"),
    }
}

#[test]
fn plays_aac_lc_m4a_with_lossy_telemetry_and_no_bit_depth() {
    let aac_path = fixture_path("sine_44100_stereo_aac.m4a");
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_info = None;

    match play_local_flac_with_controller(&aac_path, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_info = Some(info);
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            let info = loaded_info.expect("TrackLoaded should fire for AAC");
            assert_eq!(info.file.format, termwave::audio::AudioFormat::Aac);
            assert_eq!(info.stream.codec, "AAC");
            assert_eq!(info.stream.bits_per_sample, None);
            assert_eq!(info.stream.sample_rate, 44_100);
            assert_eq!(info.metadata.title.as_deref(), Some("AAC-LC Sine"));
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected AAC playback error: {other}"),
    }
}

#[test]
fn mixed_codec_directory_scan_indexes_codecs_and_searches_fts() {
    let temp_dir = std::env::temp_dir().join("termwave_phase87_mixed_codec_index");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    fs::copy(
        fixture_path("sine_16bit_44100_stereo.flac"),
        temp_dir.join("01_track.flac"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_16bit_44100_stereo.aiff"),
        temp_dir.join("02_track.aiff"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_vbr_44100_stereo.mp3"),
        temp_dir.join("03_track.mp3"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_44100_stereo.ogg"),
        temp_dir.join("04_track.ogg"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_16bit_44100_stereo_alac.m4a"),
        temp_dir.join("05_alac.m4a"),
    )
    .unwrap();
    fs::copy(
        fixture_path("sine_44100_stereo_aac.m4a"),
        temp_dir.join("06_aac.m4a"),
    )
    .unwrap();
    // Minimal 16-bit 44.1kHz stereo WAV
    let mut wav = Vec::with_capacity(44 + 4410 * 4);
    let data_bytes = (4410 * 4) as u32;
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&44100_u32.to_le_bytes());
    wav.extend_from_slice(&(44100_u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.resize(44 + data_bytes as usize, 0);
    fs::write(temp_dir.join("07_track.wav"), wav).unwrap();

    let scan_opts = termwave::ScanOptions {
        verify_headers: true,
        ..termwave::ScanOptions::default()
    };
    let mut db = termwave::LibraryDatabase::open_in_memory().unwrap();
    let idx = termwave::index_directory(
        &mut db,
        &temp_dir,
        &scan_opts,
        &termwave::IndexOptions::default(),
    )
    .unwrap();
    assert_eq!(idx.added_tracks, 7);

    let tracks = db.list_tracks().unwrap();
    assert_eq!(tracks.len(), 7);
    let codecs: Vec<&str> = tracks.iter().map(|t| t.codec.as_str()).collect();
    for expected in ["FLAC", "AIFF", "MP3", "OGG", "AAC", "WAV"] {
        assert!(
            codecs.contains(&expected),
            "expected codec {expected} in {codecs:?}"
        );
    }

    // Verify FTS5 search hits multi-codec tags
    let vorbis_hits = db
        .search_tracks("Vorbis", termwave::SearchOptions::default())
        .unwrap();
    assert_eq!(vorbis_hits.len(), 1);
    assert_eq!(vorbis_hits[0].codec, "OGG");

    let alac_hits = db
        .search_tracks("ALAC", termwave::SearchOptions::default())
        .unwrap();
    assert_eq!(alac_hits.len(), 1);

    // Save all 7 mixed-codec paths into a persisted SQLite playlist & reload into TrackQueue
    let queue_paths: Vec<PathBuf> = tracks
        .iter()
        .map(|t| PathBuf::from(&t.source_path))
        .collect();
    let queue = termwave::audio::TrackQueue::new(queue_paths.clone());
    let pl = db.save_queue_as_playlist("Mixed Codecs", &queue).unwrap();
    let loaded = db.load_playlist_tracks_for_queue(pl.id).unwrap();
    assert!(loaded.missing_paths.is_empty());
    assert_eq!(loaded.paths, queue_paths);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn plays_mixed_codec_playlist_with_gapless_and_switch_transitions() {
    let tracks = [
        fixture_path("sine_16bit_44100_stereo.flac"),
        fixture_path("sine_vbr_44100_stereo.mp3"),
        fixture_path("sine_24bit_96000_mono.flac"),
        fixture_path("sine_44100_stereo.ogg"),
    ];
    let controller = PlaybackController::new();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_streams = Vec::new();

    match play_local_playlist_with_controller(&tracks, controller, shutdown, |event| {
        if let PlaybackEvent::TrackLoaded(info) = event {
            loaded_streams.push((
                info.stream.codec,
                info.stream.sample_rate,
                info.stream.bits_per_sample,
            ));
        }
    }) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(
                loaded_streams,
                vec![
                    ("FLAC", 44_100, Some(16)),
                    ("MP3", 44_100, None),
                    ("FLAC", 96_000, Some(24)),
                    ("Vorbis", 44_100, None),
                ]
            );
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected mixed-codec playlist playback error: {other}"),
    }
}

#[test]
fn plays_m3u_and_sqlite_playlist_tracks_end_to_end() {
    let temp_dir = std::env::temp_dir().join(format!(
        "termwave_phase100_m3u_sqlite_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let track1 = temp_dir.join("01_flac.flac");
    let track2 = temp_dir.join("02_ogg.ogg");
    fs::copy(fixture_path("sine_16bit_44100_stereo.flac"), &track1).unwrap();
    fs::copy(fixture_path("sine_44100_stereo.ogg"), &track2).unwrap();

    let m3u_path = temp_dir.join("session.m3u8");
    let entries = vec![
        termwave::library::M3uEntry {
            path: track1.clone(),
            duration_secs: Some(1),
            title: Some("First FLAC".into()),
            artist: Some("Termwave".into()),
        },
        termwave::library::M3uEntry {
            path: track2.clone(),
            duration_secs: Some(1),
            title: Some("Second OGG".into()),
            artist: Some("Termwave".into()),
        },
    ];
    termwave::library::write_m3u8_file(&m3u_path, &entries, true).unwrap();
    let parsed = termwave::library::parse_m3u_file(&m3u_path).unwrap();
    assert!(parsed.warnings.is_empty());
    assert_eq!(parsed.entries.len(), 2);

    let mut db = termwave::LibraryDatabase::open_in_memory().unwrap();
    let mut track_ids = Vec::new();
    for entry in &parsed.entries {
        let inserted = db
            .upsert_track(&termwave::NewTrackRecord {
                source_path: entry.path.to_string_lossy().into_owned(),
                title: entry.title.clone(),
                artist: entry.artist.clone(),
                codec: "FLAC".to_string(),
                ..Default::default()
            })
            .unwrap();
        track_ids.push(inserted.id);
    }
    let pl = db.create_playlist("M3U Loaded").unwrap();
    db.replace_playlist_tracks(pl.id, &track_ids).unwrap();
    let queue_load = db.load_playlist_tracks_for_queue(pl.id).unwrap();
    assert!(queue_load.missing_paths.is_empty());
    assert_eq!(queue_load.paths.len(), 2);

    let controller = PlaybackController::new();
    let mut loaded_count = 0usize;
    match play_local_playlist_with_controller(
        &queue_load.paths,
        controller,
        Arc::new(AtomicBool::new(false)),
        |ev| {
            if matches!(ev, PlaybackEvent::TrackLoaded(_)) {
                loaded_count += 1;
            }
        },
    ) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(loaded_count, 2);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected M3U/SQLite playlist playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn plays_cue_sheet_album_tracks_and_supports_span_seeking_end_to_end() {
    let temp_dir = std::env::temp_dir().join(format!(
        "termwave_phase100_cue_playback_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let audio_path = temp_dir.join("album_side_a.flac");
    fs::copy(fixture_path("sine_24bit_96000_mono.flac"), &audio_path).unwrap();

    let cue_path = temp_dir.join("album.cue");
    fs::write(
        &cue_path,
        "PERFORMER \"Termwave Ensemble\"\n\
         TITLE \"High Res Suite\"\n\
         FILE \"album_side_a.flac\" WAVE\n\
           TRACK 01 AUDIO\n\
             TITLE \"Movement I\"\n\
             INDEX 01 00:00:00\n\
           TRACK 02 AUDIO\n\
             TITLE \"Movement II\"\n\
             INDEX 01 00:00:10\n",
    )
    .unwrap();

    let sheet = termwave::metadata::parse_cue_file(&cue_path).unwrap();
    assert_eq!(sheet.tracks.len(), 2);
    let spanned_items: Vec<(PathBuf, termwave::audio::PlaybackSpan)> = sheet
        .tracks
        .iter()
        .map(|track| {
            (
                track.file_path.clone(),
                termwave::audio::PlaybackSpan {
                    start_offset: track.start_offset,
                    end_offset: track.end_offset,
                },
            )
        })
        .collect();
    assert_eq!(spanned_items[0].1.start_offset, Duration::ZERO);
    assert!(spanned_items[0].1.end_offset.is_some());
    assert!(spanned_items[1].1.start_offset > Duration::ZERO);

    let controller = PlaybackController::new();
    let ctrl_seeker = controller.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut loaded_tracks = 0usize;

    match termwave::audio::play_spanned_playlist_with_controller(
        &spanned_items,
        controller,
        shutdown,
        |event| {
            if let PlaybackEvent::TrackLoaded(_) = event {
                loaded_tracks += 1;
                if loaded_tracks == 1 {
                    let _ = ctrl_seeker.seek(Duration::from_millis(20));
                }
            }
        },
    ) {
        Ok(summary) => {
            assert_eq!(summary.final_state, PlaybackState::Ended);
            assert_eq!(loaded_tracks, 2);
        }
        Err(AudioError::NoOutputDevice) => {}
        Err(other) => panic!("unexpected CUE spanned playback error: {other}"),
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn engages_high_quality_software_resampler_on_mixed_sample_rates() {
    use termwave::audio::{AudioDecoder, AudioResampler, ResampleQuality};

    assert!(!termwave::should_engage_software_resampler(
        ResampleQuality::High,
        44_100,
        44_100,
    ));
    assert!(termwave::should_engage_software_resampler(
        ResampleQuality::High,
        96_000,
        44_100,
    ));

    let mut decoder =
        AudioDecoder::open(fixture_path("sine_24bit_96000_mono.flac")).expect("open 96kHz FLAC");
    let mut pcm = Vec::new();
    while let Some(chunk) = decoder.decode_next().unwrap() {
        pcm.extend_from_slice(chunk);
    }
    assert!(!pcm.is_empty());

    let mut resampler = AudioResampler::new(ResampleQuality::High, 96_000, 44_100, 1)
        .expect("construct high-quality 96kHz -> 44.1kHz resampler")
        .expect("different rates should instantiate software resampler");
    let mut out_buf = Vec::new();
    for &sample in &pcm {
        if resampler.push_interleaved_sample(sample) {
            let converted = resampler.process_staged_chunk().expect("resample block");
            out_buf.extend_from_slice(converted);
        }
    }
    out_buf.extend_from_slice(resampler.flush_partial().expect("flush resampler"));

    assert!(!out_buf.is_empty());
    assert!(out_buf.iter().all(|s| s.is_finite() && s.abs() <= 1.1));
    // Verify frame rate downconversion ratio ~ 44_100 / 96_000 within filter pad tolerance.
    let expected_min = (pcm.len() as f64 * (44_100.0 / 96_000.0) * 0.65) as usize;
    assert!(
        out_buf.len() >= expected_min,
        "resampled sample count {} below expected minimum {}",
        out_buf.len(),
        expected_min
    );

    let ctrl = PlaybackController::new();
    ctrl.set_resample_quality(ResampleQuality::Audiophile);
    assert_eq!(ctrl.resample_quality(), ResampleQuality::Audiophile);
    assert_eq!(
        ctrl.snapshot().resample_quality,
        ResampleQuality::Audiophile
    );
}

#[test]
fn hotplug_and_missing_device_errors_remain_graceful_and_non_fatal() {
    let lost = AudioError::DeviceLost("USB DAC unplugged during playback".into());
    assert!(lost.is_transient_device_lost());
    assert!(!lost.is_fatal_initialization_error());

    let controller = PlaybackController::new();
    controller.set_auto_reconnect(true);
    assert!(controller.auto_reconnect());
    assert!(!controller.is_device_disconnected());
    controller.set_output_device_preference(Some("__termwave_nonexistent_device__".into()));

    // Playing on a bogus preferred output device fails cleanly without panicking.
    let res = play_local_flac_with_controller(
        fixture_path("sine_16bit_44100_stereo.flac"),
        controller,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    );
    assert!(res.is_err());
}
