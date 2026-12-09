//! Background track preloading for gapless playback transitions.

use std::fmt;
use std::path::Path;

use super::{
    AudioError, AudioStreamInfo, FlacDecoder, LocalFileSource, SourceDescriptor, ValidatedAudioFile,
};

/// A preloaded track containing validated file metadata, audio source descriptor, open decoder, and stream properties.
pub struct PreloadedTrack {
    /// Validated local audio file information.
    pub file: ValidatedAudioFile,
    /// General audio source descriptor and operational capabilities.
    pub source: SourceDescriptor,
    /// Pre-opened and initialized FLAC decoder.
    pub decoder: FlacDecoder,
    /// Source stream properties extracted during preload.
    pub stream_info: AudioStreamInfo,
    /// Pre-extracted track tags and metadata.
    pub metadata: crate::metadata::TrackMetadata,
}

impl fmt::Debug for PreloadedTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreloadedTrack")
            .field("file", &self.file)
            .field("source", &self.source)
            .field("stream_info", &self.stream_info)
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl PreloadedTrack {
    /// Opens and validates a local file track ahead of playback, eliminating I/O and format parsing delay.
    pub fn preload(path: impl AsRef<Path>) -> Result<Self, AudioError> {
        let source = LocalFileSource::open(path)?;
        Self::from_local_source(source)
    }

    /// Preloads directly from an open [`LocalFileSource`].
    pub fn from_local_source(source: LocalFileSource) -> Result<Self, AudioError> {
        let file = source.validated().clone();
        let source_desc = source.descriptor();
        let decoder = FlacDecoder::from_audio_source(Box::new(source))?;
        let stream_info = decoder.stream_info().clone();
        let metadata = crate::metadata::extract_metadata_or_default(&file.path);
        Ok(Self {
            file,
            source: source_desc,
            decoder,
            stream_info,
            metadata,
        })
    }

    /// Returns `true` if this preloaded track has matching channel count and sample rate
    /// compatible with the given stream info.
    pub fn is_format_compatible(&self, current: &AudioStreamInfo) -> bool {
        self.stream_info.sample_rate == current.sample_rate
            && self.stream_info.channels == current.channels
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn preloaded_track_extracts_stream_info_and_checks_compatibility() {
        let fixture_a = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let fixture_b = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_48000_stereo.flac");

        let preloaded_a = PreloadedTrack::preload(&fixture_a).expect("preload a should succeed");
        assert_eq!(preloaded_a.stream_info.sample_rate, 44_100);
        assert_eq!(preloaded_a.stream_info.channels, 2);

        let preloaded_b = PreloadedTrack::preload(&fixture_b).expect("preload b should succeed");
        assert_eq!(preloaded_b.stream_info.sample_rate, 48_000);
        assert_eq!(preloaded_b.stream_info.channels, 2);

        assert!(preloaded_a.is_format_compatible(&preloaded_a.stream_info));
        assert!(!preloaded_a.is_format_compatible(&preloaded_b.stream_info));
        assert!(PreloadedTrack::preload("does_not_exist_preload.flac").is_err());
    }
}
