//! Default shared/rate-matched host audio backend built on `rodio` and `cpal`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::{DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Player, Source};

use crate::audio::AudioError;

use super::{
    AudioDeviceDescriptor, AudioOutputBackend, AudioOutputStream, OutputBackend,
    OutputCapabilities, OutputDeviceInfo, OutputMode, OutputOpenRequest, OutputPlayer,
    OutputPlayerSink, is_output_device_available,
};

/// Host audio backend backed by `rodio` and `cpal`.
pub(crate) struct CpalAudioOutputBackend;

impl AudioOutputBackend for CpalAudioOutputBackend {
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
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

    fn query_capabilities(
        &self,
        preferred_device: Option<&str>,
        backend: OutputBackend,
    ) -> Result<OutputCapabilities, AudioError> {
        let host = resolve_cpal_host(backend)?;
        let device = if let Some(name) = preferred_device.map(str::trim).filter(|s| !s.is_empty()) {
            find_output_device_by_name_on_host(&host, name)?
        } else {
            host.default_output_device()
                .ok_or(AudioError::NoOutputDevice)?
        };
        let device_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Default Output Device".to_string());
        let backend_label = detect_backend_label(host.id(), &device_name);

        let ranges = device.supported_output_configs().map_err(|err| {
            AudioError::Backend(format!("failed to query output device capabilities: {err}"))
        })?;

        let mut supported_sample_rates_hz = Vec::new();
        let mut supported_channels = Vec::new();
        let mut supported_formats = Vec::new();

        for range in ranges {
            let rate_pair = (range.min_sample_rate(), range.max_sample_rate());
            if !supported_sample_rates_hz.contains(&rate_pair) {
                supported_sample_rates_hz.push(rate_pair);
            }
            let ch = range.channels();
            if !supported_channels.contains(&ch) {
                supported_channels.push(ch);
            }
            let fmt = format!("{:?}", range.sample_format());
            if !supported_formats.contains(&fmt) {
                supported_formats.push(fmt);
            }
        }
        supported_channels.sort_unstable();

        Ok(OutputCapabilities {
            device_name,
            backend: backend_label,
            supported_sample_rates_hz,
            supported_channels,
            supported_formats,
            hardware_exclusive_verified: false,
        })
    }

    fn open_stream(
        &self,
        request: &OutputOpenRequest,
    ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
        let backend = request.backend;
        let mode = request.mode;
        let host = resolve_cpal_host(backend).inspect_err(|err| {
            tracing::error!(
                backend = %backend,
                error = %crate::logging::redact_sensitive_text(&err.to_string()),
                "failed to resolve audio output backend"
            );
        })?;
        let requested = request
            .preferred_device
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());

        let mut actual_mode = mode;
        let mut fallback_reason: Option<String> = None;

        let (detected_name, mut sink) = if let Some(target_name) = requested {
            let device =
                find_output_device_by_name_on_host(&host, target_name).inspect_err(|err| {
                    tracing::error!(
                        backend = %backend,
                        device = %target_name,
                        error = %crate::logging::redact_sensitive_text(&err.to_string()),
                        "failed to locate requested audio output device"
                    );
                })?;
            let actual_name = device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| target_name.to_string());

            let sink = if mode == OutputMode::Exclusive {
                match try_open_rate_matched_sink(
                    &device,
                    request.target_sample_rate,
                    request.target_channels,
                    request.error_sink.clone(),
                ) {
                    Ok(s) => s,
                    Err(reason) => {
                        tracing::warn!(
                            backend = %backend,
                            device = %actual_name,
                            reason = %reason,
                            "exclusive audio output unavailable; falling back to shared output"
                        );
                        actual_mode = OutputMode::Shared;
                        fallback_reason = Some(reason);
                        open_named_sink_with_callback(device, request.error_sink.clone())
                            .map_err(map_device_sink_error)?
                    }
                }
            } else {
                open_named_sink_with_callback(device, request.error_sink.clone())
                    .map_err(map_device_sink_error)?
            };
            (Some(actual_name), sink)
        } else if mode == OutputMode::Exclusive {
            if let Some(default_dev) = host.default_output_device() {
                let actual_name = default_dev.description().map(|d| d.name().to_string()).ok();
                let sink = match try_open_rate_matched_sink(
                    &default_dev,
                    request.target_sample_rate,
                    request.target_channels,
                    request.error_sink.clone(),
                ) {
                    Ok(s) => s,
                    Err(reason) => {
                        tracing::warn!(
                            backend = %backend,
                            device = actual_name.as_deref().unwrap_or("default"),
                            reason = %reason,
                            "exclusive audio output unavailable; falling back to shared output"
                        );
                        actual_mode = OutputMode::Shared;
                        fallback_reason = Some(reason);
                        open_named_sink_with_callback(default_dev, request.error_sink.clone())
                            .map_err(map_device_sink_error)?
                    }
                };
                (actual_name, sink)
            } else {
                tracing::error!(backend = %backend, "no default audio output device available");
                return Err(AudioError::NoOutputDevice);
            }
        } else if backend != OutputBackend::Auto {
            let default_dev = host.default_output_device().ok_or_else(|| {
                tracing::error!(backend = %backend, "no default audio output device available");
                AudioError::NoOutputDevice
            })?;
            let actual_name = default_dev.description().map(|d| d.name().to_string()).ok();
            let sink = open_named_sink_with_callback(default_dev, request.error_sink.clone())
                .map_err(map_device_sink_error)?;
            (actual_name, sink)
        } else {
            let detected_name = detect_default_output_device().ok();
            let sink = match &request.error_sink {
                Some(sink_err) => {
                    open_sink_with_callback(make_cpal_error_callback(Arc::clone(sink_err)))
                        .map_err(map_device_sink_error)
                }
                None => DeviceSinkBuilder::open_default_sink().map_err(map_device_sink_error),
            }
            .inspect_err(|err| {
                tracing::error!(
                    backend = %backend,
                    error = %crate::logging::redact_sensitive_text(&err.to_string()),
                    "failed to initialize default audio output sink"
                );
            })?;
            (detected_name, sink)
        };
        sink.log_on_drop(false);

        let config = sink.config();
        let resolved_name = detected_name.unwrap_or_else(|| "Default Output Device".to_string());
        let backend_label = detect_backend_label(host.id(), &resolved_name);
        let device_info = OutputDeviceInfo {
            name: resolved_name,
            sample_rate: config.sample_rate().get(),
            channels: config.channel_count().get(),
            sample_format: format!("{:?}", config.sample_format()),
            backend: backend_label,
            mode: actual_mode,
            // Rodio's MixerDeviceSink routes through the OS mixer (WASAPI shared / ALSA/PipeWire),
            // so we never falsely claim verified hardware bit-perfect output here.
            bit_perfect_verified: false,
            fallback_reason,
        };

        tracing::info!(
            device = %device_info.name,
            backend = %device_info.backend,
            mode = %device_info.mode,
            sample_rate = device_info.sample_rate,
            channels = device_info.channels,
            sample_format = %device_info.sample_format,
            "audio output initialized"
        );

        Ok(Box::new(CpalOutputStream { sink, device_info }))
    }
}

struct CpalOutputStream {
    sink: MixerDeviceSink,
    device_info: OutputDeviceInfo,
}

impl AudioOutputStream for CpalOutputStream {
    fn create_player(&self) -> OutputPlayer {
        OutputPlayer::new(Box::new(RodioPlayerSink {
            player: Player::connect_new(self.sink.mixer()),
        }))
    }

    fn device_info(&self) -> &OutputDeviceInfo {
        &self.device_info
    }

    fn is_device_still_available(&self) -> bool {
        is_output_device_available(&self.device_info.name)
    }

    #[cfg(test)]
    fn mixer(&self) -> Option<&rodio::mixer::Mixer> {
        Some(self.sink.mixer())
    }
}

struct RodioPlayerSink {
    player: Player,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn wrap_rodio_player(player: Player) -> OutputPlayer {
    OutputPlayer::new(Box::new(RodioPlayerSink { player }))
}

impl OutputPlayerSink for RodioPlayerSink {
    fn append_source(&self, source: Box<dyn Source<Item = f32> + Send>) {
        self.player.append(source);
    }

    fn play(&self) {
        self.player.play();
    }

    fn pause(&self) {
        self.player.pause();
    }

    fn stop(&self) {
        self.player.stop();
    }

    fn clear(&self) {
        self.player.clear();
    }

    fn set_volume(&self, level: f32) {
        self.player.set_volume(level);
    }

    fn len(&self) -> usize {
        self.player.len()
    }

    fn empty(&self) -> bool {
        self.player.empty()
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
        tracing::error!(
            error = %crate::logging::redact_sensitive_text(&audio_err.to_string()),
            "asynchronous audio output stream error"
        );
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

pub(crate) fn available_output_backends() -> Vec<OutputBackend> {
    let mut backends = vec![OutputBackend::Auto];
    for host_id in rodio::cpal::available_hosts() {
        #[allow(unreachable_patterns)]
        let mapped = match host_id {
            #[cfg(target_os = "windows")]
            rodio::cpal::HostId::Wasapi => Some(OutputBackend::Wasapi),
            #[cfg(target_os = "linux")]
            rodio::cpal::HostId::Alsa => Some(OutputBackend::Alsa),
            #[cfg(target_os = "linux")]
            rodio::cpal::HostId::Jack => Some(OutputBackend::Jack),
            _ => None,
        };
        if let Some(b) = mapped
            && !backends.contains(&b)
        {
            backends.push(b);
        }
    }
    backends
}

fn resolve_cpal_host(backend: OutputBackend) -> Result<rodio::cpal::Host, AudioError> {
    let target_id = match backend {
        OutputBackend::Auto => return Ok(rodio::cpal::default_host()),
        #[cfg(target_os = "windows")]
        OutputBackend::Wasapi => rodio::cpal::HostId::Wasapi,
        #[cfg(target_os = "linux")]
        OutputBackend::Alsa => rodio::cpal::HostId::Alsa,
        #[cfg(target_os = "linux")]
        OutputBackend::Jack => rodio::cpal::HostId::Jack,
        #[allow(unreachable_patterns)]
        _ => {
            return Err(AudioError::Backend(format!(
                "output backend {backend} is not supported on this platform"
            )));
        }
    };
    if !rodio::cpal::available_hosts().contains(&target_id) {
        return Err(AudioError::Backend(format!(
            "output backend {backend} is not available on this platform"
        )));
    }
    rodio::cpal::host_from_id(target_id).map_err(|err| {
        AudioError::Backend(format!("failed to initialize {backend} backend: {err}"))
    })
}

fn detect_backend_label(host_id: rodio::cpal::HostId, device_name: &str) -> String {
    #[allow(unreachable_patterns)]
    match host_id {
        #[cfg(target_os = "windows")]
        rodio::cpal::HostId::Wasapi => "WASAPI".to_string(),
        #[cfg(target_os = "linux")]
        rodio::cpal::HostId::Alsa => {
            if device_name.to_ascii_lowercase().contains("pipewire") {
                "PipeWire (via ALSA)".to_string()
            } else {
                "ALSA".to_string()
            }
        }
        #[cfg(target_os = "linux")]
        rodio::cpal::HostId::Jack => "JACK".to_string(),
        other => {
            let _ = device_name;
            format!("{other:?}")
        }
    }
}

fn try_open_rate_matched_sink(
    device: &rodio::cpal::Device,
    target_sample_rate: Option<u32>,
    target_channels: Option<u16>,
    error_sink: Option<Arc<Mutex<Option<AudioError>>>>,
) -> Result<MixerDeviceSink, String> {
    let Some(rate) = target_sample_rate.filter(|&r| r > 0) else {
        return Err("no target source sample rate provided for exclusive/rate-matched open; using shared output".to_string());
    };
    let ranges = device
        .supported_output_configs()
        .map_err(|err| format!("failed to query supported configs ({err}); using shared output"))?;

    let mut best: Option<rodio::cpal::SupportedStreamConfig> = None;
    for range in ranges {
        if range.min_sample_rate() <= rate && rate <= range.max_sample_rate() {
            let ch_match = target_channels.is_none_or(|ch| range.channels() == ch);
            let candidate = range.with_sample_rate(rate);
            if ch_match {
                best = Some(candidate);
                break;
            } else if best.is_none() {
                best = Some(candidate);
            }
        }
    }

    let Some(chosen) = best else {
        return Err(format!(
            "device does not advertise native {rate} Hz support; falling back to shared output"
        ));
    };

    let builder = DeviceSinkBuilder::from_device(device.clone())
        .map_err(|err| format!("failed to build device sink ({err}); using shared output"))?
        .with_supported_config(&chosen);
    let opened = match error_sink {
        Some(sink) => builder
            .with_error_callback(make_cpal_error_callback(sink))
            .open_stream(),
        None => builder.open_stream(),
    };
    opened.map_err(|err| {
        format!("exclusive/rate-matched stream open failed ({err}); falling back to shared output")
    })
}

fn find_output_device_by_name_on_host(
    host: &rodio::cpal::Host,
    target_name: &str,
) -> Result<rodio::cpal::Device, AudioError> {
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

pub(crate) fn detect_default_output_device() -> Result<String, AudioError> {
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
    use super::super::{
        AudioOutput, OutputBackend, OutputDeviceInfo, OutputMode, available_output_backends,
        enumerate_output_devices, is_output_device_available, query_device_capabilities,
    };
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
            backend: "WASAPI".to_string(),
            mode: OutputMode::Shared,
            bit_perfect_verified: false,
            fallback_reason: None,
        };
        assert_eq!(
            info.to_string(),
            "Speakers (Realtek Audio) (48000 Hz, 2 ch, F32, WASAPI / Shared)"
        );
        assert!(info.is_resampling(96_000));
        assert!(!info.is_resampling(48_000));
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
            Err(AudioError::NoOutputDevice) | Err(AudioError::Backend(_)) => {}
            Err(other) => panic!("unexpected audio output initialization error: {other}"),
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
        assert!(available_output_backends().contains(&OutputBackend::Auto));
        if let Ok(cpal_caps) = CpalAudioOutputBackend.query_capabilities(None, OutputBackend::Auto)
        {
            assert!(!cpal_caps.hardware_exclusive_verified);
        }
        if let Ok(caps) = query_device_capabilities(None, OutputBackend::Auto) {
            assert!(!caps.device_name.is_empty());
            assert!(!caps.supported_sample_rates_hz.is_empty());
            assert!(!caps.supported_formats.is_empty());
        }
    }

    #[test]
    fn validates_platform_audio_backend_selection_and_unsupported_errors() {
        let supported = available_output_backends();
        assert!(OutputBackend::Auto.is_supported_on_current_platform());

        #[cfg(target_os = "windows")]
        {
            assert!(supported.contains(&OutputBackend::Wasapi));
            assert!(OutputBackend::Wasapi.is_supported_on_current_platform());
            assert!(!OutputBackend::Alsa.is_supported_on_current_platform());
            assert!(!OutputBackend::Jack.is_supported_on_current_platform());

            for unsupported in [OutputBackend::Alsa, OutputBackend::Jack] {
                assert!(matches!(
                    AudioOutput::open_configured(
                        None,
                        unsupported,
                        OutputMode::Shared,
                        None,
                        None,
                        None
                    ),
                    Err(AudioError::Backend(_))
                ));
                assert!(matches!(
                    query_device_capabilities(None, unsupported),
                    Err(AudioError::Backend(_))
                ));
            }

            match AudioOutput::open_configured(
                None,
                OutputBackend::Wasapi,
                OutputMode::Shared,
                None,
                None,
                None,
            ) {
                Ok(out) => assert_eq!(out.device_info().backend, "WASAPI"),
                Err(AudioError::NoOutputDevice) | Err(AudioError::Backend(_)) => {}
                Err(other) => panic!("unexpected WASAPI error: {other}"),
            }
        }

        #[cfg(target_os = "linux")]
        {
            assert!(!OutputBackend::Wasapi.is_supported_on_current_platform());
            assert!(matches!(
                AudioOutput::open_configured(
                    None,
                    OutputBackend::Wasapi,
                    OutputMode::Shared,
                    None,
                    None,
                    None
                ),
                Err(AudioError::Backend(_))
            ));
            if supported.contains(&OutputBackend::Alsa) {
                match AudioOutput::open_configured(
                    None,
                    OutputBackend::Alsa,
                    OutputMode::Shared,
                    None,
                    None,
                    None,
                ) {
                    Ok(out) => assert!(out.device_info().backend.contains("ALSA")),
                    Err(AudioError::NoOutputDevice) | Err(AudioError::Backend(_)) => {}
                    Err(other) => panic!("unexpected ALSA error: {other}"),
                }
            }
        }
    }
}
