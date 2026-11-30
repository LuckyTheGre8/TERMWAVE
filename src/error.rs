//! Centralized error types and result conventions for Termwave.
//!
//! Subsystem modules define focused domain errors with `thiserror`,
//! `TermwaveError` unifies them for library callers, and the binary/CLI
//! boundary propagates errors via `anyhow::Result`.

use thiserror::Error;

use crate::audio::AudioError;
use crate::config::ConfigError;
use crate::library::LibraryError;
use crate::metadata::MetadataError;
use crate::tui::TuiError;

/// Crate-wide `Result` alias using [`TermwaveError`].
pub type Result<T> = std::result::Result<T, TermwaveError>;

/// Top-level error unifying subsystem failures across Termwave.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TermwaveError {
    /// Failure originating in the audio engine subsystem.
    #[error("audio error: {0}")]
    Audio(#[from] AudioError),

    /// Failure originating in metadata or artwork extraction.
    #[error("metadata error: {0}")]
    Metadata(#[from] MetadataError),

    /// Failure originating in library scanning or persistence.
    #[error("library error: {0}")]
    Library(#[from] LibraryError),

    /// Failure originating in configuration loading or validation.
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),

    /// Failure originating in the terminal user interface.
    #[error("terminal UI error: {0}")]
    Tui(#[from] TuiError),

    /// Uncategorized I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsystem_errors_convert_into_termwave_error() {
        let audio_err: TermwaveError = AudioError::InvalidState("not playing".into()).into();
        assert!(matches!(audio_err, TermwaveError::Audio(_)));
        assert_eq!(
            audio_err.to_string(),
            "audio error: invalid playback state: not playing"
        );

        let device_err: TermwaveError = AudioError::DeviceLost("unplugged".into()).into();
        assert!(matches!(
            device_err,
            TermwaveError::Audio(AudioError::DeviceLost(_))
        ));
        assert_eq!(
            device_err.to_string(),
            "audio error: audio output device disconnected: unplugged"
        );

        let vol_err: TermwaveError = AudioError::InvalidVolume("out of range".into()).into();
        assert!(matches!(
            vol_err,
            TermwaveError::Audio(AudioError::InvalidVolume(_))
        ));

        let seek_err: TermwaveError = AudioError::SeekUnsupported("live stream".into()).into();
        assert!(matches!(
            seek_err,
            TermwaveError::Audio(AudioError::SeekUnsupported(_))
        ));

        let meta_err: TermwaveError = MetadataError::ReadFailed("corrupt header".into()).into();
        assert!(matches!(meta_err, TermwaveError::Metadata(_)));

        let lib_err: TermwaveError = LibraryError::Unavailable("not initialized".into()).into();
        assert!(matches!(lib_err, TermwaveError::Library(_)));

        let cfg_err: TermwaveError = ConfigError::Invalid("bad value".into()).into();
        assert!(matches!(cfg_err, TermwaveError::Config(_)));

        let tui_err: TermwaveError = TuiError::NotATerminal.into();
        assert!(matches!(
            tui_err,
            TermwaveError::Tui(TuiError::NotATerminal)
        ));
        assert!(tui_err.to_string().contains("requires a TTY"));

        let io_err: TermwaveError = std::io::Error::other("boom").into();
        assert!(matches!(io_err, TermwaveError::Io(_)));
        assert!(io_err.to_string().contains("boom"));

        let net_err: TermwaveError = AudioError::NetworkUnavailable {
            location: "smb://nas/music".into(),
            reason: "host unreachable".into(),
        }
        .into();
        assert!(matches!(
            net_err,
            TermwaveError::Audio(AudioError::NetworkUnavailable { .. })
        ));
        assert!(net_err.to_string().contains("smb://nas/music"));
    }
}
