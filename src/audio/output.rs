//! System audio output initialization and backend isolation.
//!
//! Encapsulates `rodio` and `cpal` behind a platform-agnostic interface so
//! higher-level playback and UI code never depend directly on OS audio APIs.

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::{DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink};

use super::AudioError;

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
}

impl OutputDeviceInfo {
    /// Placeholder device metadata used when playback is stopped before opening output.
    pub(crate) fn uninitialized() -> Self {
        Self {
            name: "Not initialized".to_string(),
            sample_rate: 0,
            channels: 0,
            sample_format: "none".to_string(),
        }
    }
}

impl fmt::Display for OutputDeviceInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} Hz, {} ch, {})",
            self.name, self.sample_rate, self.channels, self.sample_format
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
    /// Platform audio driver name when reported by CPAL (e.g. `"wasapi"`, `"alsa"`).
    pub driver: Option<String>,
}

/// Handle to an initialized system audio output stream.
pub struct AudioOutput {
    sink: MixerDeviceSink,
    device_info: OutputDeviceInfo,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioOutput")
            .field("device_info", &self.device_info)
            .finish_non_exhaustive()
    }
}

impl AudioOutput {
    /// Initializes system audio output using the default output device.
    ///
    /// Falls back through available host output devices if the default device
    /// cannot be opened directly, and returns [`AudioError::NoOutputDevice`]
    /// if no usable output device exists.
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
        let requested = preferred_device
            .map(str::trim)
            .filter(|name| !name.is_empty());

        let (detected_name, mut sink) = if let Some(target_name) = requested {
            let device = find_output_device_by_name(target_name)?;
            let actual_name = device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| target_name.to_string());
            let sink =
                open_named_sink_with_callback(device, error_sink).map_err(map_device_sink_error)?;
            (Some(actual_name), sink)
        } else {
            let detected_name = detect_default_output_device().ok();
            let sink = match error_sink {
                Some(sink_err) => open_sink_with_callback(make_cpal_error_callback(sink_err))
                    .map_err(map_device_sink_error)?,
                None => DeviceSinkBuilder::open_default_sink().map_err(map_device_sink_error)?,
            };
            (detected_name, sink)
        };
        sink.log_on_drop(false);

        let config = sink.config();
        let device_info = OutputDeviceInfo {
            name: detected_name.unwrap_or_else(|| "Default Output Device".to_string()),
            sample_rate: config.sample_rate().get(),
            channels: config.channel_count().get(),
            sample_format: format!("{:?}", config.sample_format()),
        };

        Ok(Self { sink, device_info })
    }

    /// Checks whether this initialized output device is still present on the host.
    pub fn is_device_still_available(&self) -> bool {
        is_output_device_available(&self.device_info.name)
    }

    /// Returns properties of the initialized audio output device.
    pub fn device_info(&self) -> &OutputDeviceInfo {
        &self.device_info
    }

    /// Returns a reference to the underlying mixer for audio playback scheduling.
    pub(crate) fn mixer(&self) -> &rodio::mixer::Mixer {
        self.sink.mixer()
    }
}

fn make_cpal_error_callback(
    sink: Arc<Mutex<Option<AudioError>>>,
) -> impl FnMut(rodio::cpal::Error) + Send + Clone + 'static {
    move |err: rodio::cpal::Error| {
        if err.kind() == rodio::cpal::ErrorKind::Xrun {
            return;
        }
        let audio_err = map_cpal_stream_error(&err);
        if let Ok(mut slot) = sink.lock()
            && slot.is_none()
        {
            *slot = Some(audio_err);
        }
    }
}

fn open_named_sink_with_callback(
    device: rodio::cpal::Device,
    error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
) -> Result<MixerDeviceSink, DeviceSinkError> {
    let builder = DeviceSinkBuilder::from_device(device)?;
    match error_sink {
        Some(sink) => builder
            .with_error_callback(make_cpal_error_callback(sink))
            .open_sink_or_fallback(),
        None => builder.open_sink_or_fallback(),
    }
}

fn find_output_device_by_name(target_name: &str) -> Result<rodio::cpal::Device, AudioError> {
    let host = rodio::cpal::default_host();
    let devices = host.output_devices().map_err(|err| {
        AudioError::Backend(format!("failed to enumerate audio output devices: {err}"))
    })?;
    let target_lower = target_name.trim().to_ascii_lowercase();
    for device in devices {
        if let Ok(desc) = device.description()
            && desc.name().trim().to_ascii_lowercase() == target_lower
        {
            return Ok(device);
        }
    }
    Err(AudioError::DeviceLost(format!(
        "selected audio output device '{target_name}' is not available"
    )))
}

/// Enumerates available system audio output devices, marking the default device.
pub fn enumerate_output_devices() -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
    let host = rodio::cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|dev| dev.description().ok().map(|d| d.name().to_string()));
    let devices = host.output_devices().map_err(|err| {
        AudioError::Backend(format!("failed to enumerate audio output devices: {err}"))
    })?;

    let mut out = Vec::new();
    for device in devices {
        let Ok(desc) = device.description() else {
            continue;
        };
        let driver = desc.driver().map(str::to_string);
        if driver.as_deref() == Some("null") {
            continue;
        }
        let name = desc.name().to_string();
        let is_default = default_name
            .as_ref()
            .is_some_and(|def| def.eq_ignore_ascii_case(&name));
        out.push(AudioDeviceDescriptor {
            name,
            is_default,
            driver,
        });
    }
    Ok(out)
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

/// Opens the default output sink using a custom CPAL stream error callback.
fn open_sink_with_callback<F>(error_callback: F) -> Result<MixerDeviceSink, DeviceSinkError>
where
    F: FnMut(rodio::cpal::Error) + Send + Clone + 'static,
{
    DeviceSinkBuilder::from_default_device()
        .map(|builder| builder.with_error_callback(error_callback.clone()))
        .and_then(|b| b.open_stream())
        .or_else(|original_err| {
            let devices = match rodio::cpal::default_host().output_devices() {
                Ok(devices) => devices,
                Err(_) => return Err(original_err),
            };
            devices
                .filter(|dev| {
                    dev.description()
                        .map(|desc| desc.driver().is_some_and(|driver| driver != "null"))
                        .unwrap_or(false)
                })
                .find_map(|d| {
                    DeviceSinkBuilder::from_device(d)
                        .map(|b| b.with_error_callback(error_callback.clone()))
                        .and_then(|b| b.open_sink_or_fallback())
                        .ok()
                })
                .ok_or(original_err)
        })
}

/// Maps asynchronous CPAL stream errors to structured [`AudioError`] variants.
pub(crate) fn map_cpal_stream_error(err: &rodio::cpal::Error) -> AudioError {
    match err.kind() {
        rodio::cpal::ErrorKind::DeviceNotAvailable
        | rodio::cpal::ErrorKind::DeviceChanged
        | rodio::cpal::ErrorKind::StreamInvalidated
        | rodio::cpal::ErrorKind::HostUnavailable => {
            AudioError::DeviceLost(format!("audio output device was disconnected: {err}"))
        }
        rodio::cpal::ErrorKind::PermissionDenied => AudioError::PermissionDenied {
            path: PathBuf::from("audio output device"),
        },
        _ => AudioError::Backend(format!("audio output stream error: {err}")),
    }
}

/// Detects the system's default audio output device and returns its name.
pub fn detect_default_output_device() -> Result<String, AudioError> {
    let host = rodio::cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or(AudioError::NoOutputDevice)?;

    let name = device
        .description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "Default Output Device".to_string());

    Ok(name)
}

/// Maps `rodio::DeviceSinkError` variants into structured [`AudioError`] values.
fn map_device_sink_error(err: DeviceSinkError) -> AudioError {
    match err {
        DeviceSinkError::NoDevice => AudioError::NoOutputDevice,
        DeviceSinkError::DefaultSinkConfigError(cause) => {
            AudioError::Backend(format!("failed to query default output config: {cause}"))
        }
        DeviceSinkError::BuildError(cause) => {
            AudioError::Backend(format!("failed to open audio output stream: {cause}"))
        }
        DeviceSinkError::PlayError(cause) => {
            AudioError::Backend(format!("failed to start audio output stream: {cause}"))
        }
        DeviceSinkError::SupportedConfigsError(cause) => {
            AudioError::Backend(format!("failed to query supported output configs: {cause}"))
        }
        DeviceSinkError::UnsupportedSampleFormat => {
            AudioError::Backend("audio device uses an unsupported sample format".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_no_device_error_to_no_output_device() {
        let err = map_device_sink_error(DeviceSinkError::NoDevice);
        assert!(matches!(err, AudioError::NoOutputDevice));
        assert_eq!(err.to_string(), "no audio output device available");
    }

    #[test]
    fn maps_unsupported_sample_format_to_backend_error() {
        let err = map_device_sink_error(DeviceSinkError::UnsupportedSampleFormat);
        assert!(matches!(err, AudioError::Backend(_)));
        assert!(err.to_string().contains("unsupported sample format"));
    }

    #[test]
    fn maps_cpal_device_disconnection_errors_to_device_lost() {
        use rodio::cpal::{Error as CpalError, ErrorKind as CpalErrorKind};

        let err = CpalError::new(CpalErrorKind::DeviceNotAvailable);
        let mapped = map_cpal_stream_error(&err);
        assert!(matches!(mapped, AudioError::DeviceLost(_)));
        assert!(mapped.to_string().contains("disconnected"));

        let err_inv = CpalError::new(CpalErrorKind::StreamInvalidated);
        let mapped_inv = map_cpal_stream_error(&err_inv);
        assert!(matches!(mapped_inv, AudioError::DeviceLost(_)));

        let err_host = CpalError::new(CpalErrorKind::HostUnavailable);
        let mapped_host = map_cpal_stream_error(&err_host);
        assert!(matches!(mapped_host, AudioError::DeviceLost(_)));

        let err_perm = CpalError::new(CpalErrorKind::PermissionDenied);
        let mapped_perm = map_cpal_stream_error(&err_perm);
        assert!(matches!(mapped_perm, AudioError::PermissionDenied { .. }));

        let err_busy = CpalError::new(CpalErrorKind::DeviceBusy);
        let mapped_busy = map_cpal_stream_error(&err_busy);
        assert!(matches!(mapped_busy, AudioError::Backend(_)));
    }

    #[test]
    fn formats_output_device_info_cleanly() {
        let info = OutputDeviceInfo {
            name: "Speakers (Realtek Audio)".to_string(),
            sample_rate: 48_000,
            channels: 2,
            sample_format: "F32".to_string(),
        };
        assert_eq!(
            info.to_string(),
            "Speakers (Realtek Audio) (48000 Hz, 2 ch, F32)"
        );
    }

    #[test]
    fn opens_default_system_audio_output_or_reports_no_device() {
        match AudioOutput::open_default() {
            Ok(output) => {
                let info = output.device_info();
                assert!(!info.name.is_empty());
                assert!(info.sample_rate > 0);
                assert!(info.channels > 0);
                assert!(!info.sample_format.is_empty());
                let _mixer = output.mixer();
                eprintln!("Detected audio output: {info}");
            }
            Err(AudioError::NoOutputDevice) => {
                // Acceptable in headless CI environments without audio hardware.
                eprintln!("No audio output device present in current environment");
            }
            Err(other) => {
                panic!("unexpected audio output initialization error: {other}");
            }
        }
    }

    #[test]
    fn enumerates_output_devices_and_rejects_missing_named_device() {
        let err =
            AudioOutput::open_device(Some("NonExistent Termwave Virtual DAC 9999")).unwrap_err();
        assert!(matches!(err, AudioError::DeviceLost(_)));
        assert!(!is_output_device_available(
            "NonExistent Termwave Virtual DAC 9999"
        ));

        if let Ok(devices) = enumerate_output_devices() {
            for dev in &devices {
                assert!(!dev.name.is_empty());
            }
        }
    }
}
