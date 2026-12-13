//! System audio output initialization and backend trait isolation.
//!
//! Encapsulates `rodio` / `cpal` and platform-specific hardware backends behind
//! internal trait boundaries (`AudioOutputBackend`, `AudioOutputStream`,
//! `OutputPlayerSink`) so higher-level playback and UI code remain OS-agnostic.

mod alsa_exclusive;
mod cpal_backend;
#[cfg(windows)]
mod wasapi_exclusive;

use std::fmt;
use std::sync::{Arc, Mutex};

use rodio::Source;
use serde::{Deserialize, Serialize};

use super::AudioError;

pub(crate) use cpal_backend::CpalAudioOutputBackend;

/// Audio output backend preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputBackend {
    /// Automatically select the platform default backend (WASAPI on Windows, ALSA/PipeWire on Linux).
    #[default]
    Auto,
    /// Windows Audio Session API (WASAPI).
    Wasapi,
    /// Linux Advanced Linux Sound Architecture (ALSA, including PipeWire ALSA PCM).
    Alsa,
    /// JACK Audio Connection Kit (Linux/cross-platform).
    Jack,
}

impl fmt::Display for OutputBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => write!(f, "Auto"),
            Self::Wasapi => write!(f, "WASAPI"),
            Self::Alsa => write!(f, "ALSA"),
            Self::Jack => write!(f, "JACK"),
        }
    }
}

impl OutputBackend {
    /// Returns `true` if this backend is compiled and supported on the current OS.
    pub fn is_supported_on_current_platform(self) -> bool {
        available_output_backends().contains(&self)
    }
}

/// Audio output sharing / rate-matching mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// Normal OS shared mixer output (safe default).
    #[default]
    Shared,
    /// Request matching source sample rate / direct configuration, falling back to [`Self::Shared`]
    /// if the device or OS mixer rejects the requested configuration.
    Exclusive,
}

impl fmt::Display for OutputMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared => write!(f, "Shared"),
            Self::Exclusive => write!(f, "Exclusive"),
        }
    }
}

/// Actual output capabilities reported by a system audio device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputCapabilities {
    /// Device name.
    pub device_name: String,
    /// Active platform backend label (e.g. `"WASAPI"`, `"ALSA"`, `"PipeWire (via ALSA)"`).
    pub backend: String,
    /// Supported `(min_hz, max_hz)` sample rate ranges.
    pub supported_sample_rates_hz: Vec<(u32, u32)>,
    /// Supported output channel counts.
    pub supported_channels: Vec<u16>,
    /// Supported sample formats reported by the backend.
    pub supported_formats: Vec<String>,
    /// Whether true OS-level hardware exclusive mode is verified by the active backend.
    pub hardware_exclusive_verified: bool,
}

impl OutputCapabilities {
    /// Returns `true` if `sample_rate_hz` falls within any supported device range.
    pub fn supports_sample_rate(&self, sample_rate_hz: u32) -> bool {
        sample_rate_hz > 0
            && self
                .supported_sample_rates_hz
                .iter()
                .any(|&(min_hz, max_hz)| (min_hz..=max_hz).contains(&sample_rate_hz))
    }
}

/// Properties of the initialized system audio output device and stream.
///
/// These values reflect the active OS audio output sink (e.g. WASAPI on
/// Windows, ALSA/PipeWire on Linux), which may differ from the decoded
/// source file's sample rate or bit depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDeviceInfo {
    /// Human-readable name of the selected output device.
    pub name: String,
    /// Active output stream sample rate in Hz.
    pub sample_rate: u32,
    /// Active output stream channel count.
    pub channels: u16,
    /// Active output sample format reported by the backend.
    pub sample_format: String,
    /// Active platform audio backend label (e.g. `"WASAPI"`, `"ALSA"`).
    pub backend: String,
    /// Active output mode (`Shared` or `Exclusive`).
    pub mode: OutputMode,
    /// Whether bit-perfect unmixed hardware output has been verified.
    pub bit_perfect_verified: bool,
    /// Reason if an exclusive/rate-matched request fell back to shared output.
    pub fallback_reason: Option<String>,
}

impl OutputDeviceInfo {
    /// Placeholder device metadata used when playback is stopped before opening output.
    pub(crate) fn uninitialized() -> Self {
        Self {
            name: "Not initialized".to_string(),
            sample_rate: 0,
            channels: 0,
            sample_format: "none".to_string(),
            backend: "none".to_string(),
            mode: OutputMode::Shared,
            bit_perfect_verified: false,
            fallback_reason: None,
        }
    }

    /// Returns `true` when the output sample rate differs from `source_sample_rate`.
    pub fn is_resampling(&self, source_sample_rate: u32) -> bool {
        source_sample_rate > 0 && self.sample_rate > 0 && self.sample_rate != source_sample_rate
    }

    /// Evaluates whether hardware output is strictly bit-perfect for the active
    /// source and DSP pipeline state.
    pub fn evaluate_bit_perfect(
        &self,
        source_sample_rate: u32,
        volume_percent: u8,
        muted: bool,
        replay_gain_is_off: bool,
        equalizer_is_neutral: bool,
        software_resampling_active: bool,
    ) -> bool {
        self.mode == OutputMode::Exclusive
            && source_sample_rate > 0
            && self.sample_rate == source_sample_rate
            && !muted
            && volume_percent == 100
            && replay_gain_is_off
            && equalizer_is_neutral
            && !software_resampling_active
            && !self.is_resampling(source_sample_rate)
    }

    /// Formats the verified output signal path status for CLI and TUI telemetry.
    pub fn status_telemetry_label(
        &self,
        source_sample_rate: u32,
        software_resampling_active: bool,
    ) -> String {
        let base = if self.bit_perfect_verified {
            "Bit-Perfect (Exclusive)"
        } else if self.mode == OutputMode::Exclusive {
            "Exclusive (DSP Active)"
        } else {
            "Shared (Mixer)"
        };
        if software_resampling_active || self.is_resampling(source_sample_rate) {
            format!("{base} | resampled")
        } else {
            base.to_string()
        }
    }
}

impl fmt::Display for OutputDeviceInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} Hz, {} ch, {}, {} / {})",
            self.name, self.sample_rate, self.channels, self.sample_format, self.backend, self.mode
        )
    }
}

/// Descriptor for an enumerated system audio output device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceDescriptor {
    /// Human-readable device name.
    pub name: String,
    /// Whether this device is currently the system default output.
    pub is_default: bool,
    /// Platform audio driver name when reported by the backend (e.g. `"wasapi"`, `"alsa"`).
    pub driver: Option<String>,
}

/// Request parameters supplied when opening an audio output stream through a backend.
#[derive(Clone)]
pub(crate) struct OutputOpenRequest {
    pub preferred_device: Option<String>,
    pub backend: OutputBackend,
    pub mode: OutputMode,
    pub target_sample_rate: Option<u32>,
    pub target_channels: Option<u16>,
    pub error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
}

/// Type-erased playback queue/control sink attached to an active output stream.
pub(crate) trait OutputPlayerSink: Send {
    fn append_source(&self, source: Box<dyn Source<Item = f32> + Send>);
    fn play(&self);
    fn pause(&self);
    fn stop(&self);
    fn clear(&self);
    fn set_volume(&self, level: f32);
    fn len(&self) -> usize;
    fn empty(&self) -> bool {
        self.len() == 0
    }
}

/// Controller-facing wrapper around an abstract [`OutputPlayerSink`].
pub(crate) struct OutputPlayer {
    inner: Box<dyn OutputPlayerSink>,
}

impl OutputPlayer {
    pub(crate) fn new(inner: Box<dyn OutputPlayerSink>) -> Self {
        Self { inner }
    }

    pub(crate) fn append<S>(&self, source: S)
    where
        S: Source<Item = f32> + Send + 'static,
    {
        self.inner.append_source(Box::new(source));
    }

    pub(crate) fn append_boxed(&self, source: Box<dyn Source<Item = f32> + Send>) {
        self.inner.append_source(source);
    }

    pub(crate) fn play(&self) {
        self.inner.play();
    }

    pub(crate) fn pause(&self) {
        self.inner.pause();
    }

    pub(crate) fn stop(&self) {
        self.inner.stop();
    }

    pub(crate) fn clear(&self) {
        self.inner.clear();
    }

    pub(crate) fn set_volume(&self, level: f32) {
        self.inner.set_volume(level);
    }

    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.inner.len()
    }

    pub(crate) fn empty(&self) -> bool {
        self.inner.empty()
    }
}

/// Opened audio output stream handle owned by [`AudioOutput`].
pub(crate) trait AudioOutputStream: Send {
    fn create_player(&self) -> OutputPlayer;
    fn device_info(&self) -> &OutputDeviceInfo;
    fn is_device_still_available(&self) -> bool;
    #[cfg(test)]
    fn mixer(&self) -> Option<&rodio::mixer::Mixer> {
        None
    }
}

/// Internal OS/host audio backend trait decoupling [`PlaybackController`] from specific audio APIs.
pub(crate) trait AudioOutputBackend: Send + Sync {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError>;
    fn query_capabilities(
        &self,
        preferred_device: Option<&str>,
        backend: OutputBackend,
    ) -> Result<OutputCapabilities, AudioError>;
    fn open_stream(
        &self,
        request: &OutputOpenRequest,
    ) -> Result<Box<dyn AudioOutputStream>, AudioError>;
}

/// Wrapper stream preserving shared CPAL playback while recording why an exclusive
/// backend attempt fell back to [`OutputMode::Shared`].
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub(crate) struct FallbackOutputStream {
    inner: Box<dyn AudioOutputStream>,
    info: OutputDeviceInfo,
}

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
impl FallbackOutputStream {
    pub(crate) fn new(inner: Box<dyn AudioOutputStream>, fallback_reason: String) -> Self {
        let mut info = inner.device_info().clone();
        info.mode = OutputMode::Shared;
        info.bit_perfect_verified = false;
        info.fallback_reason = Some(fallback_reason);
        Self { inner, info }
    }
}

impl AudioOutputStream for FallbackOutputStream {
    fn create_player(&self) -> OutputPlayer {
        self.inner.create_player()
    }

    fn device_info(&self) -> &OutputDeviceInfo {
        &self.info
    }

    fn is_device_still_available(&self) -> bool {
        self.inner.is_device_still_available()
    }

    #[cfg(test)]
    fn mixer(&self) -> Option<&rodio::mixer::Mixer> {
        self.inner.mixer()
    }
}

/// Handle to an initialized system audio output stream.
pub struct AudioOutput {
    stream: Box<dyn AudioOutputStream>,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioOutput")
            .field("device_info", self.device_info())
            .finish_non_exhaustive()
    }
}

impl AudioOutput {
    /// Initializes system audio output using the default output device.
    pub fn open_default() -> Result<Self, AudioError> {
        Self::open_default_with_error_sink(None)
    }

    /// Initializes system audio output using the default output device, routing
    /// asynchronous stream/device errors into the provided shared error sink.
    pub fn open_default_with_error_sink(
        error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
    ) -> Result<Self, AudioError> {
        Self::open_device_with_error_sink(None, error_sink)
    }

    /// Initializes system audio output for an optional preferred device name,
    /// falling back to the default device when `preferred_device` is `None` or blank.
    pub fn open_device(preferred_device: Option<&str>) -> Result<Self, AudioError> {
        Self::open_device_with_error_sink(preferred_device, None)
    }

    /// Initializes system audio output for an optional preferred device name,
    /// routing asynchronous stream/device errors into `error_sink`.
    pub fn open_device_with_error_sink(
        preferred_device: Option<&str>,
        error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
    ) -> Result<Self, AudioError> {
        Self::open_configured(
            preferred_device,
            OutputBackend::Auto,
            OutputMode::Shared,
            None,
            None,
            error_sink,
        )
    }

    /// Initializes system audio output with explicit backend, output mode, and
    /// optional target sample rate/channels, preserving [`OutputMode::Shared`] as
    /// an automatic fallback if exclusive/rate-matched initialization is unsupported.
    pub fn open_configured(
        preferred_device: Option<&str>,
        backend: OutputBackend,
        mode: OutputMode,
        target_sample_rate: Option<u32>,
        target_channels: Option<u16>,
        error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
    ) -> Result<Self, AudioError> {
        #[cfg(windows)]
        let host_backend = wasapi_exclusive::WasapiExclusiveBackend::new(CpalAudioOutputBackend);
        #[cfg(target_os = "linux")]
        let host_backend = alsa_exclusive::LinuxExclusiveBackend::new(
            CpalAudioOutputBackend,
            alsa_exclusive::SysLinuxHardwareProber,
        );
        #[cfg(not(any(windows, target_os = "linux")))]
        let host_backend = CpalAudioOutputBackend;
        Self::open_with_backend(
            &host_backend,
            &OutputOpenRequest {
                preferred_device: preferred_device.map(str::to_string),
                backend,
                mode,
                target_sample_rate,
                target_channels,
                error_sink,
            },
        )
    }

    pub(crate) fn open_with_backend(
        backend: &dyn AudioOutputBackend,
        request: &OutputOpenRequest,
    ) -> Result<Self, AudioError> {
        let stream = backend.open_stream(request)?;
        Ok(Self { stream })
    }

    /// Creates a new playback sink bound to this initialized output stream.
    pub(crate) fn create_player(&self) -> OutputPlayer {
        self.stream.create_player()
    }

    /// Checks whether this initialized output device is still present on the host.
    pub fn is_device_still_available(&self) -> bool {
        self.stream.is_device_still_available()
    }

    /// Returns properties of the initialized audio output device.
    pub fn device_info(&self) -> &OutputDeviceInfo {
        self.stream.device_info()
    }

    /// Returns a reference to the underlying mixer when backed by Rodio's shared mixer.
    #[cfg(test)]
    pub(crate) fn mixer(&self) -> Option<&rodio::mixer::Mixer> {
        self.stream.mixer()
    }
}

/// Returns the audio output backends compiled and available on the current OS.
pub fn available_output_backends() -> Vec<OutputBackend> {
    cpal_backend::available_output_backends()
}

/// Queries actual supported output capabilities for the selected or default device.
pub fn query_device_capabilities(
    preferred_device: Option<&str>,
    backend: OutputBackend,
) -> Result<OutputCapabilities, AudioError> {
    #[cfg(windows)]
    {
        wasapi_exclusive::WasapiExclusiveBackend::new(CpalAudioOutputBackend)
            .query_capabilities(preferred_device, backend)
    }
    #[cfg(target_os = "linux")]
    {
        alsa_exclusive::LinuxExclusiveBackend::new(
            CpalAudioOutputBackend,
            alsa_exclusive::SysLinuxHardwareProber,
        )
        .query_capabilities(preferred_device, backend)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        CpalAudioOutputBackend.query_capabilities(preferred_device, backend)
    }
}

/// Enumerates available system audio output devices, marking the default device.
pub fn enumerate_output_devices() -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
    CpalAudioOutputBackend.enumerate_devices()
}

/// Returns `true` if an audio output device with `name` is currently available.
pub fn is_output_device_available(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    enumerate_output_devices()
        .map(|list| {
            list.iter()
                .any(|dev| dev.name.trim().eq_ignore_ascii_case(trimmed))
        })
        .unwrap_or(false)
}

/// Detects the system's default audio output device and returns its name.
pub fn detect_default_output_device() -> Result<String, AudioError> {
    cpal_backend::detect_default_output_device()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    struct MockSinkState {
        queued: AtomicUsize,
        playing: AtomicBool,
        volume_bits: Mutex<f32>,
    }

    struct MockPlayerSink {
        state: Arc<MockSinkState>,
    }

    impl OutputPlayerSink for MockPlayerSink {
        fn append_source(&self, _source: Box<dyn Source<Item = f32> + Send>) {
            self.state.queued.fetch_add(1, Ordering::AcqRel);
        }

        fn play(&self) {
            self.state.playing.store(true, Ordering::Release);
        }

        fn pause(&self) {
            self.state.playing.store(false, Ordering::Release);
        }

        fn stop(&self) {
            self.state.playing.store(false, Ordering::Release);
            self.state.queued.store(0, Ordering::Release);
        }

        fn clear(&self) {
            self.state.queued.store(0, Ordering::Release);
        }

        fn set_volume(&self, level: f32) {
            *self.state.volume_bits.lock().unwrap() = level;
        }

        fn len(&self) -> usize {
            self.state.queued.load(Ordering::Acquire)
        }
    }

    struct MockStream {
        info: OutputDeviceInfo,
        state: Arc<MockSinkState>,
    }

    impl AudioOutputStream for MockStream {
        fn create_player(&self) -> OutputPlayer {
            OutputPlayer::new(Box::new(MockPlayerSink {
                state: Arc::clone(&self.state),
            }))
        }

        fn device_info(&self) -> &OutputDeviceInfo {
            &self.info
        }

        fn is_device_still_available(&self) -> bool {
            true
        }
    }

    struct MockBackend {
        state: Arc<MockSinkState>,
    }

    impl AudioOutputBackend for MockBackend {
        fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
            Ok(vec![AudioDeviceDescriptor {
                name: "Mock Reference DAC".to_string(),
                is_default: true,
                driver: Some("mock".to_string()),
            }])
        }

        fn query_capabilities(
            &self,
            _preferred_device: Option<&str>,
            _backend: OutputBackend,
        ) -> Result<OutputCapabilities, AudioError> {
            Ok(OutputCapabilities {
                device_name: "Mock Reference DAC".to_string(),
                backend: "Mock".to_string(),
                supported_sample_rates_hz: vec![(44_100, 192_000)],
                supported_channels: vec![2],
                supported_formats: vec!["I24".to_string()],
                hardware_exclusive_verified: true,
            })
        }

        fn open_stream(
            &self,
            request: &OutputOpenRequest,
        ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
            Ok(Box::new(MockStream {
                info: OutputDeviceInfo {
                    name: request
                        .preferred_device
                        .clone()
                        .unwrap_or_else(|| "Mock Reference DAC".to_string()),
                    sample_rate: request.target_sample_rate.unwrap_or(96_000),
                    channels: request.target_channels.unwrap_or(2),
                    sample_format: "I24".to_string(),
                    backend: "Mock".to_string(),
                    mode: request.mode,
                    bit_perfect_verified: request.mode == OutputMode::Exclusive,
                    fallback_reason: None,
                },
                state: Arc::clone(&self.state),
            }))
        }
    }

    #[test]
    fn custom_audio_output_backend_drives_stream_and_player_lifecycle() {
        let state = Arc::new(MockSinkState {
            queued: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            volume_bits: Mutex::new(1.0),
        });
        let backend = MockBackend {
            state: Arc::clone(&state),
        };
        let req = OutputOpenRequest {
            preferred_device: Some("Reference DAC".to_string()),
            backend: OutputBackend::Auto,
            mode: OutputMode::Exclusive,
            target_sample_rate: Some(96_000),
            target_channels: Some(2),
            error_sink: None,
        };

        let output = AudioOutput::open_with_backend(&backend, &req).unwrap();
        assert_eq!(output.device_info().name, "Reference DAC");
        assert_eq!(output.device_info().sample_rate, 96_000);
        assert!(output.device_info().bit_perfect_verified);
        assert!(output.is_device_still_available());
        assert!(output.mixer().is_none());

        let player = output.create_player();
        assert!(player.empty());
        player.set_volume(0.75);
        player.append(rodio::source::Zero::new(
            std::num::NonZeroU16::new(2).unwrap(),
            std::num::NonZeroU32::new(96_000).unwrap(),
        ));
        assert_eq!(player.len(), 1);
        player.play();
        assert!(state.playing.load(Ordering::Acquire));
        player.pause();
        assert!(!state.playing.load(Ordering::Acquire));
        player.stop();
        assert!(player.empty());
    }

    #[test]
    fn evaluates_bit_perfect_and_telemetry_labels_across_dsp_and_rate_states() {
        let mut info = OutputDeviceInfo {
            name: "USB DAC".to_string(),
            sample_rate: 96_000,
            channels: 2,
            sample_format: "I24/32 (Exclusive)".to_string(),
            backend: "WASAPI".to_string(),
            mode: OutputMode::Exclusive,
            bit_perfect_verified: false,
            fallback_reason: None,
        };

        assert!(info.evaluate_bit_perfect(96_000, 100, false, true, true, false));
        info.bit_perfect_verified =
            info.evaluate_bit_perfect(96_000, 100, false, true, true, false);
        assert_eq!(
            info.status_telemetry_label(96_000, false),
            "Bit-Perfect (Exclusive)"
        );

        // Software DSP changes clear bit_perfect_verified cleanly.
        assert!(!info.evaluate_bit_perfect(96_000, 80, false, true, true, false));
        assert!(!info.evaluate_bit_perfect(96_000, 100, true, true, true, false));
        assert!(!info.evaluate_bit_perfect(96_000, 100, false, false, true, false));
        assert!(!info.evaluate_bit_perfect(96_000, 100, false, true, false, false));
        assert!(!info.evaluate_bit_perfect(96_000, 100, false, true, true, true));

        info.bit_perfect_verified = false;
        assert_eq!(
            info.status_telemetry_label(96_000, false),
            "Exclusive (DSP Active)"
        );
        assert_eq!(
            info.status_telemetry_label(48_000, false),
            "Exclusive (DSP Active) | resampled"
        );

        info.mode = OutputMode::Shared;
        assert_eq!(info.status_telemetry_label(96_000, false), "Shared (Mixer)");
        assert_eq!(
            info.status_telemetry_label(44_100, false),
            "Shared (Mixer) | resampled"
        );
    }
}
