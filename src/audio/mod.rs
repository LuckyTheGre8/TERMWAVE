//! Audio engine boundary.
//!
//! This module houses the audio source validation, playback state model,
//! and future decoder, processing pipeline, and platform output backend.
//! Audio callbacks and real-time processing remain strictly isolated from
//! terminal rendering and blocking library operations.

pub mod buffer;
pub(crate) mod channel_source;
pub mod decoder;
pub mod equalizer;
pub mod http;
pub mod network;
pub mod output;
pub mod playback;
pub mod preload;
pub mod queue;
pub mod replay_gain;
pub mod resampler;
pub(crate) mod seek;
pub mod source;
pub mod validation;
pub mod visualizer;
pub mod volume;
pub(crate) mod worker;

use std::fmt;
use std::path::PathBuf;
use thiserror::Error;

pub use buffer::{
    BufferStatus, BufferedStreamSource, DEFAULT_PREBUFFER_BYTES, DEFAULT_READ_CHUNK_BYTES,
    DEFAULT_STREAM_BUFFER_BYTES, DEFAULT_UNDERRUN_TIMEOUT_MS, MAX_READ_CHUNK_BYTES,
    MAX_STREAM_BUFFER_BYTES, MIN_READ_CHUNK_BYTES, MIN_STREAM_BUFFER_BYTES, StreamBuffer,
    StreamBufferConfig, StreamBufferConsumer, StreamBufferProducer,
};
pub use decoder::{
    AudioDecoder, AudioStreamInfo, DEFAULT_SEEK_STEP, FlacDecoder, MetadataAvailability,
    SeekCapabilities, estimate_bitrate_kbps, format_channel_configuration, format_file_size,
    format_sample_rate_khz,
};
pub use equalizer::{
    EQ_BAND_COUNT, EQ_BAND_FREQUENCIES_HZ, EQ_BAND_LABELS, EqualizerConfig, EqualizerPreset,
    EqualizerProcessor, MAX_EQ_GAIN_DB, MIN_EQ_GAIN_DB, validate_band_gain_db,
};
pub use http::{
    DEFAULT_HTTP_CONNECT_TIMEOUT, DEFAULT_HTTP_MAX_REDIRECTS, DEFAULT_HTTP_MAX_RETRIES,
    DEFAULT_HTTP_READ_TIMEOUT, DEFAULT_HTTP_USER_AGENT, HttpClientConfig, HttpStreamMetadata,
    HttpStreamSource, RangeSupport, RecoveryPolicy, RecoverySnapshot, validate_http_url,
};
pub use network::{
    NetworkFileSource, NetworkLocation, parse_network_location, resolve_smb_uri,
    verify_nas_path_reachable,
};
pub use output::{
    AudioDeviceDescriptor, AudioOutput, OutputBackend, OutputCapabilities, OutputDeviceInfo,
    OutputMode, available_output_backends, detect_default_output_device, enumerate_output_devices,
    is_output_device_available, query_device_capabilities,
};
pub use playback::{
    PlaybackController, PlaybackEvent, PlaybackSnapshot, PlaybackSummary, PlaybackTrackInfo,
    QueueSnapshot, play_http_flac, play_http_flac_with_controller, play_local_flac,
    play_local_flac_span_with_controller, play_local_flac_with_controller, play_local_playlist,
    play_local_playlist_with_controller, play_network_flac, play_network_flac_with_controller,
    play_spanned_playlist_with_controller,
};
pub use preload::PreloadedTrack;
pub use queue::TrackQueue;
pub use replay_gain::{
    MAX_PREAMP_DB, MIN_PREAMP_DB, ReplayGainConfig, ReplayGainMode, ReplayGainResult,
    compute_replay_gain, db_to_linear, linear_to_db, validate_preamp_db,
};
pub use resampler::{AudioResampler, ResampleQuality, should_engage_software_resampler};
pub use seek::PlaybackSpan;
pub use source::{
    AudioSource, BoxedAudioSourceMediaBridge, LocalFileSource, MemoryAudioSource,
    NonSeekableSource, SeekBehavior, SourceCapabilities, SourceDescriptor, SourceKind,
    SourceLifecycleState,
};
pub use validation::{AudioFormat, ValidatedAudioFile, validate_audio_file};
pub use visualizer::{
    AudioSampleTap, DEFAULT_BAND_COUNT, DEFAULT_FFT_SIZE, DEFAULT_SMOOTHING, MAX_BAND_COUNT,
    MAX_FFT_SIZE, MIN_BAND_COUNT, MIN_FFT_SIZE, SpectrumAnalyzer, VisualizerConfig,
    VisualizerStyle, render_spectrum_string,
};
pub use volume::{
    DEFAULT_VOLUME, DEFAULT_VOLUME_STEP, MAX_VOLUME, MIN_VOLUME, VolumeState, prevent_clipping,
    scale_sample_safely, validate_volume, volume_from_percent,
};

/// Clearly defined lifecycle state of the playback engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    /// No active playback.
    #[default]
    Stopped,
    /// Preparing a source and initializing decoding.
    Loading,
    /// Actively outputting decoded audio samples.
    Playing,
    /// Playback suspended with position retained.
    Paused,
    /// Waiting for additional buffered audio data.
    Buffering,
    /// Repositioning the stream read cursor.
    Seeking,
    /// Current track reached end-of-stream cleanly.
    Ended,
    /// Playback halted due to a recoverable or fatal error.
    Error,
}

impl PlaybackState {
    /// Returns `true` if transitioning from `self` to `next` is valid.
    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Stopped, Self::Loading)
                | (
                    Self::Loading,
                    Self::Playing | Self::Buffering | Self::Stopped | Self::Error
                )
                | (
                    Self::Playing,
                    Self::Paused
                        | Self::Loading
                        | Self::Seeking
                        | Self::Buffering
                        | Self::Stopped
                        | Self::Ended
                        | Self::Error
                )
                | (
                    Self::Paused,
                    Self::Playing | Self::Loading | Self::Seeking | Self::Stopped | Self::Error
                )
                | (
                    Self::Buffering,
                    Self::Playing | Self::Paused | Self::Stopped | Self::Error
                )
                | (
                    Self::Seeking,
                    Self::Playing | Self::Paused | Self::Buffering | Self::Stopped | Self::Error
                )
                | (Self::Ended | Self::Error, Self::Loading | Self::Stopped)
        )
    }

    /// Validates and applies a transition from `self` to `next`.
    ///
    /// Returns [`AudioError::InvalidState`] if the transition is not permitted.
    pub fn transition_to(&mut self, next: Self) -> Result<(), AudioError> {
        if self.can_transition_to(next) {
            *self = next;
            Ok(())
        } else {
            Err(AudioError::InvalidState(format!(
                "cannot transition playback state from {self} to {next}"
            )))
        }
    }
}

impl fmt::Display for PlaybackState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Stopped => "Stopped",
            Self::Loading => "Loading",
            Self::Playing => "Playing",
            Self::Paused => "Paused",
            Self::Buffering => "Buffering",
            Self::Seeking => "Seeking",
            Self::Ended => "Ended",
            Self::Error => "Error",
        };
        f.write_str(label)
    }
}

/// Errors produced by the audio subsystem.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AudioError {
    /// Provided filesystem path is syntactically invalid or unusable.
    #[error("invalid audio file path '{}': {reason}", path.display())]
    InvalidPath {
        /// Path that failed validation.
        path: PathBuf,
        /// Explanation of why the path is invalid.
        reason: String,
    },

    /// Audio file does not exist at the specified location.
    #[error("audio file not found: '{}'", path.display())]
    FileNotFound {
        /// Missing file path.
        path: PathBuf,
    },

    /// Path exists but does not refer to a regular file.
    #[error("path is not a regular file: '{}'", path.display())]
    NotAFile {
        /// Path pointing to a directory or special file.
        path: PathBuf,
    },

    /// Insufficient permissions to inspect or read the audio file.
    #[error("permission denied accessing audio file: '{}'", path.display())]
    PermissionDenied {
        /// Unreadable file path.
        path: PathBuf,
    },

    /// File is zero bytes long and contains no audio stream.
    #[error("audio file is empty (0 bytes): '{}'", path.display())]
    EmptyFile {
        /// Empty file path.
        path: PathBuf,
    },

    /// File extension or container signature is not supported.
    #[error("unsupported audio format for '{}': {reason}", path.display())]
    UnsupportedFormat {
        /// File path with an unsupported or unrecognized format.
        path: PathBuf,
        /// Details about the unsupported extension or header.
        reason: String,
    },

    /// Audio stream uses an unsupported sample rate, channel layout, bit depth, or codec.
    #[error("unsupported audio configuration: {0}")]
    UnsupportedConfiguration(String),

    /// Audio stream could not be decoded or is corrupted.
    #[error("audio decode error: {0}")]
    DecodeError(String),

    /// Attempted an operation that is invalid in the current playback state.
    #[error("invalid playback state: {0}")]
    InvalidState(String),

    /// Provided volume level or adjustment is invalid or out of range.
    #[error("invalid audio volume: {0}")]
    InvalidVolume(String),

    /// Audio source does not support seeking operations.
    #[error("seeking unsupported: {0}")]
    SeekUnsupported(String),

    /// Failed to seek within the audio stream.
    #[error("audio seek error: {0}")]
    SeekError(String),

    /// No audio output device is available on the system.
    #[error("no audio output device available")]
    NoOutputDevice,

    /// Audio output device was disconnected or became unavailable.
    #[error("audio output device disconnected: {0}")]
    DeviceLost(String),

    /// System audio output backend failure.
    #[error("audio output backend failure: {0}")]
    Backend(String),

    /// Remote audio URL is syntactically invalid or uses an unsupported scheme.
    #[error("invalid audio stream URL '{url}': {reason}")]
    InvalidUrl {
        /// URL that failed validation.
        url: String,
        /// Explanation of why the URL is invalid.
        reason: String,
    },

    /// HTTP/HTTPS request or server response failed.
    #[error("HTTP audio source error for '{url}': {reason}")]
    HttpError {
        /// Remote URL.
        url: String,
        /// HTTP status code, if received.
        status: Option<u16>,
        /// Error description.
        reason: String,
    },

    /// Network connection or transfer timed out.
    #[error("network timeout accessing '{url}': {reason}")]
    NetworkTimeout {
        /// Remote URL.
        url: String,
        /// Timeout details.
        reason: String,
    },

    /// Remote audio transfer was interrupted unexpectedly before completion.
    #[error("audio transfer interrupted for '{url}': {reason}")]
    TransferInterrupted {
        /// Remote URL.
        url: String,
        /// Interruption details.
        reason: String,
    },

    /// Network-hosted file, SMB share, or NAS location is unreachable or unavailable.
    #[error("network location unavailable '{location}': {reason}")]
    NetworkUnavailable {
        /// Network path, UNC share, or URI.
        location: String,
        /// Explanation of why the resource could not be reached.
        reason: String,
    },

    /// Underlying I/O error while reading audio data.
    #[error("audio I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl AudioError {
    /// Returns `true` when this error represents a transient output device disconnection
    /// (such as a USB DAC or Bluetooth headset unplug) rather than a fatal media/init error.
    pub fn is_transient_device_lost(&self) -> bool {
        matches!(self, Self::DeviceLost(_))
    }

    /// Returns `true` when this error represents a non-recoverable media or setup error.
    pub fn is_fatal_initialization_error(&self) -> bool {
        !self.is_transient_device_lost()
            && matches!(
                self,
                Self::FileNotFound { .. }
                    | Self::NotAFile { .. }
                    | Self::PermissionDenied { .. }
                    | Self::EmptyFile { .. }
                    | Self::UnsupportedFormat { .. }
                    | Self::UnsupportedConfiguration(_)
                    | Self::DecodeError(_)
                    | Self::NoOutputDevice
                    | Self::InvalidUrl { .. }
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_state_defaults_to_stopped() {
        assert_eq!(PlaybackState::default(), PlaybackState::Stopped);
        assert_eq!(PlaybackState::Stopped.to_string(), "Stopped");
    }

    #[test]
    fn playback_state_allows_valid_transitions_and_rejects_invalid_ones() {
        let mut state = PlaybackState::Stopped;

        // Invalid from Stopped
        assert!(matches!(
            state.transition_to(PlaybackState::Paused),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            state.transition_to(PlaybackState::Playing),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            state.transition_to(PlaybackState::Ended),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(state, PlaybackState::Stopped);

        // Stopped -> Loading -> Playing -> Paused -> Playing -> Ended -> Stopped
        state.transition_to(PlaybackState::Loading).unwrap();
        assert!(matches!(
            state.transition_to(PlaybackState::Paused),
            Err(AudioError::InvalidState(_))
        ));
        state.transition_to(PlaybackState::Playing).unwrap();
        assert!(matches!(
            state.transition_to(PlaybackState::Playing),
            Err(AudioError::InvalidState(_))
        ));
        state.transition_to(PlaybackState::Paused).unwrap();
        assert!(matches!(
            state.transition_to(PlaybackState::Paused),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            state.transition_to(PlaybackState::Ended),
            Err(AudioError::InvalidState(_))
        ));
        state.transition_to(PlaybackState::Playing).unwrap();
        state.transition_to(PlaybackState::Ended).unwrap();
        assert!(matches!(
            state.transition_to(PlaybackState::Paused),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            state.transition_to(PlaybackState::Playing),
            Err(AudioError::InvalidState(_))
        ));
        state.transition_to(PlaybackState::Stopped).unwrap();
    }

    #[test]
    fn exhaustive_playback_state_transition_matrix() {
        let all_states = [
            (PlaybackState::Stopped, "Stopped"),
            (PlaybackState::Loading, "Loading"),
            (PlaybackState::Playing, "Playing"),
            (PlaybackState::Paused, "Paused"),
            (PlaybackState::Buffering, "Buffering"),
            (PlaybackState::Seeking, "Seeking"),
            (PlaybackState::Ended, "Ended"),
            (PlaybackState::Error, "Error"),
        ];

        for (from, label) in all_states {
            assert_eq!(from.to_string(), label);
            for (to, _) in all_states {
                let mut probe = from;
                let allowed = matches!(
                    (from, to),
                    (PlaybackState::Stopped, PlaybackState::Loading)
                        | (
                            PlaybackState::Loading,
                            PlaybackState::Playing
                                | PlaybackState::Buffering
                                | PlaybackState::Stopped
                                | PlaybackState::Error
                        )
                        | (
                            PlaybackState::Playing,
                            PlaybackState::Paused
                                | PlaybackState::Loading
                                | PlaybackState::Seeking
                                | PlaybackState::Buffering
                                | PlaybackState::Stopped
                                | PlaybackState::Ended
                                | PlaybackState::Error
                        )
                        | (
                            PlaybackState::Paused,
                            PlaybackState::Playing
                                | PlaybackState::Loading
                                | PlaybackState::Seeking
                                | PlaybackState::Stopped
                                | PlaybackState::Error
                        )
                        | (
                            PlaybackState::Buffering,
                            PlaybackState::Playing
                                | PlaybackState::Paused
                                | PlaybackState::Stopped
                                | PlaybackState::Error
                        )
                        | (
                            PlaybackState::Seeking,
                            PlaybackState::Playing
                                | PlaybackState::Paused
                                | PlaybackState::Buffering
                                | PlaybackState::Stopped
                                | PlaybackState::Error
                        )
                        | (
                            PlaybackState::Ended | PlaybackState::Error,
                            PlaybackState::Loading | PlaybackState::Stopped
                        )
                );

                assert_eq!(from.can_transition_to(to), allowed, "{from} -> {to}");
                let result = probe.transition_to(to);
                if allowed {
                    assert!(result.is_ok(), "{from} -> {to} should succeed");
                    assert_eq!(probe, to);
                } else {
                    let err = result.unwrap_err();
                    assert!(matches!(err, AudioError::InvalidState(_)));
                    assert!(err.to_string().contains(&from.to_string()));
                    assert!(err.to_string().contains(&to.to_string()));
                    assert_eq!(probe, from);
                }
            }
        }
    }

    #[test]
    fn audio_error_display_covers_all_variants() {
        let p = PathBuf::from("track.flac");
        let cases = [
            (
                AudioError::InvalidPath {
                    path: p.clone(),
                    reason: "bad syntax".into(),
                },
                "invalid audio file path 'track.flac': bad syntax",
            ),
            (
                AudioError::FileNotFound { path: p.clone() },
                "audio file not found: 'track.flac'",
            ),
            (
                AudioError::NotAFile { path: p.clone() },
                "path is not a regular file: 'track.flac'",
            ),
            (
                AudioError::PermissionDenied { path: p.clone() },
                "permission denied accessing audio file: 'track.flac'",
            ),
            (
                AudioError::EmptyFile { path: p.clone() },
                "audio file is empty (0 bytes): 'track.flac'",
            ),
            (
                AudioError::UnsupportedFormat {
                    path: p,
                    reason: "mp3".into(),
                },
                "unsupported audio format for 'track.flac': mp3",
            ),
            (
                AudioError::UnsupportedConfiguration("rate".into()),
                "unsupported audio configuration: rate",
            ),
            (
                AudioError::DecodeError("crc".into()),
                "audio decode error: crc",
            ),
            (
                AudioError::InvalidState("stopped".into()),
                "invalid playback state: stopped",
            ),
            (
                AudioError::InvalidVolume("negative".into()),
                "invalid audio volume: negative",
            ),
            (
                AudioError::SeekUnsupported("live".into()),
                "seeking unsupported: live",
            ),
            (AudioError::SeekError("oob".into()), "audio seek error: oob"),
            (
                AudioError::NoOutputDevice,
                "no audio output device available",
            ),
            (
                AudioError::DeviceLost("dac".into()),
                "audio output device disconnected: dac",
            ),
            (
                AudioError::Backend("wasapi".into()),
                "audio output backend failure: wasapi",
            ),
            (
                AudioError::InvalidUrl {
                    url: "ftp://x".into(),
                    reason: "scheme".into(),
                },
                "invalid audio stream URL 'ftp://x': scheme",
            ),
            (
                AudioError::HttpError {
                    url: "https://x/a.flac".into(),
                    status: Some(404),
                    reason: "not found".into(),
                },
                "HTTP audio source error for 'https://x/a.flac': not found",
            ),
            (
                AudioError::NetworkTimeout {
                    url: "https://x/a.flac".into(),
                    reason: "timed out".into(),
                },
                "network timeout accessing 'https://x/a.flac': timed out",
            ),
            (
                AudioError::TransferInterrupted {
                    url: "https://x/a.flac".into(),
                    reason: "reset".into(),
                },
                "audio transfer interrupted for 'https://x/a.flac': reset",
            ),
            (
                AudioError::NetworkUnavailable {
                    location: "smb://nas/music".into(),
                    reason: "offline".into(),
                },
                "network location unavailable 'smb://nas/music': offline",
            ),
            (
                AudioError::Io(std::io::Error::other("read fail")),
                "audio I/O error: read fail",
            ),
        ];

        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected);
        }
    }
}
