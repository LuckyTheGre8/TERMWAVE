//! Audio engine boundary.
//!
//! This module houses the audio source validation, playback state model,
//! and future decoder, processing pipeline, and platform output backend.
//! Audio callbacks and real-time processing remain strictly isolated from
//! terminal rendering and blocking library operations.

pub mod buffer;
pub mod decoder;
pub mod equalizer;
pub mod http;
pub mod network;
pub mod output;
pub mod playback;
pub mod queue;
pub mod replay_gain;
pub mod source;
pub mod validation;
pub mod visualizer;
pub mod volume;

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
    AudioStreamInfo, DEFAULT_SEEK_STEP, FlacDecoder, MetadataAvailability, SeekCapabilities,
    estimate_bitrate_kbps, format_channel_configuration, format_file_size, format_sample_rate_khz,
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
    PreloadedTrack, QueueSnapshot, play_http_flac, play_http_flac_with_controller, play_local_flac,
    play_local_flac_with_controller, play_local_playlist, play_local_playlist_with_controller,
    play_network_flac, play_network_flac_with_controller,
};
pub use queue::TrackQueue;
pub use replay_gain::{
    MAX_PREAMP_DB, MIN_PREAMP_DB, ReplayGainConfig, ReplayGainMode, ReplayGainResult,
    compute_replay_gain, db_to_linear, linear_to_db, validate_preamp_db,
};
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
}
