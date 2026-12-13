//! Now-playing view model formatting track, artist, album, playback state,
//! and source-vs-output audio properties with missing-metadata fallbacks.

use std::path::Path;
use std::time::Duration;

use ratatui::style::Color;

use crate::audio::{
    PlaybackSnapshot, PlaybackState, estimate_bitrate_kbps, format_channel_configuration,
    format_file_size, format_sample_rate_khz,
};

/// Detailed technical audio statistics for the currently loaded track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStatistics {
    /// Source stream sample rate in Hz.
    pub source_sample_rate: u32,
    /// Human-readable source sample rate (e.g. `"96 kHz (96000 Hz)"`).
    pub source_sample_rate_label: String,
    /// Estimated average bitrate in kbps when meaningful, or `None` when unknown/zero.
    pub bitrate_kbps: Option<u32>,
    /// Formatted average bitrate (e.g. `"800 kbps"`), if meaningful.
    pub bitrate_label: Option<String>,
    /// Local file size in bytes.
    pub file_size_bytes: u64,
    /// Human-readable file size (e.g. `"22.9 MB"`).
    pub file_size_label: String,
    /// Track duration when known.
    pub duration: Option<Duration>,
    /// Formatted total duration (`MM:SS`, `HH:MM:SS`, or `"--:--"`).
    pub duration_label: String,
    /// Active output device sample rate in Hz, or `None` when unavailable.
    pub output_sample_rate: Option<u32>,
    /// Human-readable output sample rate (e.g. `"48 kHz (48000 Hz)"` or `"Unavailable"`).
    pub output_sample_rate_label: String,
}

impl AudioStatistics {
    /// Formats a concise one-line summary of the audio statistics for the TUI.
    pub fn summary_line(&self) -> String {
        let src = format_sample_rate_khz(self.source_sample_rate);
        let out = self
            .output_sample_rate
            .map_or_else(|| "Unavailable".to_string(), format_sample_rate_khz);
        match &self.bitrate_label {
            Some(bitrate) => format!(
                "Src: {src} | Bitrate: {bitrate} | Size: {} | Dur: {} | Out: {out}",
                self.file_size_label, self.duration_label
            ),
            None => format!(
                "Src: {src} | Size: {} | Dur: {} | Out: {out}",
                self.file_size_label, self.duration_label
            ),
        }
    }
}

/// Formatted now-playing display fields derived from a [`PlaybackSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct NowPlayingInfo {
    /// Current engine playback state.
    pub state: PlaybackState,
    /// Human-readable state label (e.g. `"Playing"`, `"Paused"`, `"Stopped"`).
    pub state_label: &'static str,
    /// Semantic color for the playback state badge.
    pub state_color: Color,
    /// Whether a track is currently loaded in the snapshot.
    pub has_track: bool,
    /// Track title (falls back to filename if title tag is missing).
    pub title: String,
    /// Track artist (falls back to `"Unknown Artist"` when a track is loaded).
    pub artist: String,
    /// Album title with optional year (falls back to `"Unknown Album"` when a track is loaded).
    pub album: String,
    /// Source codec name (e.g. `"FLAC"`), or `"—"` when idle.
    pub codec_label: String,
    /// Source bit depth when available (e.g. `"24-bit"` or `"Unavailable"`), or `"—"` when idle.
    pub bit_depth_label: String,
    /// Source channel configuration (e.g. `"2 ch (Stereo)"`, `"6 ch (5.1)"`), or `"—"` when idle.
    pub channel_config_label: String,
    /// Full encoded source format summary (codec, bit depth, sample rate, channels).
    pub source_format_label: String,
    /// Decoded PCM representation summary distinct from the encoded source format.
    pub decoded_format_label: String,
    /// Active system audio output format summary (sample rate, channels, backend sample format).
    pub output_format_label: String,
    /// Honest verified signal-path status (`Bit-Perfect (Exclusive)` / `Exclusive (DSP Active)` / `Shared (Mixer)`).
    pub output_status_label: String,
    /// Detailed audio statistics for the loaded track, if any.
    pub stats: Option<AudioStatistics>,
    /// Single-line audio statistics summary for the Home panel.
    pub stats_line: String,
    /// Compact one-line audio summary for the bottom playback bar.
    pub audio_info: String,
    /// Formatted `elapsed / total` duration string.
    pub position_label: String,
    /// Formatted volume percentage and mute indicator.
    pub volume_label: String,
    /// Formatted ReplayGain mode and applied gain (e.g. `"RG: Off"`, `"RG: Track (-4.0 dB)"`).
    pub replay_gain_label: String,
    /// Formatted 10-band equalizer status (e.g. `"EQ: Off"`, `"EQ: Rock"`).
    pub equalizer_label: String,
    /// Optional queue position badge (e.g. `"[2/10]"`).
    pub queue_label: Option<String>,
    /// Last playback error message, if any.
    pub last_error: Option<String>,
    /// Elapsed playback position.
    pub elapsed: Duration,
    /// Total track duration, if known.
    pub duration: Option<Duration>,
    /// Formatted elapsed timestamp (`MM:SS` or `HH:MM:SS`).
    pub elapsed_label: String,
    /// Formatted total duration (`MM:SS`, `HH:MM:SS`, or `--:--`).
    pub total_label: String,
    /// Normalized progress ratio clamped to `0.0..=1.0`.
    pub progress_ratio: f64,
    /// Whether the active track supports seeking.
    pub seekable: bool,
    /// User-facing seeking capability indicator (e.g. `"Seekable"`, `"Seekable (Range)"`, `"Non-Seekable (Stream)"`).
    pub seek_status_label: String,
}

impl NowPlayingInfo {
    /// Builds a [`NowPlayingInfo`] view model from a centralized [`PlaybackSnapshot`].
    pub fn from_snapshot(snapshot: &PlaybackSnapshot) -> Self {
        let (mut state_label, state_color) = format_state_badge(snapshot.state);
        if snapshot.device_disconnected && snapshot.state == PlaybackState::Paused {
            state_label = "Paused (Device Lost)";
        }
        let elapsed_label = format_duration(snapshot.position);
        let total_label = snapshot
            .duration
            .map_or_else(|| "--:--".to_string(), format_duration);
        let position_label = format!("{elapsed_label} / {total_label}");
        let progress_ratio = compute_progress_ratio(snapshot.position, snapshot.duration);
        let volume_label = if snapshot.muted {
            format!("Vol {}% (muted)", snapshot.volume_percent)
        } else {
            format!("Vol {}%", snapshot.volume_percent)
        };
        let replay_gain_label = if !snapshot.replay_gain_result.active {
            "RG: Off".to_string()
        } else if snapshot.replay_gain_result.clipping_prevented {
            format!(
                "RG: {} ({:+.1} dB, clip-safe)",
                snapshot.replay_gain.mode, snapshot.replay_gain_result.applied_db
            )
        } else {
            format!(
                "RG: {} ({:+.1} dB)",
                snapshot.replay_gain.mode, snapshot.replay_gain_result.applied_db
            )
        };
        let equalizer_label = if snapshot.equalizer.is_neutral() {
            "EQ: Off".to_string()
        } else {
            format!("EQ: {}", snapshot.equalizer.preset)
        };
        let queue_label = match (snapshot.track_index, snapshot.track_count) {
            (Some(idx), count) if count > 1 => Some(format!("[{}/{}]", idx + 1, count)),
            _ => None,
        };

        if let Some(track) = &snapshot.track {
            let title = clean_or_fallback(track.metadata.title.as_deref(), || {
                fallback_filename(&track.file.path)
            });
            let artist =
                clean_or_fallback(track.metadata.artist.as_deref(), || "Unknown Artist".into());
            let base_album =
                clean_or_fallback(track.metadata.album.as_deref(), || "Unknown Album".into());
            let album = match track.metadata.year {
                Some(year) => format!("{base_album} ({year})"),
                None => base_album,
            };

            let codec_label = track.stream.codec.to_string();
            let bit_depth_label = track.stream.bit_depth_label();
            let channel_config_label = track.stream.channel_configuration();
            let src_rate = format_sample_rate_khz(track.stream.sample_rate);
            let out_rate = format_sample_rate_khz(track.output.sample_rate);
            let out_channels = format_channel_configuration(track.output.channels, None);

            let bitrate_kbps = estimate_bitrate_kbps(
                track.file.size_bytes,
                snapshot.duration.or(track.stream.duration),
            );
            let bitrate_label = bitrate_kbps.map(|kbps| format!("{kbps} kbps"));
            let file_size_label = format_file_size(track.file.size_bytes);
            let source_sample_rate_label = if track.stream.sample_rate > 0 {
                format!("{src_rate} ({} Hz)", track.stream.sample_rate)
            } else {
                "Unavailable".to_string()
            };
            let output_sample_rate =
                (track.output.sample_rate > 0).then_some(track.output.sample_rate);
            let output_sample_rate_label = match output_sample_rate {
                Some(rate) => format!("{out_rate} ({rate} Hz)"),
                None => "Unavailable".to_string(),
            };
            let stats = AudioStatistics {
                source_sample_rate: track.stream.sample_rate,
                source_sample_rate_label,
                bitrate_kbps,
                bitrate_label,
                file_size_bytes: track.file.size_bytes,
                file_size_label,
                duration: snapshot.duration.or(track.stream.duration),
                duration_label: total_label.clone(),
                output_sample_rate,
                output_sample_rate_label,
            };
            let stats_line = stats.summary_line();

            let source_format_label = match track.stream.bits_per_sample {
                Some(bits) => {
                    format!("{codec_label} • {bits}-bit • {src_rate} • {channel_config_label}")
                }
                None => format!(
                    "{codec_label} • {src_rate} • {channel_config_label} (bit depth unavailable)"
                ),
            };
            let decoded_format_label = format!(
                "{} • {src_rate} • {channel_config_label}",
                track.stream.decoded_sample_format()
            );
            let mut verified_output = track.output.clone();
            let replay_gain_is_off = snapshot.replay_gain.mode == crate::audio::ReplayGainMode::Off
                && !snapshot.replay_gain_result.active;
            verified_output.bit_perfect_verified = verified_output.evaluate_bit_perfect(
                track.stream.sample_rate,
                snapshot.volume_percent,
                snapshot.muted,
                replay_gain_is_off,
                snapshot.equalizer.is_neutral(),
                snapshot.software_resampling_active,
            );
            let output_status_label = verified_output.status_telemetry_label(
                track.stream.sample_rate,
                snapshot.software_resampling_active,
            );
            let output_format_label = format!(
                "{out_rate} • {out_channels} • {}",
                track.output.sample_format
            );
            let audio_info = match track.stream.bits_per_sample {
                Some(bits) => format!(
                    "{codec_label} {bits}-bit/{src_rate} {channel_config_label} [f32 PCM] -> Out {out_rate} ({})",
                    track.output.sample_format
                ),
                None => format!(
                    "{codec_label} {src_rate} {channel_config_label} [f32 PCM] -> Out {out_rate} ({})",
                    track.output.sample_format
                ),
            };

            Self {
                state: snapshot.state,
                state_label,
                state_color,
                has_track: true,
                title,
                artist,
                album,
                codec_label,
                bit_depth_label,
                channel_config_label,
                source_format_label,
                decoded_format_label,
                output_format_label,
                output_status_label,
                stats: Some(stats),
                stats_line,
                audio_info,
                position_label,
                volume_label,
                replay_gain_label,
                equalizer_label,
                queue_label,
                last_error: snapshot.last_error.clone(),
                elapsed: snapshot.position,
                duration: snapshot.duration,
                elapsed_label,
                total_label,
                progress_ratio,
                seekable: track.stream.seekable,
                seek_status_label: track.source.capabilities.seek_indicator().to_string(),
            }
        } else {
            Self {
                state: snapshot.state,
                state_label,
                state_color,
                has_track: false,
                title: "No track loaded".to_string(),
                artist: "—".to_string(),
                album: "—".to_string(),
                codec_label: "—".to_string(),
                bit_depth_label: "—".to_string(),
                channel_config_label: "—".to_string(),
                source_format_label: "No source stream".to_string(),
                decoded_format_label: "32-bit float PCM (f32) idle".to_string(),
                output_format_label: "Not initialized".to_string(),
                output_status_label: "Idle".to_string(),
                stats: None,
                stats_line: "No active audio statistics".to_string(),
                audio_info: "FLAC Lossless Engine Ready".to_string(),
                position_label,
                volume_label,
                replay_gain_label,
                equalizer_label,
                queue_label,
                last_error: snapshot.last_error.clone(),
                elapsed: snapshot.position,
                duration: snapshot.duration,
                elapsed_label,
                total_label,
                progress_ratio,
                seekable: false,
                seek_status_label: "—".to_string(),
            }
        }
    }
}

/// Computes a clamped `0.0..=1.0` progress ratio from `elapsed` and `duration`.
pub fn compute_progress_ratio(elapsed: Duration, duration: Option<Duration>) -> f64 {
    let Some(total) = duration else {
        return 0.0;
    };
    let total_secs = total.as_secs_f64();
    if total_secs <= 0.0 || !total_secs.is_finite() {
        return 0.0;
    }
    (elapsed.as_secs_f64() / total_secs).clamp(0.0, 1.0)
}

/// Computes a seek target [`Duration`] for a horizontal position `col` inside `bar_width`.
pub fn seek_target_from_column(
    col: u16,
    bar_x: u16,
    bar_width: u16,
    duration: Duration,
) -> Option<Duration> {
    if bar_width == 0 || duration.is_zero() {
        return None;
    }
    let rel = col.saturating_sub(bar_x).min(bar_width);
    let ratio = (rel as f64 / bar_width as f64).clamp(0.0, 1.0);
    Some(Duration::from_secs_f64(duration.as_secs_f64() * ratio))
}

fn format_state_badge(state: PlaybackState) -> (&'static str, Color) {
    match state {
        PlaybackState::Stopped => ("Stopped", Color::Yellow),
        PlaybackState::Loading => ("Loading", Color::Cyan),
        PlaybackState::Playing => ("Playing", Color::Green),
        PlaybackState::Paused => ("Paused", Color::Yellow),
        PlaybackState::Buffering => ("Buffering", Color::Cyan),
        PlaybackState::Seeking => ("Seeking", Color::Cyan),
        PlaybackState::Ended => ("Ended", Color::Gray),
        PlaybackState::Error => ("Error", Color::Red),
    }
}

fn clean_or_fallback(value: Option<&str>, fallback: impl FnOnce() -> String) -> String {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(fallback, str::to_string)
}

fn fallback_filename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn format_duration(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::audio::{
        AudioFormat, AudioStreamInfo, OutputDeviceInfo, PlaybackController, PlaybackTrackInfo,
        SourceDescriptor, ValidatedAudioFile,
    };
    use crate::metadata::TrackMetadata;

    use super::*;

    fn sample_snapshot(metadata: TrackMetadata, state: PlaybackState) -> PlaybackSnapshot {
        let mut snap = PlaybackController::new().snapshot();
        snap.state = state;
        snap.position = Duration::from_secs(65);
        snap.duration = Some(Duration::from_secs(240));
        snap.volume_percent = 85;
        snap.track_index = Some(1);
        snap.track_count = 5;
        snap.track = Some(PlaybackTrackInfo {
            file: ValidatedAudioFile {
                path: PathBuf::from("/music/02_midnight_groove.flac"),
                format: AudioFormat::Flac,
                size_bytes: 24_000_000,
            },
            source: SourceDescriptor::local_file("/music/02_midnight_groove.flac", 24_000_000),
            stream: AudioStreamInfo {
                codec: "FLAC",
                sample_rate: 96_000,
                channels: 2,
                channel_layout: Some("Stereo".to_string()),
                bits_per_sample: Some(24),
                duration: Some(Duration::from_secs(240)),
                total_frames: Some(96_000 * 240),
                seekable: true,
            },
            output: OutputDeviceInfo {
                name: "Default DAC".to_string(),
                sample_rate: 48_000,
                channels: 2,
                sample_format: "f32".to_string(),
                backend: "WASAPI".to_string(),
                mode: crate::audio::OutputMode::Shared,
                bit_perfect_verified: false,
                fallback_reason: None,
            },
            metadata,
            span: crate::audio::PlaybackSpan::default(),
        });
        snap
    }

    #[test]
    fn formats_now_playing_with_full_metadata() {
        let meta = TrackMetadata {
            title: Some("Midnight Groove".to_string()),
            artist: Some("Acoustic Wave".to_string()),
            album: Some("Late Night Sessions".to_string()),
            year: Some(2024),
            ..TrackMetadata::default()
        };
        let snap = sample_snapshot(meta, PlaybackState::Playing);
        let np = NowPlayingInfo::from_snapshot(&snap);

        assert!(np.has_track);
        assert_eq!(np.state_label, "Playing");
        assert_eq!(np.title, "Midnight Groove");
        assert_eq!(np.artist, "Acoustic Wave");
        assert_eq!(np.album, "Late Night Sessions (2024)");
        assert_eq!(np.codec_label, "FLAC");
        assert_eq!(np.bit_depth_label, "24-bit");
        assert_eq!(np.channel_config_label, "2 ch (Stereo)");
        assert_eq!(
            np.source_format_label,
            "FLAC • 24-bit • 96 kHz • 2 ch (Stereo)"
        );
        assert_eq!(
            np.decoded_format_label,
            "32-bit float PCM (f32) • 96 kHz • 2 ch (Stereo)"
        );
        assert_eq!(np.output_format_label, "48 kHz • 2 ch (Stereo) • f32");
        assert_eq!(
            np.audio_info,
            "FLAC 24-bit/96 kHz 2 ch (Stereo) [f32 PCM] -> Out 48 kHz (f32)"
        );
        assert_eq!(np.position_label, "01:05 / 04:00");
        assert_eq!(np.volume_label, "Vol 85%");
        assert_eq!(np.queue_label.as_deref(), Some("[2/5]"));
        assert!(np.seekable);
        assert_eq!(np.seek_status_label, "Seekable");

        let stats = np.stats.as_ref().expect("active track should have stats");
        assert_eq!(stats.source_sample_rate, 96_000);
        assert_eq!(stats.source_sample_rate_label, "96 kHz (96000 Hz)");
        assert_eq!(stats.bitrate_kbps, Some(800));
        assert_eq!(stats.bitrate_label.as_deref(), Some("800 kbps"));
        assert_eq!(stats.file_size_bytes, 24_000_000);
        assert_eq!(stats.file_size_label, "22.9 MB");
        assert_eq!(stats.duration_label, "04:00");
        assert_eq!(stats.output_sample_rate, Some(48_000));
        assert_eq!(stats.output_sample_rate_label, "48 kHz (48000 Hz)");
        assert_eq!(
            np.stats_line,
            "Src: 96 kHz | Bitrate: 800 kbps | Size: 22.9 MB | Dur: 04:00 | Out: 48 kHz"
        );
    }

    #[test]
    fn handles_missing_metadata_and_empty_snapshot_gracefully() {
        let snap = sample_snapshot(TrackMetadata::default(), PlaybackState::Paused);
        let np = NowPlayingInfo::from_snapshot(&snap);

        assert!(np.has_track);
        assert_eq!(np.state_label, "Paused");
        assert_eq!(np.title, "02_midnight_groove.flac");
        assert_eq!(np.artist, "Unknown Artist");
        assert_eq!(np.album, "Unknown Album");

        let empty_snap = PlaybackController::new().snapshot();
        let idle = NowPlayingInfo::from_snapshot(&empty_snap);
        assert!(!idle.has_track);
        assert_eq!(idle.state_label, "Stopped");
        assert_eq!(idle.title, "No track loaded");
        assert_eq!(idle.codec_label, "—");
        assert_eq!(idle.bit_depth_label, "—");
        assert_eq!(idle.channel_config_label, "—");
        assert_eq!(idle.source_format_label, "No source stream");
        assert_eq!(idle.decoded_format_label, "32-bit float PCM (f32) idle");
        assert!(idle.stats.is_none());
        assert_eq!(idle.stats_line, "No active audio statistics");

        let mut no_bps_snap = sample_snapshot(TrackMetadata::default(), PlaybackState::Playing);
        if let Some(track) = &mut no_bps_snap.track {
            track.stream.bits_per_sample = None;
            track.stream.channels = 6;
            track.stream.channel_layout = Some("5.1".to_string());
            track.output.sample_rate = 0;
        }
        no_bps_snap.duration = None;
        let no_bps_np = NowPlayingInfo::from_snapshot(&no_bps_snap);
        assert_eq!(no_bps_np.bit_depth_label, "Unavailable");
        assert_eq!(no_bps_np.channel_config_label, "6 ch (5.1)");
        assert_eq!(
            no_bps_np.source_format_label,
            "FLAC • 96 kHz • 6 ch (5.1) (bit depth unavailable)"
        );
        let no_bps_stats = no_bps_np.stats.as_ref().unwrap();
        assert_eq!(no_bps_stats.output_sample_rate, None);
        assert_eq!(no_bps_stats.output_sample_rate_label, "Unavailable");
        assert_eq!(no_bps_stats.bitrate_kbps, Some(800));
    }

    #[test]
    fn computes_progress_ratios_and_interactive_seek_targets() {
        assert_eq!(compute_progress_ratio(Duration::from_secs(30), None), 0.0);
        assert_eq!(
            compute_progress_ratio(Duration::from_secs(30), Some(Duration::ZERO)),
            0.0
        );
        assert!(
            (compute_progress_ratio(Duration::from_secs(60), Some(Duration::from_secs(240)))
                - 0.25)
                .abs()
                < 1e-9
        );
        assert_eq!(
            compute_progress_ratio(Duration::from_secs(300), Some(Duration::from_secs(240))),
            1.0
        );

        let mid = seek_target_from_column(60, 10, 100, Duration::from_secs(200)).unwrap();
        assert_eq!(mid, Duration::from_secs(100));
        assert_eq!(
            seek_target_from_column(0, 0, 0, Duration::from_secs(200)),
            None
        );
    }

    #[test]
    fn formats_honest_output_status_telemetry_for_exclusive_dsp_and_shared_paths() {
        let mut snap = sample_snapshot(TrackMetadata::default(), PlaybackState::Playing);
        let shared_np = NowPlayingInfo::from_snapshot(&snap);
        assert_eq!(shared_np.output_status_label, "Shared (Mixer) | resampled");

        if let Some(track) = &mut snap.track {
            track.output.mode = crate::audio::OutputMode::Exclusive;
            track.output.sample_rate = 96_000;
        }
        snap.volume_percent = 100;
        snap.muted = false;
        let exclusive_bp = NowPlayingInfo::from_snapshot(&snap);
        assert_eq!(exclusive_bp.output_status_label, "Bit-Perfect (Exclusive)");

        snap.volume_percent = 75;
        let exclusive_dsp = NowPlayingInfo::from_snapshot(&snap);
        assert_eq!(exclusive_dsp.output_status_label, "Exclusive (DSP Active)");

        snap.volume_percent = 100;
        if let Some(track) = &mut snap.track {
            track.output.sample_rate = 48_000;
        }
        let exclusive_resampled = NowPlayingInfo::from_snapshot(&snap);
        assert_eq!(
            exclusive_resampled.output_status_label,
            "Exclusive (DSP Active) | resampled"
        );
    }
}
