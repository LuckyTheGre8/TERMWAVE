//! Linux MPRIS D-Bus (`org.mpris.MediaPlayer2` / `org.mpris.MediaPlayer2.Player`)
//! state mapping and isolated background D-Bus server bridge.

use std::ffi::OsStr;
use std::path::Path;

use crate::audio::{PlaybackSnapshot, PlaybackState};

/// MPRIS specification string values for `PlaybackStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MprisPlaybackStatus {
    Playing,
    Paused,
    Stopped,
}

impl MprisPlaybackStatus {
    /// Returns the exact D-Bus string expected by `org.mpris.MediaPlayer2.Player.PlaybackStatus`.
    pub const fn as_mpris_str(self) -> &'static str {
        match self {
            Self::Playing => "Playing",
            Self::Paused => "Paused",
            Self::Stopped => "Stopped",
        }
    }
}

/// Cross-platform MPRIS metadata and capability view synchronized from [`PlaybackSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct MprisMetadataSnapshot {
    pub playback_status: MprisPlaybackStatus,
    pub track_id: String,
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub length_micros: Option<i64>,
    pub position_micros: i64,
    pub volume: f64,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_seek: bool,
}

impl MprisMetadataSnapshot {
    /// Converts a centralized [`PlaybackSnapshot`] into an MPRIS specification snapshot.
    pub fn from_playback_snapshot(snapshot: &PlaybackSnapshot) -> Self {
        let playback_status = match snapshot.state {
            PlaybackState::Playing | PlaybackState::Buffering | PlaybackState::Seeking => {
                MprisPlaybackStatus::Playing
            }
            PlaybackState::Paused => MprisPlaybackStatus::Paused,
            PlaybackState::Stopped
            | PlaybackState::Loading
            | PlaybackState::Ended
            | PlaybackState::Error => MprisPlaybackStatus::Stopped,
        };

        let position_micros = i64::try_from(snapshot.position.as_micros()).unwrap_or(i64::MAX);
        let volume = if snapshot.muted {
            0.0
        } else {
            f64::from(snapshot.volume.clamp(0.0, 1.0))
        };

        let (track_id, title, artists, album, length_micros) = if let Some(track) = &snapshot.track
        {
            let idx = snapshot.track_index.unwrap_or(0);
            let tid = format!("/org/mpris/MediaPlayer2/termwave/track/{idx}");
            let title = track
                .metadata
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    track
                        .file
                        .path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                });
            let artists = track
                .metadata
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|a| vec![a.to_string()])
                .unwrap_or_default();
            let album = track
                .metadata
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let length_micros = snapshot
                .duration
                .or(track.stream.duration)
                .map(|d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            (tid, title, artists, album, length_micros)
        } else {
            (
                "/org/mpris/MediaPlayer2/TrackList/NoTrack".to_string(),
                None,
                Vec::new(),
                None,
                None,
            )
        };

        Self {
            playback_status,
            track_id,
            title,
            artists,
            album,
            length_micros,
            position_micros,
            volume,
            can_go_next: snapshot.has_next,
            can_go_previous: snapshot.has_previous,
            can_play: snapshot.track.is_some(),
            can_pause: snapshot.track.is_some(),
            can_seek: snapshot.is_seekable,
        }
    }
}

/// Returns ordered D-Bus well-known name candidates (`org.mpris.MediaPlayer2.termwave`
/// followed by an instance-qualified fallback).
pub fn mpris_bus_name_candidates(pid: u32) -> [String; 2] {
    [
        "org.mpris.MediaPlayer2.termwave".to_string(),
        format!("org.mpris.MediaPlayer2.termwave.instance{pid}"),
    ]
}

/// Checks whether a Linux D-Bus session bus address or runtime socket looks present so headless
/// SSH sessions and containers skip D-Bus connection attempts softly without noise or crashes.
pub fn should_attempt_dbus_session_from_env(
    dbus_session_bus_address: Option<&OsStr>,
    xdg_runtime_dir: Option<&Path>,
) -> bool {
    if let Some(addr) = dbus_session_bus_address
        && !addr.to_string_lossy().trim().is_empty()
    {
        return true;
    }
    xdg_runtime_dir.is_some_and(|dir| dir.join("bus").exists())
}

#[cfg(target_os = "linux")]
pub(crate) fn should_attempt_dbus_session() -> bool {
    let addr = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
    should_attempt_dbus_session_from_env(addr.as_deref(), xdg.as_deref())
}

#[cfg(target_os = "linux")]
pub(crate) fn spawn_mpris_bridge(
    controller: crate::audio::PlaybackController,
    local_shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    parent_shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let handle = std::thread::Builder::new()
        .name("termwave-mpris".to_string())
        .spawn(move || {
            linux_dbus::run_mpris_server_loop(controller, local_shutdown, parent_shutdown);
        })
        .ok();
    handle
}

#[cfg(target_os = "linux")]
mod linux_dbus {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use zbus::blocking::connection::Builder as ConnectionBuilder;
    use zbus::interface;
    use zbus::object_server::SignalEmitter;
    use zbus::zvariant::{ObjectPath, OwnedValue, Str, Value};

    use crate::audio::PlaybackController;

    use super::{MprisMetadataSnapshot, mpris_bus_name_candidates};
    use crate::media_controls::{MediaControlCommand, apply_media_command};

    const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";

    struct MprisRoot {
        shutdown: Arc<AtomicBool>,
    }

    #[interface(name = "org.mpris.MediaPlayer2")]
    impl MprisRoot {
        async fn raise(&self) {}

        async fn quit(&self) {
            self.shutdown.store(true, Ordering::Release);
        }

        #[zbus(property)]
        async fn can_quit(&self) -> bool {
            true
        }

        #[zbus(property)]
        async fn can_raise(&self) -> bool {
            false
        }

        #[zbus(property)]
        async fn has_track_list(&self) -> bool {
            false
        }

        #[zbus(property)]
        async fn identity(&self) -> &str {
            "Termwave"
        }

        #[zbus(property)]
        async fn desktop_entry(&self) -> &str {
            "termwave"
        }

        #[zbus(property)]
        async fn supported_uri_schemes(&self) -> Vec<&'static str> {
            vec!["file", "http", "https"]
        }

        #[zbus(property)]
        async fn supported_mime_types(&self) -> Vec<&'static str> {
            vec![
                "audio/flac",
                "audio/mpeg",
                "audio/ogg",
                "audio/wav",
                "audio/aiff",
                "audio/mp4",
                "audio/aac",
            ]
        }
    }

    struct MprisPlayer {
        controller: PlaybackController,
        state: Arc<Mutex<MprisMetadataSnapshot>>,
    }

    impl MprisPlayer {
        fn snapshot(&self) -> MprisMetadataSnapshot {
            self.state.lock().map(|g| g.clone()).unwrap_or_else(|_| {
                MprisMetadataSnapshot::from_playback_snapshot(&self.controller.snapshot())
            })
        }
    }

    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl MprisPlayer {
        async fn next(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::Next);
        }

        async fn previous(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::Previous);
        }

        async fn pause(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::Pause);
        }

        async fn play_pause(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::PlayPause);
        }

        async fn stop(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::Stop);
        }

        async fn play(&self) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::Play);
        }

        async fn seek(&self, offset: i64) {
            let _ = apply_media_command(
                &self.controller,
                MediaControlCommand::SeekRelativeMicros(offset),
            );
        }

        async fn set_position(&self, _track_id: ObjectPath<'_>, position: i64) {
            if position >= 0 {
                let _ = apply_media_command(
                    &self.controller,
                    MediaControlCommand::SeekAbsolute(Duration::from_micros(position as u64)),
                );
            }
        }

        async fn open_uri(&self, _uri: &str) {}

        #[zbus(signal)]
        async fn seeked(ctxt: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

        #[zbus(property)]
        async fn playback_status(&self) -> &'static str {
            self.snapshot().playback_status.as_mpris_str()
        }

        #[zbus(property)]
        async fn loop_status(&self) -> &'static str {
            "None"
        }

        #[zbus(property)]
        async fn rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        async fn shuffle(&self) -> bool {
            false
        }

        #[zbus(property)]
        async fn metadata(&self) -> HashMap<String, OwnedValue> {
            let snap = self.snapshot();
            let mut map = HashMap::new();
            if let Ok(path) = ObjectPath::try_from(snap.track_id.as_str()) {
                let val: Value<'_> = path.into();
                if let Ok(owned) = OwnedValue::try_from(val) {
                    map.insert("mpris:trackid".to_string(), owned);
                }
            }
            if let Some(len) = snap.length_micros {
                map.insert("mpris:length".to_string(), OwnedValue::from(len));
            }
            if let Some(title) = snap.title {
                let val: Value<'_> = Str::from(title).into();
                if let Ok(owned) = OwnedValue::try_from(val) {
                    map.insert("xesam:title".to_string(), owned);
                }
            }
            if !snap.artists.is_empty()
                && let Ok(owned) = OwnedValue::try_from(Value::from(snap.artists))
            {
                map.insert("xesam:artist".to_string(), owned);
            }
            if let Some(album) = snap.album {
                let val: Value<'_> = Str::from(album).into();
                if let Ok(owned) = OwnedValue::try_from(val) {
                    map.insert("xesam:album".to_string(), owned);
                }
            }
            map
        }

        #[zbus(property)]
        async fn volume(&self) -> f64 {
            self.snapshot().volume
        }

        #[zbus(property(emits_changed_signal = "true"))]
        async fn set_volume(&self, volume: f64) {
            let _ = apply_media_command(&self.controller, MediaControlCommand::SetVolume(volume));
        }

        #[zbus(property)]
        async fn position(&self) -> i64 {
            i64::try_from(self.controller.position().as_micros()).unwrap_or(i64::MAX)
        }

        #[zbus(property)]
        async fn minimum_rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        async fn maximum_rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        async fn can_go_next(&self) -> bool {
            self.snapshot().can_go_next
        }

        #[zbus(property)]
        async fn can_go_previous(&self) -> bool {
            self.snapshot().can_go_previous
        }

        #[zbus(property)]
        async fn can_play(&self) -> bool {
            self.snapshot().can_play
        }

        #[zbus(property)]
        async fn can_pause(&self) -> bool {
            self.snapshot().can_pause
        }

        #[zbus(property)]
        async fn can_seek(&self) -> bool {
            self.snapshot().can_seek
        }

        #[zbus(property)]
        async fn can_control(&self) -> bool {
            true
        }
    }

    pub(crate) fn run_mpris_server_loop(
        controller: PlaybackController,
        local_shutdown: Arc<AtomicBool>,
        parent_shutdown: Arc<AtomicBool>,
    ) {
        let initial = MprisMetadataSnapshot::from_playback_snapshot(&controller.snapshot());
        let shared_state = Arc::new(Mutex::new(initial.clone()));
        let rx = controller.subscribe();

        let builder = match ConnectionBuilder::session() {
            Ok(b) => b,
            Err(err) => {
                tracing::debug!(error = %err, "D-Bus session unavailable; MPRIS bridge disabled");
                return;
            }
        };
        let Ok(builder) = builder.serve_at(
            OBJECT_PATH,
            MprisRoot {
                shutdown: Arc::clone(&parent_shutdown),
            },
        ) else {
            return;
        };
        let Ok(builder) = builder.serve_at(
            OBJECT_PATH,
            MprisPlayer {
                controller: controller.clone(),
                state: Arc::clone(&shared_state),
            },
        ) else {
            return;
        };
        let connection = match builder.build() {
            Ok(conn) => conn,
            Err(err) => {
                tracing::debug!(error = %err, "failed connecting D-Bus session for MPRIS");
                return;
            }
        };

        let candidates = mpris_bus_name_candidates(std::process::id());
        let mut registered = false;
        for name in &candidates {
            if connection.request_name(name.as_str()).is_ok() {
                tracing::info!(bus_name = %name, "Linux MPRIS media controls registered");
                registered = true;
                break;
            }
        }
        if !registered {
            tracing::debug!("unable to claim an MPRIS well-known bus name; continuing silently");
            return;
        }

        let iface_ref = connection
            .object_server()
            .interface::<_, MprisPlayer>(OBJECT_PATH)
            .ok();
        let mut prev = initial;

        while !local_shutdown.load(Ordering::Acquire) && !parent_shutdown.load(Ordering::Acquire) {
            let next_snap = match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(snap) => MprisMetadataSnapshot::from_playback_snapshot(&snap),
                Err(_) => continue,
            };

            if let Ok(mut guard) = shared_state.lock() {
                *guard = next_snap.clone();
            }

            if let Some(ref iface) = iface_ref {
                let inner_ref = iface.inner();
                let ctxt = SignalEmitter::new(&connection, OBJECT_PATH).ok();
                if let Some(ctxt) = ctxt {
                    zbus::block_on(async {
                        let iface_guard = inner_ref.get().await;
                        if next_snap.playback_status != prev.playback_status {
                            let _ = iface_guard.playback_status_changed(&ctxt).await;
                        }
                        if next_snap.title != prev.title
                            || next_snap.artists != prev.artists
                            || next_snap.album != prev.album
                            || next_snap.track_id != prev.track_id
                        {
                            let _ = iface_guard.metadata_changed(&ctxt).await;
                        }
                        if (next_snap.volume - prev.volume).abs() > f64::EPSILON {
                            let _ = iface_guard.volume_changed(&ctxt).await;
                        }
                        if next_snap.can_go_next != prev.can_go_next {
                            let _ = iface_guard.can_go_next_changed(&ctxt).await;
                        }
                        if next_snap.can_go_previous != prev.can_go_previous {
                            let _ = iface_guard.can_go_previous_changed(&ctxt).await;
                        }
                        if next_snap.can_seek != prev.can_seek {
                            let _ = iface_guard.can_seek_changed(&ctxt).await;
                        }
                    });
                }
            }
            prev = next_snap;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::audio::{
        AudioFormat, AudioStreamInfo, OutputDeviceInfo, OutputMode, PlaybackController,
        PlaybackSpan, PlaybackTrackInfo, SourceDescriptor, ValidatedAudioFile,
    };
    use crate::metadata::TrackMetadata;

    use super::*;

    #[test]
    fn maps_playback_snapshots_to_spec_compliant_mpris_metadata() {
        let controller = PlaybackController::new();
        let idle = MprisMetadataSnapshot::from_playback_snapshot(&controller.snapshot());
        assert_eq!(idle.playback_status, MprisPlaybackStatus::Stopped);
        assert_eq!(idle.track_id, "/org/mpris/MediaPlayer2/TrackList/NoTrack");
        assert!(!idle.can_play);

        let mut snap = controller.snapshot();
        snap.state = PlaybackState::Playing;
        snap.position = Duration::from_secs(30);
        snap.duration = Some(Duration::from_secs(240));
        snap.is_seekable = true;
        snap.has_next = true;
        snap.volume = 0.8;
        snap.track_index = Some(2);
        snap.track = Some(PlaybackTrackInfo {
            file: ValidatedAudioFile {
                path: PathBuf::from("/music/track.flac"),
                format: AudioFormat::Flac,
                size_bytes: 12_000_000,
            },
            source: SourceDescriptor::local_file("/music/track.flac", 12_000_000),
            stream: AudioStreamInfo {
                codec: "FLAC",
                sample_rate: 96_000,
                bits_per_sample: Some(24),
                channels: 2,
                channel_layout: Some("Stereo".to_string()),
                duration: Some(Duration::from_secs(240)),
                total_frames: Some(96_000 * 240),
                seekable: true,
            },
            output: OutputDeviceInfo::uninitialized(),
            metadata: TrackMetadata {
                title: Some("Midnight".to_string()),
                artist: Some("Termwave Artist".to_string()),
                album: Some("Hi-Fi Demos".to_string()),
                ..TrackMetadata::default()
            },
            span: PlaybackSpan::default(),
        });
        snap.output_mode = OutputMode::Shared;

        let active = MprisMetadataSnapshot::from_playback_snapshot(&snap);
        assert_eq!(active.playback_status, MprisPlaybackStatus::Playing);
        assert_eq!(active.track_id, "/org/mpris/MediaPlayer2/termwave/track/2");
        assert_eq!(active.title.as_deref(), Some("Midnight"));
        assert_eq!(active.artists, vec!["Termwave Artist".to_string()]);
        assert_eq!(active.album.as_deref(), Some("Hi-Fi Demos"));
        assert_eq!(active.length_micros, Some(240_000_000));
        assert_eq!(active.position_micros, 30_000_000);
        assert!((active.volume - 0.8).abs() < 1e-6);
        assert!(active.can_go_next);
        assert!(active.can_seek);

        snap.muted = true;
        assert_eq!(
            MprisMetadataSnapshot::from_playback_snapshot(&snap).volume,
            0.0
        );
    }

    #[test]
    fn generates_bus_names_and_detects_missing_dbus_session_softly() {
        let names = mpris_bus_name_candidates(4242);
        assert_eq!(
            names,
            [
                "org.mpris.MediaPlayer2.termwave".to_string(),
                "org.mpris.MediaPlayer2.termwave.instance4242".to_string()
            ]
        );

        assert!(!should_attempt_dbus_session_from_env(None, None));
        assert!(!should_attempt_dbus_session_from_env(
            Some(OsStr::new("   ")),
            Some(Path::new("/nonexistent/termwave_test_dbus_dir"))
        ));
        assert!(should_attempt_dbus_session_from_env(
            Some(OsStr::new("unix:path=/run/user/1000/bus")),
            None
        ));
    }
}
