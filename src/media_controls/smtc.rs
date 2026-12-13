//! Windows SystemMediaTransportControls (SMTC) metadata mapping and safe WinRT bridge.
//!
//! Exposes active [`NowPlayingInfo`] metadata and transport status to the Windows media
//! overlay cleanly without requiring a Win32 `HWND`, failing softly when running in
//! non-interactive or headless test sessions, and routing hardware media key presses
//! (`Play`, `Pause`, `Next`, `Previous`, `Stop`) into [`crate::audio::PlaybackController`].

use crate::audio::{PlaybackSnapshot, PlaybackState};
use crate::tui::NowPlayingInfo;

use super::MediaControlCommand;

/// Normalized SMTC playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtcPlaybackState {
    Playing,
    Paused,
    Stopped,
}

/// Platform-independent SMTC metadata & button availability snapshot derived from
/// [`NowPlayingInfo`] and [`PlaybackSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtcMetadataSnapshot {
    pub status: SmtcPlaybackState,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_stop: bool,
}

impl SmtcMetadataSnapshot {
    /// Builds an SMTC metadata snapshot cleanly from [`NowPlayingInfo`] and [`PlaybackSnapshot`].
    pub fn from_now_playing_info(np: &NowPlayingInfo, snapshot: &PlaybackSnapshot) -> Self {
        let status = match np.state {
            PlaybackState::Playing | PlaybackState::Buffering | PlaybackState::Seeking => {
                SmtcPlaybackState::Playing
            }
            PlaybackState::Paused => SmtcPlaybackState::Paused,
            PlaybackState::Stopped
            | PlaybackState::Loading
            | PlaybackState::Ended
            | PlaybackState::Error => SmtcPlaybackState::Stopped,
        };

        let raw_title = if np.has_track {
            snapshot
                .track
                .as_ref()
                .and_then(|t| t.metadata.title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| np.title.clone())
        } else {
            String::new()
        };

        let artist = if np.has_track {
            np.artist.clone()
        } else {
            String::new()
        };
        let album = if np.has_track {
            np.album.clone()
        } else {
            String::new()
        };

        Self {
            status,
            has_track: np.has_track,
            title: raw_title,
            artist,
            album,
            can_play: np.has_track,
            can_pause: np.has_track,
            can_next: snapshot.has_next,
            can_previous: snapshot.has_previous,
            can_stop: np.has_track && status != SmtcPlaybackState::Stopped,
        }
    }
}

/// Maps Windows `SystemMediaTransportControlsButton` integer codes to [`MediaControlCommand`].
///
/// Button constants match `Windows.Media.SystemMediaTransportControlsButton`:
/// `Play = 0`, `Pause = 1`, `Stop = 2`, `Next = 6`, `Previous = 7`.
pub fn map_smtc_button_code(button_code: i32) -> Option<MediaControlCommand> {
    match button_code {
        0 => Some(MediaControlCommand::Play),
        1 => Some(MediaControlCommand::Pause),
        2 => Some(MediaControlCommand::Stop),
        6 => Some(MediaControlCommand::Next),
        7 => Some(MediaControlCommand::Previous),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) fn spawn_smtc_bridge(
    controller: crate::audio::PlaybackController,
    local_shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    parent_shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("termwave-smtc".to_string())
        .spawn(move || {
            win_smtc::run_smtc_loop(controller, local_shutdown, parent_shutdown);
        })
        .ok()
}

#[cfg(windows)]
mod win_smtc {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows::Foundation::TypedEventHandler;
    use windows::Media::Playback::MediaPlayer;
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::core::HSTRING;

    use crate::audio::PlaybackController;
    use crate::media_controls::apply_media_command;
    use crate::tui::NowPlayingInfo;

    use super::{SmtcMetadataSnapshot, SmtcPlaybackState, map_smtc_button_code};

    pub(crate) fn run_smtc_loop(
        controller: PlaybackController,
        local_shutdown: Arc<AtomicBool>,
        parent_shutdown: Arc<AtomicBool>,
    ) {
        let _ = wasapi::initialize_mta();

        let player = match MediaPlayer::new() {
            Ok(p) => p,
            Err(err) => {
                tracing::debug!(error = %err, "Windows MediaPlayer SMTC unavailable; disabled");
                return;
            }
        };
        if let Ok(cmd_mgr) = player.CommandManager() {
            let _ = cmd_mgr.SetIsEnabled(false);
        }
        let smtc = match player.SystemMediaTransportControls() {
            Ok(controls) => controls,
            Err(err) => {
                tracing::debug!(error = %err, "Windows SMTC interface unavailable; disabled");
                return;
            }
        };

        let _ = smtc.SetIsEnabled(true);
        let _ = smtc.SetIsPlayEnabled(true);
        let _ = smtc.SetIsPauseEnabled(true);
        let _ = smtc.SetIsStopEnabled(true);

        let cmd_controller = controller.clone();
        let handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args.as_ref()
                && let Ok(button) = args.Button()
                && let Some(cmd) = map_smtc_button_code(button.0)
            {
                let _ = apply_media_command(&cmd_controller, cmd);
            }
            Ok(())
        });

        let token = smtc.ButtonPressed(&handler).ok();
        let rx = controller.subscribe();

        let initial_snap = controller.snapshot();
        let initial_np = NowPlayingInfo::from_snapshot(&initial_snap);
        let mut prev = SmtcMetadataSnapshot::from_now_playing_info(&initial_np, &initial_snap);
        apply_smtc_metadata(&smtc, &prev);

        tracing::info!("Windows SMTC media controls active");

        while !local_shutdown.load(Ordering::Acquire) && !parent_shutdown.load(Ordering::Acquire) {
            let snap = match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(snap) => snap,
                Err(_) => continue,
            };
            let np = NowPlayingInfo::from_snapshot(&snap);
            let next = SmtcMetadataSnapshot::from_now_playing_info(&np, &snap);
            if next != prev {
                apply_smtc_metadata(&smtc, &next);
                prev = next;
            }
        }

        if let Some(tok) = token {
            let _ = smtc.RemoveButtonPressed(tok);
        }
        let _ = smtc.SetIsEnabled(false);
        drop(player);
    }

    fn apply_smtc_metadata(smtc: &SystemMediaTransportControls, info: &SmtcMetadataSnapshot) {
        let status = match info.status {
            SmtcPlaybackState::Playing => MediaPlaybackStatus::Playing,
            SmtcPlaybackState::Paused => MediaPlaybackStatus::Paused,
            SmtcPlaybackState::Stopped => MediaPlaybackStatus::Stopped,
        };
        let _ = smtc.SetPlaybackStatus(status);
        let _ = smtc.SetIsPlayEnabled(info.can_play);
        let _ = smtc.SetIsPauseEnabled(info.can_pause);
        let _ = smtc.SetIsNextEnabled(info.can_next);
        let _ = smtc.SetIsPreviousEnabled(info.can_previous);
        let _ = smtc.SetIsStopEnabled(info.can_stop);

        if let Ok(updater) = smtc.DisplayUpdater() {
            let _ = updater.SetType(MediaPlaybackType::Music);
            if let Ok(music) = updater.MusicProperties() {
                let _ = music.SetTitle(&HSTRING::from(&info.title));
                let _ = music.SetArtist(&HSTRING::from(&info.artist));
                let _ = music.SetAlbumTitle(&HSTRING::from(&info.album));
            }
            let _ = updater.Update();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::audio::{
        AudioFormat, AudioStreamInfo, OutputDeviceInfo, PlaybackController, PlaybackSpan,
        PlaybackTrackInfo, SourceDescriptor, ValidatedAudioFile,
    };
    use crate::metadata::TrackMetadata;

    use super::*;

    #[test]
    fn maps_now_playing_info_and_hardware_keys_to_smtc_snapshot() {
        let controller = PlaybackController::new();
        let idle_snap = controller.snapshot();
        let idle_np = NowPlayingInfo::from_snapshot(&idle_snap);
        let idle_smtc = SmtcMetadataSnapshot::from_now_playing_info(&idle_np, &idle_snap);
        assert_eq!(idle_smtc.status, SmtcPlaybackState::Stopped);
        assert!(!idle_smtc.has_track);
        assert!(idle_smtc.title.is_empty());

        let mut active_snap = controller.snapshot();
        active_snap.state = PlaybackState::Playing;
        active_snap.has_next = true;
        active_snap.has_previous = false;
        active_snap.duration = Some(Duration::from_secs(180));
        active_snap.track = Some(PlaybackTrackInfo {
            file: ValidatedAudioFile {
                path: PathBuf::from("/music/song.flac"),
                format: AudioFormat::Flac,
                size_bytes: 9_000_000,
            },
            source: SourceDescriptor::local_file("/music/song.flac", 9_000_000),
            stream: AudioStreamInfo {
                codec: "FLAC",
                sample_rate: 44_100,
                bits_per_sample: Some(16),
                channels: 2,
                channel_layout: Some("Stereo".to_string()),
                duration: Some(Duration::from_secs(180)),
                total_frames: Some(44_100 * 180),
                seekable: true,
            },
            output: OutputDeviceInfo::uninitialized(),
            metadata: TrackMetadata {
                title: Some("Billie Jean".to_string()),
                artist: Some("Michael Jackson".to_string()),
                album: Some("Thriller".to_string()),
                year: Some(1982),
                ..TrackMetadata::default()
            },
            span: PlaybackSpan::default(),
        });

        let np = NowPlayingInfo::from_snapshot(&active_snap);
        let smtc = SmtcMetadataSnapshot::from_now_playing_info(&np, &active_snap);
        assert_eq!(smtc.status, SmtcPlaybackState::Playing);
        assert_eq!(smtc.title, "Billie Jean");
        assert_eq!(smtc.artist, "Michael Jackson");
        assert_eq!(smtc.album, "Thriller (1982)");
        assert!(smtc.can_play);
        assert!(smtc.can_pause);
        assert!(smtc.can_next);
        assert!(!smtc.can_previous);
        assert!(smtc.can_stop);

        assert_eq!(map_smtc_button_code(0), Some(MediaControlCommand::Play));
        assert_eq!(map_smtc_button_code(1), Some(MediaControlCommand::Pause));
        assert_eq!(map_smtc_button_code(2), Some(MediaControlCommand::Stop));
        assert_eq!(map_smtc_button_code(6), Some(MediaControlCommand::Next));
        assert_eq!(map_smtc_button_code(7), Some(MediaControlCommand::Previous));
        assert_eq!(map_smtc_button_code(99), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_smtc_bridge_starts_and_stops_cleanly_even_in_headless_runner() {
        let controller = PlaybackController::new();
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = crate::media_controls::MediaControlsHandle::start(&controller, true, shutdown);
        assert_eq!(handle.backend_name(), "SMTC (Windows)");
        drop(handle);
    }
}
