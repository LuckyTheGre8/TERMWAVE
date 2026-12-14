//! Multi-format audio decoding powered by Symphonia.
//!
//! The decoder operates on [`MediaSource`] streams rather than filesystem paths
//! so local files and future network sources share the same decoding path.
//!
//! Note on Opus: Symphonia 0.5 does not ship a built-in pure-Rust Opus decoder,
//! and C-backed `libopus` bindings violate Termwave's zero-C-toolchain policy on
//! Windows/Linux; Opus support is therefore deferred pending a mature pure-Rust
//! decoder with Symphonia `CodecRegistry` parity.

use std::io::{ErrorKind, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{
    CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_NULL,
    CODEC_TYPE_PCM_F32BE, CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_F64BE, CODEC_TYPE_PCM_F64LE,
    CODEC_TYPE_PCM_S16BE, CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S24LE,
    CODEC_TYPE_PCM_S32BE, CODEC_TYPE_PCM_S32LE, CODEC_TYPE_PCM_U8, CODEC_TYPE_VORBIS,
    CodecParameters, CodecType, Decoder, DecoderOptions,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::metadata::{ReplayGainMetadata, TrackMetadata};

use super::AudioError;
use super::source::{AudioSource, BoxedAudioSourceMediaBridge, LocalFileSource};

/// Maximum valid sample rate defined by the FLAC specification (655,350 Hz).
const MAX_FLAC_SAMPLE_RATE: u32 = 655_350;

/// Maximum valid channel count defined by the FLAC specification.
const MAX_FLAC_CHANNELS: usize = 8;

/// Default seek jump interval (`5 seconds`).
pub const DEFAULT_SEEK_STEP: Duration = Duration::from_secs(5);

/// Explicit seeking capability descriptor for an audio source or stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeekCapabilities {
    /// Whether the underlying source supports seeking operations.
    pub is_seekable: bool,
    /// Total stream duration, if known.
    pub duration: Option<Duration>,
}

/// Availability status of metadata extracted from a decoded audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MetadataAvailability {
    /// Whether technical stream properties (sample rate, channels, codec) are present.
    pub has_stream_properties: bool,
    /// Whether stream duration is known from the container header.
    pub has_duration: bool,
    /// Whether descriptive tags (title, artist, album, or genre) were found in the stream.
    pub has_tags: bool,
}

impl MetadataAvailability {
    /// Returns `true` when stream properties, duration, and descriptive tags are all available.
    pub fn is_complete(self) -> bool {
        self.has_stream_properties && self.has_duration && self.has_tags
    }
}

/// Technical properties reported by the decoded source audio stream.
///
/// These describe the encoded source stream and are distinct from the output
/// representation (`f32` PCM) or any operating-system mixer sample rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamInfo {
    /// Codec name (e.g. `"FLAC"`).
    pub codec: &'static str,
    /// Source sample rate in Hz (e.g. `44100`, `48000`, `96000`, `192000`).
    pub sample_rate: u32,
    /// Source bit depth per sample when reported by the container/codec.
    pub bits_per_sample: Option<u32>,
    /// Number of channels in the source stream.
    pub channels: u16,
    /// Human-readable channel layout name when reported by the container/codec (e.g. `"Stereo"`, `"5.1"`).
    pub channel_layout: Option<String>,
    /// Total number of frames (samples per channel), if known.
    pub total_frames: Option<u64>,
    /// Stream duration derived from `total_frames` and `sample_rate`, if known.
    pub duration: Option<Duration>,
    /// Whether the underlying source supports random-access seeking.
    pub seekable: bool,
}

impl AudioStreamInfo {
    /// Placeholder stream metadata used when playback is stopped before decoding starts.
    pub(crate) fn uninitialized() -> Self {
        Self {
            codec: "FLAC",
            sample_rate: 0,
            bits_per_sample: None,
            channels: 0,
            channel_layout: None,
            total_frames: None,
            duration: None,
            seekable: false,
        }
    }

    /// Returns a human-readable channel configuration string (e.g. `"2 ch (Stereo)"`).
    pub fn channel_configuration(&self) -> String {
        format_channel_configuration(self.channels, self.channel_layout.as_deref())
    }

    /// Returns the decoded PCM sample representation produced by [`FlacDecoder`].
    ///
    /// This is intentionally distinct from [`Self::bits_per_sample`], which describes the
    /// encoded source stream before decoding to normalized floating-point PCM.
    pub fn decoded_sample_format(&self) -> &'static str {
        "32-bit float PCM (f32)"
    }

    /// Returns the source bit depth label when available, or `"Unavailable"`.
    pub fn bit_depth_label(&self) -> String {
        self.bits_per_sample
            .map_or_else(|| "Unavailable".to_string(), |bits| format!("{bits}-bit"))
    }
}

/// Formats a channel count and optional layout name into a user-facing channel configuration.
pub fn format_channel_configuration(channels: u16, layout: Option<&str>) -> String {
    if let Some(name) = layout.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{channels} ch ({name})");
    }
    match channels {
        1 => "1 ch (Mono)".to_string(),
        2 => "2 ch (Stereo)".to_string(),
        n => format!("{n} ch"),
    }
}

/// Formats a byte count into a human-readable binary file size (e.g. `"22.9 MB"`).
pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Estimates average bitrate in kbps from file size and duration when meaningful.
///
/// Returns `None` when file size is zero, duration is unknown/zero, or the
/// computed rate rounds to zero.
pub fn estimate_bitrate_kbps(file_size_bytes: u64, duration: Option<Duration>) -> Option<u32> {
    let dur = duration?;
    let secs = dur.as_secs_f64();
    if file_size_bytes == 0 || secs <= 0.0 || !secs.is_finite() {
        return None;
    }
    let kbps = ((file_size_bytes as f64 * 8.0) / secs / 1000.0).round();
    if !kbps.is_finite() || kbps <= 0.0 {
        return None;
    }
    Some(kbps.min(u32::MAX as f64) as u32)
}

/// Formats a sample rate in Hz as a concise kHz label (e.g. `"44.1 kHz"`, `"96 kHz"`).
pub fn format_sample_rate_khz(sample_rate_hz: u32) -> String {
    if sample_rate_hz == 0 {
        return "Unavailable".to_string();
    }
    if sample_rate_hz.is_multiple_of(1000) {
        format!("{} kHz", sample_rate_hz / 1000)
    } else {
        format!("{:.1} kHz", sample_rate_hz as f64 / 1000.0)
    }
}

/// Maps Symphonia [`Channels`] bitflags to a standard channel layout label when recognized.
pub(crate) fn detect_channel_layout(channels: Channels) -> Option<String> {
    let mono_left = Channels::FRONT_LEFT;
    let mono_center = Channels::FRONT_CENTRE;
    let stereo = Channels::FRONT_LEFT | Channels::FRONT_RIGHT;
    let layout_2_1 = stereo | Channels::LFE1;
    let layout_3_0 = stereo | Channels::FRONT_CENTRE;
    let quad = stereo | Channels::REAR_LEFT | Channels::REAR_RIGHT;
    let quad_side = stereo | Channels::SIDE_LEFT | Channels::SIDE_RIGHT;
    let surround_5_0 = layout_3_0 | Channels::REAR_LEFT | Channels::REAR_RIGHT;
    let surround_5_0_side = layout_3_0 | Channels::SIDE_LEFT | Channels::SIDE_RIGHT;
    let surround_5_1 = surround_5_0 | Channels::LFE1;
    let surround_5_1_side = surround_5_0_side | Channels::LFE1;
    let surround_6_1 = surround_5_1 | Channels::REAR_CENTRE;
    let surround_7_1 = surround_5_1 | Channels::SIDE_LEFT | Channels::SIDE_RIGHT;

    let label = if channels == mono_left || channels == mono_center {
        "Mono"
    } else if channels == stereo {
        "Stereo"
    } else if channels == layout_2_1 {
        "2.1"
    } else if channels == layout_3_0 {
        "3.0"
    } else if channels == quad || channels == quad_side {
        "Quad"
    } else if channels == surround_5_0 || channels == surround_5_0_side {
        "5.0"
    } else if channels == surround_5_1 || channels == surround_5_1_side {
        "5.1"
    } else if channels == surround_6_1 {
        "6.1"
    } else if channels == surround_7_1 {
        "7.1"
    } else {
        return None;
    };

    Some(label.to_string())
}

/// Streaming multi-format audio decoder backed by Symphonia and any [`MediaSource`].
pub struct AudioDecoder {
    format: Option<Box<dyn FormatReader>>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    extension_hint: Option<String>,
    info: AudioStreamInfo,
    stream_metadata: TrackMetadata,
    sample_buf: Option<SampleBuffer<f32>>,
    initial_buf: Option<SampleBuffer<f32>>,
    has_buffered_initial: bool,
    decoded_frames: u64,
    pending_skip_frames: u64,
    finished: bool,
}

/// Backward-compatible alias for [`AudioDecoder`].
pub type FlacDecoder = AudioDecoder;

impl AudioDecoder {
    /// Opens a local audio file and prepares it for streaming decode.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AudioError> {
        let source = LocalFileSource::open(path)?;
        Self::from_audio_source(Box::new(source))
    }

    /// Creates an audio decoder from an [`AudioSource`] abstraction.
    ///
    /// Preserves seeking capabilities and format hints while remaining decoupled from filesystem paths.
    pub fn from_audio_source(source: Box<dyn AudioSource>) -> Result<Self, AudioError> {
        let hint = source.capabilities().format_hint.clone();
        let media_source = source.into_media_source();
        Self::from_source(media_source, hint.as_deref())
    }

    /// Creates an audio decoder from a [`BoxedAudioSourceMediaBridge`] and optional format hint.
    pub fn from_media_bridge(
        bridge: BoxedAudioSourceMediaBridge,
        extension_hint: Option<&str>,
    ) -> Result<Self, AudioError> {
        Self::from_source(Box::new(bridge), extension_hint)
    }

    /// Creates an audio decoder from any [`MediaSource`] implementation.
    pub fn from_source(
        source: Box<dyn MediaSource>,
        extension_hint: Option<&str>,
    ) -> Result<Self, AudioError> {
        let is_seekable = source.is_seekable();
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = extension_hint {
            hint.with_extension(ext);
        }

        let mut probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|err| {
                let mapped = map_probe_error(err);
                tracing::error!(
                    extension_hint = extension_hint.unwrap_or("auto"),
                    error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                    "audio container probe failed"
                );
                mapped
            })?;

        let mut format = probed.format;
        let track = select_audio_track(&*format).inspect_err(|err| {
            tracing::error!(
                error = %crate::logging::redact_sensitive_text(&err.to_string()),
                "failed to select audio track"
            );
        })?;
        let track_id = track.id;
        let track_params = track.codec_params.clone();
        let mut decoder = symphonia::default::get_codecs()
            .make(&track_params, &DecoderOptions::default())
            .map_err(|err| {
                let mapped = map_decode_error(err);
                tracing::error!(
                    error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                    "failed to instantiate audio codec decoder"
                );
                mapped
            })?;

        let mut merged_params = decoder.codec_params().clone();
        if merged_params.n_frames.is_none() {
            merged_params.n_frames = track_params.n_frames;
        }
        if merged_params.sample_rate.is_none() {
            merged_params.sample_rate = track_params.sample_rate;
        }
        if merged_params.bits_per_sample.is_none() {
            merged_params.bits_per_sample = track_params.bits_per_sample;
        }
        if merged_params.channels.is_none() {
            merged_params.channels = track_params.channels;
        }

        let mut initial_sample_buf: Option<SampleBuffer<f32>> = None;
        let mut initial_decoded_frames: u64 = 0;

        if merged_params.channels.is_none() && merged_params.codec != CODEC_TYPE_FLAC {
            while let Ok(packet) = format.next_packet() {
                if packet.track_id() != track_id {
                    continue;
                }
                if let Ok(decoded) = decoder.decode(&packet) {
                    let spec = *decoded.spec();
                    let frames = decoded.frames() as u64;
                    if frames > 0 {
                        merged_params.channels = Some(spec.channels);
                        if merged_params.sample_rate.is_none() {
                            merged_params.sample_rate = Some(spec.rate);
                        }
                        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                        buf.copy_interleaved_ref(decoded);
                        initial_sample_buf = Some(buf);
                        initial_decoded_frames = frames;
                        break;
                    }
                }
            }
        }

        let mut info = extract_stream_info(&merged_params).inspect_err(|err| {
            tracing::error!(
                error = %crate::logging::redact_sensitive_text(&err.to_string()),
                "unsupported stream parameters"
            );
        })?;
        info.seekable = is_seekable;

        let mut stream_metadata = TrackMetadata {
            duration: info.duration,
            sample_rate: Some(info.sample_rate),
            bits_per_sample: info.bits_per_sample,
            channels: Some(info.channels),
            ..TrackMetadata::default()
        };
        if let Some(rev) = format.metadata().current() {
            apply_symphonia_metadata(&mut stream_metadata, rev);
        } else if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
            apply_symphonia_metadata(&mut stream_metadata, rev);
        }

        Ok(Self {
            format: Some(format),
            decoder,
            track_id,
            extension_hint: extension_hint.map(str::to_owned),
            info,
            stream_metadata,
            has_buffered_initial: initial_sample_buf.is_some(),
            initial_buf: initial_sample_buf,
            sample_buf: None,
            decoded_frames: initial_decoded_frames,
            pending_skip_frames: 0,
            finished: false,
        })
    }

    /// Re-opens the underlying FLAC demuxer from byte 0 so Symphonia resets any internal parser header state.
    fn reopen_reader_at_start(&mut self) -> Result<(), AudioError> {
        let format = self
            .format
            .take()
            .ok_or_else(|| AudioError::SeekError("FLAC demuxer unavailable".to_string()))?;
        let mut mss = format.into_inner();
        mss.seek(SeekFrom::Start(0)).map_err(AudioError::Io)?;

        let mut hint = Hint::new();
        if let Some(ext) = &self.extension_hint {
            hint.with_extension(ext);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(map_probe_error)?;

        let track = select_audio_track(&*probed.format)?;
        self.track_id = track.id;
        self.format = Some(probed.format);
        self.decoder.reset();
        Ok(())
    }

    /// Returns technical properties of the source FLAC stream.
    pub fn stream_info(&self) -> &AudioStreamInfo {
        &self.info
    }

    /// Returns track metadata extracted directly from the decoded stream headers.
    pub fn metadata(&self) -> &TrackMetadata {
        &self.stream_metadata
    }

    /// Reports which metadata categories are available on this stream.
    pub fn metadata_availability(&self) -> MetadataAvailability {
        MetadataAvailability {
            has_stream_properties: self.info.sample_rate > 0 && self.info.channels > 0,
            has_duration: self.info.duration.is_some(),
            has_tags: self.stream_metadata.title.is_some()
                || self.stream_metadata.artist.is_some()
                || self.stream_metadata.album.is_some()
                || self.stream_metadata.genre.is_some(),
        }
    }

    /// Returns explicit seeking capabilities for this stream.
    pub fn seek_capabilities(&self) -> SeekCapabilities {
        SeekCapabilities {
            is_seekable: self.info.seekable,
            duration: self.info.duration,
        }
    }

    /// Returns `true` if the underlying source supports seeking.
    pub fn is_seekable(&self) -> bool {
        self.info.seekable
    }

    /// Returns the total number of audio frames (samples per channel) decoded so far.
    pub fn decoded_frames(&self) -> u64 {
        self.decoded_frames
    }

    /// Returns the current logical stream position derived from frame progress and sample rate.
    pub fn current_position(&self) -> Duration {
        frames_to_duration(
            self.decoded_frames.saturating_add(self.pending_skip_frames),
            self.info.sample_rate,
        )
    }

    /// Seeks to an absolute `position` within the FLAC stream, returning the actual landed position.
    ///
    /// Returns [`AudioError::SeekUnsupported`] if the source is non-seekable.
    pub fn seek(&mut self, position: Duration) -> Result<Duration, AudioError> {
        if !self.info.seekable {
            return Err(AudioError::SeekUnsupported(
                "audio source does not support seeking".to_string(),
            ));
        }

        self.has_buffered_initial = false;

        let clamped = match self.info.duration {
            Some(dur) if position > dur => dur,
            _ => position,
        };

        let sample_rate = self.info.sample_rate;
        let requested_frames = duration_to_frames(clamped, sample_rate);
        let (target_ts, extra_skip) = match self.info.total_frames {
            Some(total) if total > 0 && requested_frames >= total => (total - 1, 1_u64),
            _ => (requested_frames, 0_u64),
        };

        // Re-opening cleanly before seeking backward or after EOF clears Symphonia's
        // cached last-frame header state, which otherwise breaks Frame 0 re-reads.
        if requested_frames <= self.decoded_frames || self.finished {
            self.reopen_reader_at_start()?;
        }

        if target_ts == 0 {
            self.decoder.reset();
            self.finished = false;
            self.decoded_frames = 0;
            self.pending_skip_frames = extra_skip;
            return Ok(self.current_position());
        }

        let target_time = duration_to_symphonia_time(frames_to_duration(target_ts, sample_rate));
        let format = self
            .format
            .as_mut()
            .ok_or_else(|| AudioError::SeekError("FLAC demuxer unavailable".to_string()))?;
        let seeked = format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: target_time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(map_seek_error)?;

        self.decoder.reset();
        self.finished = false;
        self.decoded_frames = seeked.actual_ts;
        self.pending_skip_frames = seeked
            .required_ts
            .saturating_sub(seeked.actual_ts)
            .saturating_add(extra_skip);

        Ok(self.current_position())
    }

    /// Seeks forward by `delta` relative to [`Self::current_position`], clamped at stream duration.
    pub fn seek_forward(&mut self, delta: Duration) -> Result<Duration, AudioError> {
        let target = self.current_position().saturating_add(delta);
        self.seek(target)
    }

    /// Seeks backward by `delta` relative to [`Self::current_position`], clamped at `Duration::ZERO`.
    pub fn seek_backward(&mut self, delta: Duration) -> Result<Duration, AudioError> {
        let target = self.current_position().saturating_sub(delta);
        self.seek(target)
    }

    /// Decodes the next FLAC frame and returns interleaved `f32` PCM samples.
    ///
    /// Returns `Ok(None)` when the stream reaches end-of-stream cleanly.
    pub fn decode_next(&mut self) -> Result<Option<&[f32]>, AudioError> {
        if self.finished {
            return Ok(None);
        }

        if self.has_buffered_initial {
            self.has_buffered_initial = false;
            if let Some(buf) = self.initial_buf.as_ref() {
                return Ok(Some(buf.samples()));
            }
        }

        loop {
            let packet = {
                let format = self.format.as_mut().ok_or_else(|| {
                    AudioError::DecodeError("FLAC demuxer unavailable".to_string())
                })?;
                match format.next_packet() {
                    Ok(packet) => packet,
                    Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                        self.finished = true;
                        self.verify_clean_eof().inspect_err(|verify_err| {
                            tracing::error!(
                                decoded_frames = self.decoded_frames,
                                error = %crate::logging::redact_sensitive_text(&verify_err.to_string()),
                                "FLAC stream ended unexpectedly"
                            );
                        })?;
                        return Ok(None);
                    }
                    Err(err) => {
                        self.finished = true;
                        let mapped = map_decode_error(err);
                        tracing::error!(
                            decoded_frames = self.decoded_frames,
                            error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                            "FLAC demuxer failed reading next packet"
                        );
                        return Err(mapped);
                    }
                }
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(err) => {
                    self.finished = true;
                    let mapped = map_decode_error(err);
                    tracing::error!(
                        decoded_frames = self.decoded_frames,
                        error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                        "FLAC packet decode failed"
                    );
                    return Err(mapped);
                }
            };

            let spec = *decoded.spec();
            let frames = decoded.frames();
            if spec.rate != self.info.sample_rate
                || spec.channels.count() != usize::from(self.info.channels)
            {
                self.finished = true;
                let err = AudioError::UnsupportedConfiguration(format!(
                    "mid-stream audio parameter change ({} Hz, {} ch -> {} Hz, {} ch) is unsupported",
                    self.info.sample_rate,
                    self.info.channels,
                    spec.rate,
                    spec.channels.count()
                ));
                tracing::error!(
                    error = %err,
                    "mid-stream audio configuration change rejected"
                );
                return Err(err);
            }

            if frames == 0 {
                continue;
            }

            let frames_u64 = frames as u64;
            self.decoded_frames = self.decoded_frames.saturating_add(frames_u64);

            if self.pending_skip_frames >= frames_u64 {
                self.pending_skip_frames -= frames_u64;
                continue;
            }

            let skip_frames = usize::try_from(self.pending_skip_frames).unwrap_or(0);
            self.pending_skip_frames = 0;

            let capacity = decoded.capacity() as u64;
            let needs_new_buf = match &self.sample_buf {
                Some(buf) => buf.capacity() < decoded.capacity(),
                None => true,
            };
            if needs_new_buf {
                self.sample_buf = Some(SampleBuffer::<f32>::new(capacity, spec));
            }

            let buf = self
                .sample_buf
                .as_mut()
                .expect("sample buffer initialized above");
            buf.copy_interleaved_ref(decoded);

            let channels = usize::from(self.info.channels);
            let skip_samples = skip_frames.saturating_mul(channels);
            let samples = &buf.samples()[skip_samples..];

            for &sample in samples {
                if !sample.is_finite() {
                    self.finished = true;
                    tracing::error!(
                        decoded_frames = self.decoded_frames,
                        "non-finite PCM sample encountered in decoded FLAC frame"
                    );
                    return Err(AudioError::DecodeError(
                        "corrupted audio data: non-finite sample encountered in decoded frame"
                            .to_string(),
                    ));
                }
            }

            return Ok(Some(samples));
        }
    }

    /// Verifies that end-of-stream occurred cleanly after decoding audio frames.
    fn verify_clean_eof(&self) -> Result<(), AudioError> {
        if self.info.codec == "FLAC"
            && let Some(expected) = self.info.total_frames
            && expected > 0
            && self.decoded_frames < expected
        {
            return Err(AudioError::DecodeError(format!(
                "truncated FLAC stream: decoded {} of {} expected frames",
                self.decoded_frames, expected
            )));
        }

        if self.decoded_frames == 0 {
            return Err(AudioError::DecodeError(format!(
                "{} stream ended with no decodable audio frames",
                self.info.codec
            )));
        }

        Ok(())
    }
}

/// Selects the primary supported audio track from the probed container.
fn select_audio_track(
    format: &dyn FormatReader,
) -> Result<&symphonia::core::formats::Track, AudioError> {
    if let Some(track) = format
        .default_track()
        .filter(|track| classify_codec(track.codec_params.codec).is_some())
    {
        return Ok(track);
    }

    format
        .tracks()
        .iter()
        .find(|track| classify_codec(track.codec_params.codec).is_some())
        .ok_or_else(|| {
            AudioError::UnsupportedConfiguration(
                "no supported audio track found in stream".to_string(),
            )
        })
}

fn classify_codec(codec: CodecType) -> Option<(&'static str, bool, Option<u32>)> {
    match codec {
        CODEC_TYPE_NULL => None,
        CODEC_TYPE_FLAC => Some(("FLAC", false, None)),
        CODEC_TYPE_ALAC => Some(("ALAC", false, None)),
        CODEC_TYPE_MP3 => Some(("MP3", true, None)),
        CODEC_TYPE_VORBIS => Some(("Vorbis", true, None)),
        CODEC_TYPE_AAC => Some(("AAC", true, None)),
        CODEC_TYPE_PCM_U8 => Some(("PCM", false, Some(8))),
        CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S16BE => Some(("PCM", false, Some(16))),
        CODEC_TYPE_PCM_S24LE | CODEC_TYPE_PCM_S24BE => Some(("PCM", false, Some(24))),
        CODEC_TYPE_PCM_S32LE | CODEC_TYPE_PCM_S32BE | CODEC_TYPE_PCM_F32LE
        | CODEC_TYPE_PCM_F32BE => Some(("PCM", false, Some(32))),
        CODEC_TYPE_PCM_F64LE | CODEC_TYPE_PCM_F64BE => Some(("PCM", false, Some(64))),
        _ => None,
    }
}

/// Extracts and validates source stream parameters from [`CodecParameters`].
pub(crate) fn extract_stream_info(params: &CodecParameters) -> Result<AudioStreamInfo, AudioError> {
    let (codec_name, is_lossy, inferred_bps) = classify_codec(params.codec).ok_or_else(|| {
        AudioError::UnsupportedConfiguration("unsupported or null audio codec".to_string())
    })?;

    let sample_rate = params.sample_rate.ok_or_else(|| {
        AudioError::UnsupportedConfiguration(format!("{codec_name} stream is missing sample rate"))
    })?;
    if sample_rate == 0 || sample_rate > MAX_FLAC_SAMPLE_RATE {
        return Err(AudioError::UnsupportedConfiguration(format!(
            "unsupported {codec_name} sample rate: {sample_rate} Hz"
        )));
    }

    let channels_layout = params.channels.ok_or_else(|| {
        AudioError::UnsupportedConfiguration(format!(
            "{codec_name} stream is missing channel layout"
        ))
    })?;
    let channel_count = channels_layout.count();
    if channel_count == 0 || channel_count > MAX_FLAC_CHANNELS {
        return Err(AudioError::UnsupportedConfiguration(format!(
            "unsupported {codec_name} channel count: {channel_count}"
        )));
    }
    let channels = u16::try_from(channel_count).map_err(|_| {
        AudioError::UnsupportedConfiguration(format!(
            "unsupported {codec_name} channel count: {channel_count}"
        ))
    })?;

    let bits_per_sample = if is_lossy {
        None
    } else {
        let bps = params.bits_per_sample.or(inferred_bps).or_else(|| {
            if params.codec == CODEC_TYPE_ALAC {
                params.extra_data.as_deref().and_then(parse_alac_bit_depth)
            } else {
                None
            }
        });
        let max_bits = if codec_name == "PCM" { 64 } else { 32 };
        if let Some(bits) = bps
            && !(4..=max_bits).contains(&bits)
        {
            return Err(AudioError::UnsupportedConfiguration(format!(
                "unsupported {codec_name} bit depth: {bits}-bit"
            )));
        }
        bps
    };

    let total_frames = params.n_frames;
    let duration = total_frames.map(|frames| frames_to_duration(frames, sample_rate));
    let channel_layout = detect_channel_layout(channels_layout);

    Ok(AudioStreamInfo {
        codec: codec_name,
        sample_rate,
        bits_per_sample,
        channels,
        channel_layout,
        total_frames,
        duration,
        seekable: false,
    })
}

fn parse_alac_bit_depth(extra: &[u8]) -> Option<u32> {
    let bps = if extra.len() >= 28 && extra[0..4] == [0, 0, 0, 0] {
        extra[9]
    } else if extra.len() >= 24 {
        extra[5]
    } else {
        return None;
    };
    matches!(bps, 8 | 16 | 20 | 24 | 32).then_some(u32::from(bps))
}

fn frames_to_duration(frames: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 {
        return Duration::ZERO;
    }
    let nanos = (u128::from(frames) * 1_000_000_000) / u128::from(sample_rate);
    let clamped = u64::try_from(nanos).unwrap_or(u64::MAX);
    Duration::from_nanos(clamped)
}

fn duration_to_frames(duration: Duration, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let frames = (duration.as_nanos() * u128::from(sample_rate)) / 1_000_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

fn duration_to_symphonia_time(duration: Duration) -> Time {
    Time::new(
        duration.as_secs(),
        f64::from(duration.subsec_nanos()) / 1_000_000_000.0,
    )
}

fn map_seek_error(err: SymphoniaError) -> AudioError {
    match err {
        SymphoniaError::SeekError(symphonia::core::errors::SeekErrorKind::Unseekable) => {
            AudioError::SeekUnsupported("audio source does not support seeking".to_string())
        }
        SymphoniaError::SeekError(kind) => AudioError::SeekError(format!("seek failed: {kind:?}")),
        SymphoniaError::Unsupported(msg) => AudioError::SeekUnsupported(msg.to_string()),
        SymphoniaError::IoError(io_err) => AudioError::Io(io_err),
        other => AudioError::SeekError(format!("seek failure: {other}")),
    }
}

fn apply_symphonia_metadata(meta: &mut TrackMetadata, rev: &MetadataRevision) {
    let mut rg = ReplayGainMetadata::default();
    for tag in rev.tags() {
        let value_str = tag.value.to_string();
        let trimmed = value_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) if meta.title.is_none() => {
                meta.title = Some(trimmed.to_string());
            }
            Some(StandardTagKey::Artist) if meta.artist.is_none() => {
                meta.artist = Some(trimmed.to_string());
            }
            Some(StandardTagKey::Album) if meta.album.is_none() => {
                meta.album = Some(trimmed.to_string());
            }
            Some(StandardTagKey::AlbumArtist) if meta.album_artist.is_none() => {
                meta.album_artist = Some(trimmed.to_string());
            }
            Some(StandardTagKey::TrackNumber) if meta.track_number.is_none() => {
                if let Some((n, total)) = parse_fraction_u32(trimmed) {
                    meta.track_number = Some(n);
                    if meta.track_total.is_none() {
                        meta.track_total = total;
                    }
                }
            }
            Some(StandardTagKey::TrackTotal) if meta.track_total.is_none() => {
                meta.track_total = trimmed.parse::<u32>().ok().filter(|&n| n > 0);
            }
            Some(StandardTagKey::DiscNumber) if meta.disc_number.is_none() => {
                if let Some((n, total)) = parse_fraction_u32(trimmed) {
                    meta.disc_number = Some(n);
                    if meta.disc_total.is_none() {
                        meta.disc_total = total;
                    }
                }
            }
            Some(StandardTagKey::DiscTotal) if meta.disc_total.is_none() => {
                meta.disc_total = trimmed.parse::<u32>().ok().filter(|&n| n > 0);
            }
            Some(StandardTagKey::Genre) if meta.genre.is_none() => {
                meta.genre = Some(trimmed.to_string());
            }
            Some(StandardTagKey::Date) if meta.date.is_none() => {
                meta.date = Some(trimmed.to_string());
                if meta.year.is_none() {
                    meta.year = trimmed.get(..4).and_then(|y| y.parse::<u32>().ok());
                }
            }
            Some(StandardTagKey::ReplayGainTrackGain) if rg.track_gain_db.is_none() => {
                rg.track_gain_db = parse_replay_gain_db(trimmed);
            }
            Some(StandardTagKey::ReplayGainTrackPeak) if rg.track_peak.is_none() => {
                rg.track_peak = trimmed.parse::<f32>().ok().filter(|v| v.is_finite());
            }
            Some(StandardTagKey::ReplayGainAlbumGain) if rg.album_gain_db.is_none() => {
                rg.album_gain_db = parse_replay_gain_db(trimmed);
            }
            Some(StandardTagKey::ReplayGainAlbumPeak) if rg.album_peak.is_none() => {
                rg.album_peak = trimmed.parse::<f32>().ok().filter(|v| v.is_finite());
            }
            _ => {}
        }
    }
    if !rg.is_empty() {
        meta.replay_gain = Some(rg);
    }
}

fn parse_fraction_u32(raw: &str) -> Option<(u32, Option<u32>)> {
    let (head, tail) = match raw.split_once('/') {
        Some((h, t)) => (h.trim(), Some(t.trim())),
        None => (raw.trim(), None),
    };
    let num = head.parse::<u32>().ok().filter(|&n| n > 0)?;
    let total = tail.and_then(|t| t.parse::<u32>().ok().filter(|&n| n > 0));
    Some((num, total))
}

fn parse_replay_gain_db(raw: &str) -> Option<f32> {
    let cleaned = raw
        .trim()
        .trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace());
    cleaned.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn map_probe_error(err: SymphoniaError) -> AudioError {
    match err {
        SymphoniaError::Unsupported(msg) => AudioError::UnsupportedConfiguration(msg.to_string()),
        SymphoniaError::IoError(io_err) if io_err.kind() == ErrorKind::UnexpectedEof => {
            AudioError::DecodeError(
                "unexpected end of FLAC stream while reading header".to_string(),
            )
        }
        SymphoniaError::IoError(io_err) => AudioError::Io(io_err),
        other => AudioError::DecodeError(format!("failed to probe FLAC container: {other}")),
    }
}

fn map_decode_error(err: SymphoniaError) -> AudioError {
    match err {
        SymphoniaError::Unsupported(msg) => AudioError::UnsupportedConfiguration(msg.to_string()),
        SymphoniaError::DecodeError(msg) => {
            AudioError::DecodeError(format!("corrupted FLAC frame: {msg}"))
        }
        SymphoniaError::ResetRequired => {
            AudioError::DecodeError("FLAC stream reset required mid-stream".to_string())
        }
        SymphoniaError::IoError(io_err) if io_err.kind() == ErrorKind::UnexpectedEof => {
            AudioError::DecodeError("unexpected end of file: truncated FLAC stream".to_string())
        }
        SymphoniaError::IoError(io_err) if io_err.kind() == ErrorKind::PermissionDenied => {
            AudioError::PermissionDenied {
                path: std::path::PathBuf::from("audio stream"),
            }
        }
        SymphoniaError::IoError(io_err) => AudioError::Io(io_err),
        other => AudioError::DecodeError(format!("FLAC decode failure: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use symphonia::core::audio::Channels;
    use symphonia::core::codecs::CODEC_TYPE_NULL;

    use super::*;

    fn valid_flac_params() -> CodecParameters {
        let mut params = CodecParameters::new();
        params
            .for_codec(CODEC_TYPE_FLAC)
            .with_sample_rate(48_000)
            .with_bits_per_sample(24)
            .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT)
            .with_n_frames(48_000);
        params
    }

    #[test]
    fn extracts_valid_flac_stream_info_and_duration() {
        let info = extract_stream_info(&valid_flac_params()).expect("valid params should succeed");
        assert_eq!(info.codec, "FLAC");
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.bits_per_sample, Some(24));
        assert_eq!(info.channels, 2);
        assert_eq!(info.total_frames, Some(48_000));
        assert_eq!(info.duration, Some(Duration::from_secs(1)));
    }

    #[test]
    fn rejects_non_flac_codec_configuration() {
        let mut params = valid_flac_params();
        params.for_codec(CODEC_TYPE_NULL);

        let err = extract_stream_info(&params).unwrap_err();
        assert!(matches!(err, AudioError::UnsupportedConfiguration(_)));
    }

    #[test]
    fn rejects_missing_or_invalid_sample_rate() {
        let mut missing = CodecParameters::new();
        missing
            .for_codec(CODEC_TYPE_FLAC)
            .with_channels(Channels::FRONT_LEFT);
        assert!(matches!(
            extract_stream_info(&missing).unwrap_err(),
            AudioError::UnsupportedConfiguration(_)
        ));

        let mut zero = valid_flac_params();
        zero.with_sample_rate(0);
        assert!(matches!(
            extract_stream_info(&zero).unwrap_err(),
            AudioError::UnsupportedConfiguration(_)
        ));

        let mut too_high = valid_flac_params();
        too_high.with_sample_rate(MAX_FLAC_SAMPLE_RATE + 1);
        assert!(matches!(
            extract_stream_info(&too_high).unwrap_err(),
            AudioError::UnsupportedConfiguration(_)
        ));
    }

    #[test]
    fn rejects_missing_or_invalid_channel_configuration() {
        let mut missing = CodecParameters::new();
        missing.for_codec(CODEC_TYPE_FLAC).with_sample_rate(44_100);
        assert!(matches!(
            extract_stream_info(&missing).unwrap_err(),
            AudioError::UnsupportedConfiguration(_)
        ));

        let mut empty_ch = valid_flac_params();
        empty_ch.with_channels(Channels::empty());
        assert!(matches!(
            extract_stream_info(&empty_ch).unwrap_err(),
            AudioError::UnsupportedConfiguration(_)
        ));
    }

    #[test]
    fn rejects_unsupported_bit_depth() {
        for invalid_bps in [0, 3, 33, 64] {
            let mut params = valid_flac_params();
            params.with_bits_per_sample(invalid_bps);
            let err = extract_stream_info(&params).unwrap_err();
            assert!(matches!(err, AudioError::UnsupportedConfiguration(_)));
        }
    }

    #[test]
    fn from_source_rejects_non_flac_bytes() {
        let garbage = Cursor::new(b"not a valid flac stream at all".to_vec());
        let err = FlacDecoder::from_source(Box::new(garbage), Some("flac"));
        assert!(err.is_err());
    }

    #[test]
    fn converts_frames_and_durations_accurately() {
        assert_eq!(frames_to_duration(44_100, 44_100), Duration::from_secs(1));
        assert_eq!(duration_to_frames(Duration::from_secs(2), 96_000), 192_000);
        assert_eq!(frames_to_duration(100, 0), Duration::ZERO);
        assert_eq!(duration_to_frames(Duration::from_secs(1), 0), 0);
    }

    #[test]
    fn detects_channel_layouts_and_formats_decoded_representation() {
        let mut params = valid_flac_params();
        let stereo = extract_stream_info(&params).unwrap();
        assert_eq!(stereo.channel_layout.as_deref(), Some("Stereo"));
        assert_eq!(stereo.channel_configuration(), "2 ch (Stereo)");
        assert_eq!(stereo.bit_depth_label(), "24-bit");
        assert_eq!(stereo.decoded_sample_format(), "32-bit float PCM (f32)");

        params.with_channels(
            Channels::FRONT_LEFT
                | Channels::FRONT_RIGHT
                | Channels::FRONT_CENTRE
                | Channels::LFE1
                | Channels::REAR_LEFT
                | Channels::REAR_RIGHT,
        );
        let surround = extract_stream_info(&params).unwrap();
        assert_eq!(surround.channel_layout.as_deref(), Some("5.1"));
        assert_eq!(surround.channel_configuration(), "6 ch (5.1)");

        let mut no_bps = CodecParameters::new();
        no_bps
            .for_codec(CODEC_TYPE_FLAC)
            .with_sample_rate(44_100)
            .with_channels(Channels::FRONT_LEFT);
        let mono = extract_stream_info(&no_bps).unwrap();
        assert_eq!(mono.channel_configuration(), "1 ch (Mono)");
        assert_eq!(mono.bit_depth_label(), "Unavailable");
    }

    #[test]
    fn formats_file_size_sample_rate_and_bitrate_statistics() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(1536), "1.5 KB");
        assert_eq!(format_file_size(24 * 1024 * 1024), "24.0 MB");
        assert_eq!(format_file_size(2 * 1024 * 1024 * 1024), "2.00 GB");

        assert_eq!(format_sample_rate_khz(0), "Unavailable");
        assert_eq!(format_sample_rate_khz(44_100), "44.1 kHz");
        assert_eq!(format_sample_rate_khz(96_000), "96 kHz");

        assert_eq!(
            estimate_bitrate_kbps(0, Some(Duration::from_secs(60))),
            None
        );
        assert_eq!(estimate_bitrate_kbps(1_000_000, None), None);
        assert_eq!(estimate_bitrate_kbps(1_000_000, Some(Duration::ZERO)), None);
        assert_eq!(
            estimate_bitrate_kbps(12_000_000, Some(Duration::from_secs(120))),
            Some(800)
        );
    }

    #[test]
    fn extracts_lossless_bit_depths_and_clears_bit_depth_for_lossy_codecs() {
        let mut pcm24 = CodecParameters::new();
        pcm24
            .for_codec(CODEC_TYPE_PCM_S24LE)
            .with_sample_rate(96_000)
            .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let pcm_info = extract_stream_info(&pcm24).unwrap();
        assert_eq!(pcm_info.codec, "PCM");
        assert_eq!(pcm_info.bits_per_sample, Some(24));
        assert_eq!(pcm_info.bit_depth_label(), "24-bit");

        let mut f32_pcm = CodecParameters::new();
        f32_pcm
            .for_codec(CODEC_TYPE_PCM_F32LE)
            .with_sample_rate(48_000)
            .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        assert_eq!(
            extract_stream_info(&f32_pcm).unwrap().bits_per_sample,
            Some(32)
        );

        let mut alac = CodecParameters::new();
        alac.for_codec(CODEC_TYPE_ALAC)
            .with_sample_rate(44_100)
            .with_bits_per_sample(16)
            .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let alac_info = extract_stream_info(&alac).unwrap();
        assert_eq!(alac_info.codec, "ALAC");
        assert_eq!(alac_info.bits_per_sample, Some(16));

        for (codec, label) in [
            (CODEC_TYPE_MP3, "MP3"),
            (CODEC_TYPE_VORBIS, "Vorbis"),
            (CODEC_TYPE_AAC, "AAC"),
        ] {
            let mut lossy = CodecParameters::new();
            lossy
                .for_codec(codec)
                .with_sample_rate(44_100)
                .with_bits_per_sample(16)
                .with_channels(Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
            let info = extract_stream_info(&lossy).unwrap();
            assert_eq!(info.codec, label);
            assert_eq!(info.bits_per_sample, None);
            assert_eq!(info.bit_depth_label(), "Unavailable");
        }
    }

    fn build_wav_bytes(
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        is_float: bool,
        num_frames: usize,
    ) -> Vec<u8> {
        let bytes_per_sample = (bits_per_sample / 8) as usize;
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
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_size.to_le_bytes());

        for frame in 0..num_frames {
            let phase = (frame as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
            let val = phase.sin() * 0.25;
            for _ in 0..channels {
                match (bits_per_sample, is_float) {
                    (16, false) => {
                        let s = (val * i16::MAX as f32) as i16;
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                    (24, false) => {
                        let s = (val * 8_388_607.0) as i32;
                        let bytes = s.to_le_bytes();
                        out.extend_from_slice(&bytes[..3]);
                    }
                    (32, false) => {
                        let s = (val as f64 * i32::MAX as f64) as i32;
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                    (32, true) => {
                        out.extend_from_slice(&val.to_le_bytes());
                    }
                    _ => unreachable!(),
                }
            }
        }
        out
    }

    #[test]
    fn decodes_and_seeks_16bit_24bit_and_32bit_wav_streams() {
        for (sample_rate, channels, bps, is_float) in [
            (44_100, 2, 16, false),
            (48_000, 2, 24, false),
            (96_000, 1, 32, false),
            (48_000, 2, 32, true),
        ] {
            let num_frames = sample_rate as usize / 2; // 500 ms
            let wav = build_wav_bytes(sample_rate, channels, bps, is_float, num_frames);
            let cursor = std::io::Cursor::new(wav);
            let mut decoder = AudioDecoder::from_source(Box::new(cursor), Some("wav"))
                .expect("WAV stream should probe and decode");

            let info = decoder.stream_info().clone();
            assert_eq!(info.codec, "PCM");
            assert_eq!(info.sample_rate, sample_rate);
            assert_eq!(info.channels, channels);
            assert_eq!(info.bits_per_sample, Some(u32::from(bps)));
            assert!(info.seekable);
            assert_eq!(info.total_frames, Some(num_frames as u64));

            let first = decoder.decode_next().unwrap().expect("first PCM chunk");
            assert!(!first.is_empty());

            let landed = decoder.seek(Duration::from_millis(250)).unwrap();
            assert!(landed <= Duration::from_millis(260));
            let after_seek = decoder.decode_next().unwrap().expect("post-seek PCM chunk");
            assert!(!after_seek.is_empty());

            while decoder.decode_next().unwrap().is_some() {}
        }
    }

    #[test]
    fn decodes_seeks_and_extracts_tags_from_aiff_lossless_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.aiff");
        let mut decoder = AudioDecoder::open(&path).expect("AIFF fixture should open");

        let info = decoder.stream_info().clone();
        assert_eq!(info.codec, "PCM");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.channels, 2);
        assert_eq!(info.bits_per_sample, Some(16));
        assert!(info.seekable);
        assert!(info.duration.is_some());

        let meta = crate::metadata::extract_metadata(&path).expect("AIFF tags should extract");
        assert_eq!(meta.title.as_deref(), Some("AIFF Sine"));
        assert_eq!(meta.artist.as_deref(), Some("Termwave"));
        assert_eq!(meta.album.as_deref(), Some("Lossless Fixtures"));

        let first = decoder.decode_next().unwrap().expect("first AIFF chunk");
        assert!(!first.is_empty());

        let landed = decoder.seek(Duration::from_millis(120)).unwrap();
        assert!(landed <= Duration::from_millis(130));
        while decoder.decode_next().unwrap().is_some() {}
    }

    #[test]
    fn decodes_seeks_and_extracts_tags_from_cbr_and_vbr_mp3_fixtures() {
        for (fixture, expected_title) in [
            ("sine_cbr_44100_stereo.mp3", "MP3 CBR"),
            ("sine_vbr_44100_stereo.mp3", "MP3 VBR"),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("fixtures")
                .join(fixture);
            let mut decoder = AudioDecoder::open(&path).expect("MP3 fixture should open");

            let info = decoder.stream_info().clone();
            assert_eq!(info.codec, "MP3");
            assert_eq!(info.sample_rate, 44_100);
            assert_eq!(info.channels, 2);
            assert_eq!(info.bits_per_sample, None);
            assert_eq!(info.bit_depth_label(), "Unavailable");
            assert!(info.seekable);
            assert!(info.duration.is_some());

            let meta = crate::metadata::extract_metadata(&path).expect("ID3 tags should extract");
            assert_eq!(meta.title.as_deref(), Some(expected_title));
            assert_eq!(meta.artist.as_deref(), Some("Termwave"));
            assert_eq!(meta.album.as_deref(), Some("Lossy Fixtures"));

            let first = decoder.decode_next().unwrap().expect("first MP3 frame");
            assert!(!first.is_empty());

            let landed = decoder.seek(Duration::from_millis(150)).unwrap();
            assert!(landed <= Duration::from_millis(220));
            while decoder.decode_next().unwrap().is_some() {}
        }
    }

    #[test]
    fn decodes_seeks_and_extracts_vorbis_comments_from_ogg_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_44100_stereo.ogg");
        let mut decoder = AudioDecoder::open(&path).expect("OGG Vorbis fixture should open");

        let info = decoder.stream_info().clone();
        assert_eq!(info.codec, "Vorbis");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.channels, 2);
        assert_eq!(info.bits_per_sample, None);
        assert!(info.seekable);

        let meta =
            crate::metadata::extract_metadata(&path).expect("Vorbis comments should extract");
        assert_eq!(meta.title.as_deref(), Some("Vorbis Sine"));
        assert_eq!(meta.artist.as_deref(), Some("Termwave"));
        assert_eq!(meta.album.as_deref(), Some("Ogg Fixtures"));

        let first = decoder.decode_next().unwrap().expect("first Vorbis packet");
        assert!(!first.is_empty());

        let landed = decoder.seek(Duration::from_millis(150)).unwrap();
        assert!(landed <= Duration::from_millis(260));
        while decoder.decode_next().unwrap().is_some() {}
    }

    #[test]
    fn decodes_seeks_and_extracts_tags_from_alac_m4a_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo_alac.m4a");
        let mut decoder = AudioDecoder::open(&path).expect("ALAC M4A fixture should open");

        let info = decoder.stream_info().clone();
        assert_eq!(info.codec, "ALAC");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.channels, 2);
        assert_eq!(info.bits_per_sample, Some(16));
        assert!(info.seekable);
        assert!(info.duration.is_some());

        let meta = crate::metadata::extract_metadata(&path).expect("MP4 tags should extract");
        assert_eq!(meta.title.as_deref(), Some("ALAC Sine"));
        assert_eq!(meta.artist.as_deref(), Some("Termwave"));
        assert_eq!(meta.album.as_deref(), Some("Lossless M4A"));

        let first = decoder.decode_next().unwrap().expect("first ALAC packet");
        assert!(!first.is_empty());

        let landed = decoder.seek(Duration::from_millis(150)).unwrap();
        assert!(landed <= Duration::from_millis(260));
        while decoder.decode_next().unwrap().is_some() {}
    }

    #[test]
    fn decodes_seeks_and_extracts_tags_from_aac_m4a_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_44100_stereo_aac.m4a");
        let mut decoder = AudioDecoder::open(&path).expect("AAC M4A fixture should open");

        let info = decoder.stream_info().clone();
        assert_eq!(info.codec, "AAC");
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.channels, 2);
        assert_eq!(info.bits_per_sample, None);
        assert_eq!(info.bit_depth_label(), "Unavailable");
        assert!(info.seekable);
        assert!(info.duration.is_some());

        let file_size = std::fs::metadata(&path).unwrap().len();
        assert!(estimate_bitrate_kbps(file_size, info.duration).is_some());

        let meta = crate::metadata::extract_metadata(&path).expect("AAC MP4 tags should extract");
        assert_eq!(meta.title.as_deref(), Some("AAC-LC Sine"));
        assert_eq!(meta.artist.as_deref(), Some("Termwave"));
        assert_eq!(meta.album.as_deref(), Some("Lossy M4A"));

        let first = decoder.decode_next().unwrap().expect("first AAC packet");
        assert!(!first.is_empty());

        let landed = decoder.seek(Duration::from_millis(150)).unwrap();
        assert!(landed <= Duration::from_millis(260));
        while decoder.decode_next().unwrap().is_some() {}
    }

    #[test]
    fn rejects_truncated_and_malformed_multi_codec_headers_without_panicking() {
        let cases: &[(&str, &[u8])] = &[
            ("wav", b"RIFF\x24\x00\x00\x00WAVEfmt "),
            ("wav", b"RIFF\xff\xff\xff\x7fWAVEdata\x10\x00\x00\x00"),
            ("aiff", b"FORM\x00\x00\x00\x20AIFFCOMM\x00"),
            ("mp3", b"ID3\x04\x00\x00\x00\x00\x00\x10\xff\xfb\x90\x00"),
            ("ogg", b"OggS\x00\x02\x00\x00\x00\x00\x00\x00"),
            (
                "m4a",
                b"\x00\x00\x00\x14ftypM4A \x00\x00\x00\x00M4A \x00\x00\x00\x00moov",
            ),
            ("m4a", b"\x00\x00\x00\x08ftyp\x00\x00\x00\x00mdat\xff"),
        ];

        for (ext, bytes) in cases {
            let result =
                AudioDecoder::from_source(Box::new(Cursor::new(bytes.to_vec())), Some(ext));
            assert!(
                result.is_err(),
                "expected malformed {ext} payload ({} bytes) to fail cleanly",
                bytes.len()
            );
        }
    }
}
