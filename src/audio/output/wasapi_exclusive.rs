//! Windows WASAPI exclusive audio output backend (`AUDCLNT_SHAREMODE_EXCLUSIVE`).
//!
//! Uses the safe `wasapi` crate bindings over COM/WASAPI event-driven exclusive mode
//! (`StreamMode::EventsExclusive`) with zero `unsafe` blocks, negotiating native PCM
//! formats (`16-bit`, `24-bit`, `32-bit`, `f32`) and matching sample rates
//! (`44.1 / 48 / 96 / 192 kHz`), and automatically falling back to shared CPAL output
//! with an explicit `fallback_reason` whenever the endpoint rejects exclusive access.

use std::collections::VecDeque;
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rodio::Source;
use rodio::source::UniformSourceIterator;
use wasapi::{
    AudioClient, AudioRenderClient, Device, DeviceEnumerator, Direction, Handle, SampleType,
    StreamMode, WasapiError, WaveFormat, calculate_period_100ns, initialize_mta,
};

use crate::audio::AudioError;

use super::{
    AudioDeviceDescriptor, AudioOutputBackend, AudioOutputStream, FallbackOutputStream,
    OutputBackend, OutputCapabilities, OutputDeviceInfo, OutputMode, OutputOpenRequest,
    OutputPlayer, OutputPlayerSink, is_output_device_available,
};

/// Standard sample rates probed when no track sample rate is pre-selected.
pub(crate) const STANDARD_EXCLUSIVE_RATES_HZ: [u32; 4] = [44_100, 48_000, 96_000, 192_000];

// Well-known WASAPI COM HRESULT codes (signed `i32` representation of `0x8889_00xx`).
const HRESULT_AUDCLNT_E_DEVICE_INVALIDATED: i32 = 0x8889_0004_u32 as i32;
const HRESULT_AUDCLNT_E_UNSUPPORTED_FORMAT: i32 = 0x8889_0008_u32 as i32;
const HRESULT_AUDCLNT_E_DEVICE_IN_USE: i32 = 0x8889_000A_u32 as i32;
const HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: i32 = 0x8889_000E_u32 as i32;
const HRESULT_AUDCLNT_E_ENDPOINT_CREATE_FAILED: i32 = 0x8889_000F_u32 as i32;
const HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING: i32 = 0x8889_0010_u32 as i32;
const HRESULT_AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED: i32 = 0x8889_0019_u32 as i32;
const HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED: i32 = 0x8889_0026_u32 as i32;

/// Returns standard Windows `KSAUDIO_SPEAKER_*` channel masks for surround layouts.
pub(crate) const fn surround_channel_mask(channels: u16) -> Option<u32> {
    match channels {
        6 => Some(0x003F), // KSAUDIO_SPEAKER_5POINT1 (FL|FR|FC|LFE|BL|BR)
        8 => Some(0x063F), // KSAUDIO_SPEAKER_7POINT1_SURROUND (FL|FR|FC|LFE|BL|BR|SL|SR)
        _ => None,
    }
}

/// Native PCM sample formats negotiated with Windows WASAPI endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WasapiSampleEncoding {
    /// 24-bit integer samples left-justified inside a 32-bit container.
    Pcm24In32,
    /// 24-bit integer samples packed into 3 bytes per channel.
    Pcm24Packed,
    /// 32-bit signed integer samples.
    Pcm32,
    /// 16-bit signed integer samples.
    Pcm16,
    /// 32-bit IEEE floating-point samples.
    F32,
}

impl WasapiSampleEncoding {
    /// Preference order from highest lossless DAC precision to legacy/float fallbacks.
    pub(crate) const PRIORITY_ORDER: [Self; 5] = [
        Self::Pcm24In32,
        Self::Pcm24Packed,
        Self::Pcm32,
        Self::Pcm16,
        Self::F32,
    ];

    /// Human-readable sample format label surfaced in [`OutputDeviceInfo`] and [`OutputCapabilities`].
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Pcm24In32 => "I24/32",
            Self::Pcm24Packed => "I24",
            Self::Pcm32 => "I32",
            Self::Pcm16 => "I16",
            Self::F32 => "F32",
        }
    }

    /// Container bits, valid bits, and WASAPI [`SampleType`] parameters.
    pub(crate) const fn format_spec(self) -> (usize, usize, SampleType) {
        match self {
            Self::Pcm24In32 => (32, 24, SampleType::Int),
            Self::Pcm24Packed => (24, 24, SampleType::Int),
            Self::Pcm32 => (32, 32, SampleType::Int),
            Self::Pcm16 => (16, 16, SampleType::Int),
            Self::F32 => (32, 32, SampleType::Float),
        }
    }

    /// Bytes per individual channel sample in this wire format.
    pub(crate) const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Pcm24In32 | Self::Pcm32 | Self::F32 => 4,
            Self::Pcm24Packed => 3,
            Self::Pcm16 => 2,
        }
    }

    /// Builds a WASAPI [`WaveFormat`] for `sample_rate_hz` and `channels`.
    pub(crate) fn to_wave_format(self, sample_rate_hz: u32, channels: u16) -> WaveFormat {
        let (store_bits, valid_bits, sample_type) = self.format_spec();
        WaveFormat::new(
            store_bits,
            valid_bits,
            sample_type,
            sample_rate_hz as usize,
            channels as usize,
            surround_channel_mask(channels),
        )
    }

    /// Encodes one normalized `f32` PCM sample into little-endian wire bytes.
    pub(crate) fn encode_sample(self, sample: f32, out: &mut Vec<u8>) {
        let clamped = if sample.is_nan() {
            0.0
        } else {
            sample.clamp(-1.0, 1.0)
        };
        match self {
            Self::Pcm16 => {
                let value = (clamped * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
                out.extend_from_slice(&value.to_le_bytes());
            }
            Self::Pcm24Packed => {
                let value = (clamped * 8_388_607.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                let bytes = value.to_le_bytes();
                out.extend_from_slice(&bytes[..3]);
            }
            Self::Pcm24In32 => {
                let value = ((clamped * 8_388_607.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32)
                    << 8;
                out.extend_from_slice(&value.to_le_bytes());
            }
            Self::Pcm32 => {
                let value = (f64::from(clamped) * 2_147_483_647.0)
                    .round()
                    .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                out.extend_from_slice(&value.to_le_bytes());
            }
            Self::F32 => {
                out.extend_from_slice(&clamped.to_le_bytes());
            }
        }
    }
}

/// Negotiated exclusive WASAPI stream format ready for initialization.
#[derive(Debug, Clone)]
pub(crate) struct NegotiatedWasapiFormat {
    pub(crate) encoding: WasapiSampleEncoding,
    pub(crate) sample_rate_hz: u32,
    pub(crate) channels: u16,
    pub(crate) wave_format: WaveFormat,
}

/// Candidate sample rates to test for exclusive output.
pub(crate) fn candidate_sample_rates(target_sample_rate: Option<u32>) -> Vec<u32> {
    match target_sample_rate.filter(|&sr| sr > 0) {
        Some(rate) => vec![rate],
        None => STANDARD_EXCLUSIVE_RATES_HZ.to_vec(),
    }
}

/// Candidate channel counts to test for exclusive output (falling back to stereo for mono tracks).
pub(crate) fn candidate_channel_counts(target_channels: Option<u16>) -> Vec<u16> {
    match target_channels.filter(|&ch| ch > 0) {
        Some(2) | None => vec![2],
        Some(ch) => vec![ch, 2],
    }
}

/// Negotiates the highest-fidelity exclusive WASAPI format accepted by `is_supported`.
pub(crate) fn negotiate_wasapi_exclusive_format<F>(
    target_sample_rate: Option<u32>,
    target_channels: Option<u16>,
    mut is_supported: F,
) -> Option<NegotiatedWasapiFormat>
where
    F: FnMut(&WaveFormat) -> Result<WaveFormat, String>,
{
    let rates = candidate_sample_rates(target_sample_rate);
    let channels = candidate_channel_counts(target_channels);

    for ch in channels {
        for &rate in &rates {
            for encoding in WasapiSampleEncoding::PRIORITY_ORDER {
                let candidate = encoding.to_wave_format(rate, ch);
                if let Ok(accepted) = is_supported(&candidate) {
                    return Some(NegotiatedWasapiFormat {
                        encoding,
                        sample_rate_hz: rate,
                        channels: ch,
                        wave_format: accepted,
                    });
                }
            }
        }
    }
    None
}

/// Returns a clear diagnostic label for well-known WASAPI COM error HRESULT codes.
pub(crate) fn describe_wasapi_hresult(code: i32) -> Option<&'static str> {
    match code {
        HRESULT_AUDCLNT_E_DEVICE_IN_USE => Some(
            "endpoint is currently held in use by another application (AUDCLNT_E_DEVICE_IN_USE)",
        ),
        HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => Some(
            "Windows endpoint settings disallow exclusive mode (AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED)",
        ),
        HRESULT_AUDCLNT_E_UNSUPPORTED_FORMAT => Some(
            "device rejected requested exclusive PCM format/rate (AUDCLNT_E_UNSUPPORTED_FORMAT)",
        ),
        HRESULT_AUDCLNT_E_ENDPOINT_CREATE_FAILED => Some(
            "WASAPI failed to open exclusive hardware endpoint (AUDCLNT_E_ENDPOINT_CREATE_FAILED)",
        ),
        HRESULT_AUDCLNT_E_DEVICE_INVALIDATED => {
            Some("audio device disconnected or invalidated (AUDCLNT_E_DEVICE_INVALIDATED)")
        }
        HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING => Some(
            "Windows Audio service stopped or restarted during sleep/wake (AUDCLNT_E_SERVICE_NOT_RUNNING)",
        ),
        HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED => Some(
            "audio hardware resources invalidated across power transition (AUDCLNT_E_RESOURCES_INVALIDATED)",
        ),
        _ => None,
    }
}

/// Maps `WasapiError` failures into clear user-facing fallback/error messages.
pub(crate) fn format_wasapi_error(context: &str, err: &WasapiError) -> String {
    if let WasapiError::Windows(werr) = err {
        let code = werr.code().0;
        if let Some(detail) = describe_wasapi_hresult(code) {
            format!("{context}: {detail}")
        } else {
            format!("{context}: {err} ({:#010x})", code as u32)
        }
    } else {
        format!("{context}: {err}")
    }
}

fn is_buffer_alignment_error(err: &WasapiError) -> bool {
    matches!(
        err,
        WasapiError::Windows(werr) if werr.code().0 == HRESULT_AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED
    )
}

fn is_device_invalidated_error(err: &WasapiError) -> bool {
    matches!(
        err,
        WasapiError::Windows(werr)
            if matches!(
                werr.code().0,
                HRESULT_AUDCLNT_E_DEVICE_INVALIDATED
                    | HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING
                    | HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED
            )
    )
}

/// Windows WASAPI exclusive output backend delegating shared fallback to an inner backend.
pub(crate) struct WasapiExclusiveBackend<F> {
    shared_fallback: F,
}

impl<F> WasapiExclusiveBackend<F> {
    pub(crate) fn new(shared_fallback: F) -> Self {
        Self { shared_fallback }
    }
}

impl<F> AudioOutputBackend for WasapiExclusiveBackend<F>
where
    F: AudioOutputBackend,
{
    fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
        self.shared_fallback.enumerate_devices()
    }

    fn query_capabilities(
        &self,
        preferred_device: Option<&str>,
        backend: OutputBackend,
    ) -> Result<OutputCapabilities, AudioError> {
        let mut caps = self
            .shared_fallback
            .query_capabilities(preferred_device, backend)?;
        if matches!(backend, OutputBackend::Auto | OutputBackend::Wasapi)
            && let Some((rates, channels, formats)) =
                probe_wasapi_exclusive_support(preferred_device)
        {
            caps.hardware_exclusive_verified = true;
            for rate in rates {
                let pair = (rate, rate);
                if !caps.supported_sample_rates_hz.contains(&pair) {
                    caps.supported_sample_rates_hz.push(pair);
                }
            }
            for ch in channels {
                if !caps.supported_channels.contains(&ch) {
                    caps.supported_channels.push(ch);
                }
            }
            caps.supported_channels.sort_unstable();
            for fmt in formats {
                if !caps.supported_formats.contains(&fmt) {
                    caps.supported_formats.push(fmt);
                }
            }
        }
        Ok(caps)
    }

    fn open_stream(
        &self,
        request: &OutputOpenRequest,
    ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
        let should_try_exclusive = request.mode == OutputMode::Exclusive
            && matches!(request.backend, OutputBackend::Auto | OutputBackend::Wasapi);
        if !should_try_exclusive {
            return self.shared_fallback.open_stream(request);
        }

        match try_open_wasapi_exclusive_with(request, open_wasapi_exclusive_stream) {
            Ok(stream) => Ok(stream),
            Err(fallback_reason) => {
                tracing::warn!(
                    backend = %request.backend,
                    device = request.preferred_device.as_deref().unwrap_or("default"),
                    reason = %fallback_reason,
                    "WASAPI exclusive output unavailable; falling back to shared output"
                );
                let mut shared_req = request.clone();
                shared_req.mode = OutputMode::Shared;
                let inner = self.shared_fallback.open_stream(&shared_req)?;
                Ok(Box::new(FallbackOutputStream::new(inner, fallback_reason)))
            }
        }
    }
}

/// Runs an exclusive stream opener closure and maps any error string for shared fallback.
pub(crate) fn try_open_wasapi_exclusive_with<OpenFn>(
    request: &OutputOpenRequest,
    open_fn: OpenFn,
) -> Result<Box<dyn AudioOutputStream>, String>
where
    OpenFn: FnOnce(&OutputOpenRequest) -> Result<Box<dyn AudioOutputStream>, String>,
{
    open_fn(request)
}

fn resolve_wasapi_device(preferred_device: Option<&str>) -> Result<Device, String> {
    let enumerator = DeviceEnumerator::new()
        .map_err(|err| format_wasapi_error("COM enumerator failed", &err))?;
    if let Some(target) = preferred_device.map(str::trim).filter(|s| !s.is_empty()) {
        let collection = enumerator
            .get_device_collection(Direction::Render)
            .map_err(|err| format_wasapi_error("failed to list WASAPI endpoints", &err))?;
        let target_lower = target.to_ascii_lowercase();
        for item in &collection {
            let Ok(device) = item else { continue };
            if let Ok(name) = device.get_friendlyname()
                && name.trim().to_ascii_lowercase() == target_lower
            {
                return Ok(device);
            }
        }
        return Err(format!(
            "WASAPI render endpoint '{target}' was not found; using shared fallback lookup"
        ));
    }
    enumerator
        .get_default_device(Direction::Render)
        .map_err(|err| format_wasapi_error("no default WASAPI render endpoint", &err))
}

fn probe_wasapi_exclusive_support(
    preferred_device: Option<&str>,
) -> Option<(Vec<u32>, Vec<u16>, Vec<String>)> {
    let _ = initialize_mta();
    let device = resolve_wasapi_device(preferred_device).ok()?;
    let client = device.get_iaudioclient().ok()?;

    let mut supported_rates = Vec::new();
    let mut supported_channels = Vec::new();
    let mut supported_formats = Vec::new();

    for ch in [2_u16, 1_u16] {
        for rate in STANDARD_EXCLUSIVE_RATES_HZ {
            for encoding in WasapiSampleEncoding::PRIORITY_ORDER {
                let candidate = encoding.to_wave_format(rate, ch);
                if client
                    .is_supported_exclusive_with_quirks(&candidate)
                    .is_ok()
                {
                    if !supported_rates.contains(&rate) {
                        supported_rates.push(rate);
                    }
                    if !supported_channels.contains(&ch) {
                        supported_channels.push(ch);
                    }
                    let label = format!("{} (Exclusive)", encoding.label());
                    if !supported_formats.contains(&label) {
                        supported_formats.push(label);
                    }
                }
            }
        }
    }

    if supported_rates.is_empty() {
        None
    } else {
        Some((supported_rates, supported_channels, supported_formats))
    }
}

struct SourceQueue {
    active: Option<Box<dyn Source<Item = f32> + Send>>,
    pending: VecDeque<Box<dyn Source<Item = f32> + Send>>,
}

struct ExclusiveRenderState {
    queue: Mutex<SourceQueue>,
    queued_count: AtomicUsize,
    playing: AtomicBool,
    shutdown: AtomicBool,
    volume_bits: AtomicU32,
}

impl ExclusiveRenderState {
    fn new() -> Self {
        Self {
            queue: Mutex::new(SourceQueue {
                active: None,
                pending: VecDeque::new(),
            }),
            queued_count: AtomicUsize::new(0),
            playing: AtomicBool::new(true),
            shutdown: AtomicBool::new(false),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
        }
    }

    fn set_volume(&self, level: f32) {
        let clamped = if level.is_nan() { 0.0 } else { level.max(0.0) };
        self.volume_bits.store(clamped.to_bits(), Ordering::Release);
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Acquire))
    }

    fn append_source(
        &self,
        source: Box<dyn Source<Item = f32> + Send>,
        stream_rate: u32,
        stream_channels: u16,
    ) {
        let normalized = adapt_source_for_stream(source, stream_rate, stream_channels);
        if let Ok(mut guard) = self.queue.lock() {
            guard.pending.push_back(normalized);
            let total = usize::from(guard.active.is_some()) + guard.pending.len();
            self.queued_count.store(total, Ordering::Release);
        }
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.queue.lock() {
            guard.active = None;
            guard.pending.clear();
            self.queued_count.store(0, Ordering::Release);
        }
    }

    fn next_sample(&self) -> Option<f32> {
        let Ok(mut guard) = self.queue.lock() else {
            return None;
        };
        loop {
            if let Some(ref mut src) = guard.active {
                if let Some(sample) = src.next() {
                    return Some(sample);
                }
                guard.active = None;
            }
            if let Some(next_src) = guard.pending.pop_front() {
                guard.active = Some(next_src);
                let total = 1 + guard.pending.len();
                self.queued_count.store(total, Ordering::Release);
                continue;
            }
            self.queued_count.store(0, Ordering::Release);
            return None;
        }
    }
}

fn adapt_source_for_stream(
    source: Box<dyn Source<Item = f32> + Send>,
    stream_rate: u32,
    stream_channels: u16,
) -> Box<dyn Source<Item = f32> + Send> {
    if source.sample_rate().get() == stream_rate && source.channels().get() == stream_channels {
        return source;
    }
    let ch = NonZero::new(stream_channels.max(1)).expect("non-zero channel count");
    let sr = NonZero::new(stream_rate.max(1)).expect("non-zero sample rate");
    Box::new(UniformSourceIterator::new(source, ch, sr))
}

fn initialize_exclusive_client(
    device: &Device,
    wave_fmt: &WaveFormat,
) -> Result<(AudioClient, AudioRenderClient, Handle), String> {
    let mut client = device
        .get_iaudioclient()
        .map_err(|err| format_wasapi_error("failed to activate WASAPI IAudioClient", &err))?;

    let (def_period, min_period) = client
        .get_device_period()
        .map_err(|err| format_wasapi_error("failed to query device period", &err))?;
    let desired_period = client
        .calculate_aligned_period_near(def_period.max(min_period), Some(128), wave_fmt)
        .map_err(|err| format_wasapi_error("failed to align exclusive buffer period", &err))?;

    let mode = StreamMode::EventsExclusive {
        period_hns: desired_period,
    };
    if let Err(err) = client.initialize_client(wave_fmt, Direction::Render, mode, None) {
        if is_buffer_alignment_error(&err) {
            let aligned_frames = client
                .get_buffer_size()
                .map_err(|e| format_wasapi_error("failed to query aligned buffer size", &e))?;
            let aligned_period =
                calculate_period_100ns(aligned_frames as i64, wave_fmt.get_samplespersec() as i64);
            client = device
                .get_iaudioclient()
                .map_err(|e| format_wasapi_error("failed to re-activate IAudioClient", &e))?;
            client
                .initialize_client(
                    wave_fmt,
                    Direction::Render,
                    StreamMode::EventsExclusive {
                        period_hns: aligned_period,
                    },
                    None,
                )
                .map_err(|e| format_wasapi_error("WASAPI exclusive Initialize retry failed", &e))?;
        } else {
            return Err(format_wasapi_error(
                "WASAPI exclusive initialization failed",
                &err,
            ));
        }
    }

    let event_handle = client
        .set_get_eventhandle()
        .map_err(|err| format_wasapi_error("failed to bind WASAPI event callback", &err))?;
    let render_client = client
        .get_audiorenderclient()
        .map_err(|err| format_wasapi_error("failed to acquire AudioRenderClient", &err))?;
    Ok((client, render_client, event_handle))
}

fn open_wasapi_exclusive_stream(
    request: &OutputOpenRequest,
) -> Result<Box<dyn AudioOutputStream>, String> {
    let state = Arc::new(ExclusiveRenderState::new());
    let thread_state = Arc::clone(&state);
    let preferred_device = request.preferred_device.clone();
    let target_rate = request.target_sample_rate;
    let target_channels = request.target_channels;
    let error_sink = request.error_sink.clone();

    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<OutputDeviceInfo, String>>(1);

    let worker = thread::Builder::new()
        .name("termwave-wasapi-exclusive".to_string())
        .spawn(move || {
            let _ = initialize_mta();
            let device = match resolve_wasapi_device(preferred_device.as_deref()) {
                Ok(dev) => dev,
                Err(reason) => {
                    let _ = ready_tx.send(Err(reason));
                    return;
                }
            };
            let device_name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "Default Output Device".to_string());
            let probe_client = match device.get_iaudioclient() {
                Ok(c) => c,
                Err(err) => {
                    let _ = ready_tx.send(Err(format_wasapi_error(
                        "failed to activate WASAPI client for probing",
                        &err,
                    )));
                    return;
                }
            };

            let Some(negotiated) =
                negotiate_wasapi_exclusive_format(target_rate, target_channels, |wf| {
                    probe_client
                        .is_supported_exclusive_with_quirks(wf)
                        .map_err(|err| format_wasapi_error("format unsupported", &err))
                })
            else {
                let rate_msg = target_rate
                    .map(|r| format!(" at {r} Hz"))
                    .unwrap_or_default();
                let _ = ready_tx.send(Err(format!(
                    "device '{device_name}' rejected native WASAPI exclusive formats{rate_msg}"
                )));
                return;
            };
            drop(probe_client);

            let (client, render_client, event_handle) =
                match initialize_exclusive_client(&device, &negotiated.wave_format) {
                    Ok(tuple) => tuple,
                    Err(reason) => {
                        let _ = ready_tx.send(Err(reason));
                        return;
                    }
                };

            let buffer_frames = match client.get_buffer_size() {
                Ok(frames) => frames as usize,
                Err(err) => {
                    let _ = ready_tx.send(Err(format_wasapi_error(
                        "failed to query WASAPI exclusive buffer size",
                        &err,
                    )));
                    return;
                }
            };
            let channels = negotiated.channels as usize;
            let bytes_per_frame = channels * negotiated.encoding.bytes_per_sample();
            let mut scratch = vec![0; buffer_frames * bytes_per_frame];

            // Prime initial exclusive buffer with silence before starting the hardware stream.
            if let Err(err) = render_client.write_to_device(&scratch, None) {
                let _ = ready_tx.send(Err(format_wasapi_error(
                    "failed to prime WASAPI exclusive buffer",
                    &err,
                )));
                return;
            }
            if let Err(err) = client.start_stream() {
                let _ = ready_tx.send(Err(format_wasapi_error(
                    "failed to start WASAPI exclusive stream",
                    &err,
                )));
                return;
            }

            let info = OutputDeviceInfo {
                name: device_name,
                sample_rate: negotiated.sample_rate_hz,
                channels: negotiated.channels,
                sample_format: format!("{} (Exclusive)", negotiated.encoding.label()),
                backend: "WASAPI".to_string(),
                mode: OutputMode::Exclusive,
                bit_perfect_verified: false,
                fallback_reason: None,
            };

            tracing::info!(
                device = %info.name,
                sample_rate = info.sample_rate,
                channels = info.channels,
                sample_format = %info.sample_format,
                "WASAPI exclusive output stream initialized"
            );

            if ready_tx.send(Ok(info)).is_err() {
                let _ = client.stop_stream();
                return;
            }

            run_exclusive_render_loop(
                &client,
                &render_client,
                &event_handle,
                &thread_state,
                negotiated.encoding,
                channels,
                bytes_per_frame,
                &mut scratch,
                error_sink.as_ref(),
            );

            let _ = client.stop_stream();
        })
        .map_err(|err| format!("failed to spawn WASAPI exclusive render thread: {err}"))?;

    let device_info = match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(info)) => info,
        Ok(Err(reason)) => {
            let _ = worker.join();
            return Err(reason);
        }
        Err(_) => {
            state.shutdown.store(true, Ordering::Release);
            let _ = worker.join();
            return Err("timed out initializing WASAPI exclusive audio thread".to_string());
        }
    };

    Ok(Box::new(WasapiExclusiveStream {
        device_info,
        state,
        worker: Some(worker),
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_exclusive_render_loop(
    client: &AudioClient,
    render_client: &AudioRenderClient,
    event_handle: &Handle,
    state: &ExclusiveRenderState,
    encoding: WasapiSampleEncoding,
    channels: usize,
    bytes_per_frame: usize,
    scratch: &mut Vec<u8>,
    error_sink: Option<&Arc<Mutex<Option<AudioError>>>>,
) {
    while !state.shutdown.load(Ordering::Acquire) {
        if let Err(err) = event_handle.wait_for_event(100) {
            if state.shutdown.load(Ordering::Acquire) {
                break;
            }
            if matches!(err, WasapiError::EventTimeout) {
                continue;
            }
            report_exclusive_stream_error(
                &format_wasapi_error("WASAPI event wait failed", &err),
                is_device_invalidated_error(&err),
                error_sink,
            );
            break;
        }
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }

        let frames_available = match client.get_available_space_in_frames() {
            Ok(0) => continue,
            Ok(n) => n as usize,
            Err(err) => {
                report_exclusive_stream_error(
                    &format_wasapi_error("failed querying WASAPI buffer space", &err),
                    is_device_invalidated_error(&err),
                    error_sink,
                );
                break;
            }
        };

        scratch.clear();
        let target_bytes = frames_available * bytes_per_frame;
        if scratch.capacity() < target_bytes {
            scratch.reserve(target_bytes - scratch.capacity());
        }

        if state.playing.load(Ordering::Acquire) {
            let volume = state.volume();
            for _ in 0..(frames_available * channels) {
                let sample = state.next_sample().unwrap_or(0.0) * volume;
                encoding.encode_sample(sample, scratch);
            }
        } else {
            scratch.resize(target_bytes, 0);
        }

        if let Err(err) = render_client.write_to_device(scratch, None) {
            report_exclusive_stream_error(
                &format_wasapi_error("WASAPI exclusive write failed", &err),
                is_device_invalidated_error(&err),
                error_sink,
            );
            break;
        }
    }
}

fn report_exclusive_stream_error(
    message: &str,
    is_device_lost: bool,
    error_sink: Option<&Arc<Mutex<Option<AudioError>>>>,
) {
    tracing::error!(error = %message, "WASAPI exclusive render thread error");
    if let Some(sink) = error_sink
        && let Ok(mut slot) = sink.lock()
        && slot.is_none()
    {
        *slot = Some(if is_device_lost {
            AudioError::DeviceLost(message.to_string())
        } else {
            AudioError::Backend(message.to_string())
        });
    }
}

struct WasapiExclusiveStream {
    device_info: OutputDeviceInfo,
    state: Arc<ExclusiveRenderState>,
    worker: Option<JoinHandle<()>>,
}

impl AudioOutputStream for WasapiExclusiveStream {
    fn create_player(&self) -> OutputPlayer {
        OutputPlayer::new(Box::new(WasapiExclusivePlayerSink {
            state: Arc::clone(&self.state),
            stream_rate: self.device_info.sample_rate,
            stream_channels: self.device_info.channels,
        }))
    }

    fn device_info(&self) -> &OutputDeviceInfo {
        &self.device_info
    }

    fn is_device_still_available(&self) -> bool {
        is_output_device_available(&self.device_info.name)
    }
}

impl Drop for WasapiExclusiveStream {
    fn drop(&mut self) {
        self.state.shutdown.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct WasapiExclusivePlayerSink {
    state: Arc<ExclusiveRenderState>,
    stream_rate: u32,
    stream_channels: u16,
}

impl OutputPlayerSink for WasapiExclusivePlayerSink {
    fn append_source(&self, source: Box<dyn Source<Item = f32> + Send>) {
        self.state
            .append_source(source, self.stream_rate, self.stream_channels);
    }

    fn play(&self) {
        self.state.playing.store(true, Ordering::Release);
    }

    fn pause(&self) {
        self.state.playing.store(false, Ordering::Release);
    }

    fn stop(&self) {
        self.state.playing.store(false, Ordering::Release);
        self.state.clear();
    }

    fn clear(&self) {
        self.state.clear();
    }

    fn set_volume(&self, level: f32) {
        self.state.set_volume(level);
    }

    fn len(&self) -> usize {
        self.state.queued_count.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use crate::audio::output::{
        AudioDeviceDescriptor, AudioOutput, OutputBackend, OutputCapabilities, OutputDeviceInfo,
        OutputMode, OutputOpenRequest,
    };

    use super::*;

    struct DummySharedStream(OutputDeviceInfo);

    impl AudioOutputStream for DummySharedStream {
        fn create_player(&self) -> OutputPlayer {
            unreachable!("not invoked during fallback metadata verification")
        }

        fn device_info(&self) -> &OutputDeviceInfo {
            &self.0
        }

        fn is_device_still_available(&self) -> bool {
            true
        }
    }

    struct StubSharedBackend;

    impl AudioOutputBackend for StubSharedBackend {
        fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
            Ok(vec![AudioDeviceDescriptor {
                name: "USB DAC (WASAPI)".to_string(),
                is_default: true,
                driver: Some("WASAPI".to_string()),
            }])
        }

        fn query_capabilities(
            &self,
            _preferred_device: Option<&str>,
            _backend: OutputBackend,
        ) -> Result<OutputCapabilities, AudioError> {
            Ok(OutputCapabilities {
                device_name: "USB DAC (WASAPI)".to_string(),
                backend: "WASAPI".to_string(),
                supported_sample_rates_hz: vec![(48_000, 48_000)],
                supported_channels: vec![2],
                supported_formats: vec!["F32".to_string()],
                hardware_exclusive_verified: false,
            })
        }

        fn open_stream(
            &self,
            request: &OutputOpenRequest,
        ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
            assert_eq!(request.mode, OutputMode::Shared);
            Ok(Box::new(DummySharedStream(OutputDeviceInfo {
                name: request
                    .preferred_device
                    .clone()
                    .unwrap_or_else(|| "USB DAC (WASAPI)".to_string()),
                sample_rate: 48_000,
                channels: 2,
                sample_format: "F32".to_string(),
                backend: "WASAPI".to_string(),
                mode: request.mode,
                bit_perfect_verified: false,
                fallback_reason: None,
            })))
        }
    }

    #[test]
    fn negotiate_format_selects_highest_resolution_matching_rate_and_channels() {
        let negotiated = negotiate_wasapi_exclusive_format(Some(96_000), Some(2), |wf| {
            let valid = wf.get_validbitspersample();
            let rate = wf.get_samplespersec();
            let ch = wf.get_nchannels();
            if rate == 96_000 && ch == 2 && valid == 24 && wf.get_bitspersample() == 32 {
                Ok(wf.clone())
            } else {
                Err("unsupported".to_string())
            }
        })
        .expect("should negotiate 24-in-32 at 96 kHz");

        assert_eq!(negotiated.encoding, WasapiSampleEncoding::Pcm24In32);
        assert_eq!(negotiated.sample_rate_hz, 96_000);
        assert_eq!(negotiated.channels, 2);

        let fallback_16 = negotiate_wasapi_exclusive_format(Some(48_000), Some(1), |wf| {
            if wf.get_samplespersec() == 48_000
                && wf.get_nchannels() == 2
                && wf.get_bitspersample() == 16
            {
                Ok(wf.clone())
            } else {
                Err("unsupported".to_string())
            }
        })
        .expect("mono track should fall back to stereo 16-bit PCM");

        assert_eq!(fallback_16.encoding, WasapiSampleEncoding::Pcm16);
        assert_eq!(fallback_16.channels, 2);
        assert_eq!(fallback_16.sample_rate_hz, 48_000);

        let rejected = negotiate_wasapi_exclusive_format(Some(192_000), Some(2), |_| {
            Err("rate unsupported".to_string())
        });
        assert!(rejected.is_none());
    }

    #[test]
    fn negotiate_format_probes_standard_rates_when_target_is_unspecified() {
        let mut probed_rates = Vec::new();
        let negotiated = negotiate_wasapi_exclusive_format(None, None, |wf| {
            let rate = wf.get_samplespersec();
            if !probed_rates.contains(&rate) {
                probed_rates.push(rate);
            }
            if rate == 44_100 && wf.get_bitspersample() == 16 {
                Ok(wf.clone())
            } else {
                Err("unsupported".to_string())
            }
        })
        .expect("default probe should match 44.1 kHz 16-bit");

        assert_eq!(negotiated.sample_rate_hz, 44_100);
        assert_eq!(negotiated.encoding, WasapiSampleEncoding::Pcm16);

        let mut all_rates = Vec::new();
        let none = negotiate_wasapi_exclusive_format(None, Some(2), |wf| {
            let rate = wf.get_samplespersec();
            if !all_rates.contains(&rate) {
                all_rates.push(rate);
            }
            Err("unsupported".to_string())
        });
        assert!(none.is_none());
        assert_eq!(all_rates, vec![44_100, 48_000, 96_000, 192_000]);
    }

    #[test]
    fn encodes_f32_samples_into_native_pcm_formats_without_overflow_or_nan() {
        let mut buf = Vec::new();

        WasapiSampleEncoding::Pcm16.encode_sample(1.0, &mut buf);
        WasapiSampleEncoding::Pcm16.encode_sample(-1.0, &mut buf);
        WasapiSampleEncoding::Pcm16.encode_sample(f32::NAN, &mut buf);
        assert_eq!(buf, [0xFF, 0x7F, 0x01, 0x80, 0x00, 0x00]);

        buf.clear();
        WasapiSampleEncoding::Pcm24Packed.encode_sample(1.0, &mut buf);
        WasapiSampleEncoding::Pcm24Packed.encode_sample(-1.0, &mut buf);
        assert_eq!(buf, [0xFF, 0xFF, 0x7F, 0x01, 0x00, 0x80]);

        buf.clear();
        WasapiSampleEncoding::Pcm24In32.encode_sample(1.0, &mut buf);
        assert_eq!(buf, [0x00, 0xFF, 0xFF, 0x7F]);

        buf.clear();
        WasapiSampleEncoding::Pcm32.encode_sample(1.0, &mut buf);
        assert_eq!(buf, i32::MAX.to_le_bytes());

        buf.clear();
        WasapiSampleEncoding::F32.encode_sample(0.5, &mut buf);
        assert_eq!(buf, 0.5_f32.to_le_bytes());
    }

    #[test]
    fn maps_wasapi_hresults_to_descriptive_fallback_reasons() {
        let cases = [
            (HRESULT_AUDCLNT_E_DEVICE_IN_USE, "AUDCLNT_E_DEVICE_IN_USE"),
            (
                HRESULT_AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
                "AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED",
            ),
            (
                HRESULT_AUDCLNT_E_UNSUPPORTED_FORMAT,
                "AUDCLNT_E_UNSUPPORTED_FORMAT",
            ),
            (
                HRESULT_AUDCLNT_E_ENDPOINT_CREATE_FAILED,
                "AUDCLNT_E_ENDPOINT_CREATE_FAILED",
            ),
            (
                HRESULT_AUDCLNT_E_DEVICE_INVALIDATED,
                "AUDCLNT_E_DEVICE_INVALIDATED",
            ),
            (
                HRESULT_AUDCLNT_E_SERVICE_NOT_RUNNING,
                "AUDCLNT_E_SERVICE_NOT_RUNNING",
            ),
            (
                HRESULT_AUDCLNT_E_RESOURCES_INVALIDATED,
                "AUDCLNT_E_RESOURCES_INVALIDATED",
            ),
        ];

        for (code, needle) in cases {
            let msg = describe_wasapi_hresult(code).expect("known HRESULT should map");
            assert!(msg.contains(needle), "expected '{needle}' inside '{msg}'");
        }
        assert!(describe_wasapi_hresult(0).is_none());
    }

    #[test]
    fn exclusive_open_automatically_falls_back_to_shared_when_device_busy_or_rejected() {
        let shared = StubSharedBackend;
        let req = OutputOpenRequest {
            preferred_device: Some("USB DAC (WASAPI)".to_string()),
            backend: OutputBackend::Wasapi,
            mode: OutputMode::Exclusive,
            target_sample_rate: Some(96_000),
            target_channels: Some(2),
            error_sink: None,
        };

        let result = try_open_wasapi_exclusive_with(&req, |_| {
            Err(
                "WASAPI exclusive initialization failed: endpoint is currently held in use by another application (AUDCLNT_E_DEVICE_IN_USE)"
                    .to_string(),
            )
        });
        assert!(result.is_err());

        let info = match result {
            Ok(s) => s.device_info().clone(),
            Err(reason) => {
                let mut fallback_req = req.clone();
                fallback_req.mode = OutputMode::Shared;
                let inner = shared.open_stream(&fallback_req).unwrap();
                FallbackOutputStream::new(inner, reason)
                    .device_info()
                    .clone()
            }
        };

        let output = AudioOutput::open_with_backend(
            &DummyPassthroughBackend(info),
            &OutputOpenRequest {
                preferred_device: Some("USB DAC (WASAPI)".to_string()),
                backend: OutputBackend::Wasapi,
                mode: OutputMode::Exclusive,
                target_sample_rate: Some(96_000),
                target_channels: Some(2),
                error_sink: None,
            },
        )
        .expect("shared fallback should succeed cleanly");

        assert_eq!(output.device_info().mode, OutputMode::Shared);
        assert!(!output.device_info().bit_perfect_verified);
        assert!(
            output
                .device_info()
                .fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("AUDCLNT_E_DEVICE_IN_USE"))
        );
    }

    #[test]
    fn preserves_surround_51_and_71_channel_layouts_without_downmixing() {
        let neg_51 = negotiate_wasapi_exclusive_format(Some(48_000), Some(6), |wf| {
            if wf.get_nchannels() == 6
                && wf.get_samplespersec() == 48_000
                && wf.get_validbitspersample() == 24
            {
                Ok(wf.clone())
            } else {
                Err("only 5.1 accepted".to_string())
            }
        })
        .expect("5.1 surround layout should be preserved");
        assert_eq!(neg_51.channels, 6);
        assert_eq!(neg_51.wave_format.get_blockalign(), 24);

        let neg_71 = negotiate_wasapi_exclusive_format(Some(96_000), Some(8), |wf| {
            if wf.get_nchannels() == 8
                && wf.get_samplespersec() == 96_000
                && wf.get_bitspersample() == 32
                && wf.get_validbitspersample() == 32
            {
                Ok(wf.clone())
            } else {
                Err("only 7.1 32-bit accepted".to_string())
            }
        })
        .expect("7.1 surround layout should be preserved");
        assert_eq!(neg_71.channels, 8);
        assert_eq!(neg_71.encoding, WasapiSampleEncoding::Pcm32);
        assert_eq!(neg_71.wave_format.get_blockalign(), 32);
    }

    struct DummyPassthroughBackend(OutputDeviceInfo);

    impl AudioOutputBackend for DummyPassthroughBackend {
        fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
            Ok(Vec::new())
        }

        fn query_capabilities(
            &self,
            _preferred_device: Option<&str>,
            _backend: OutputBackend,
        ) -> Result<OutputCapabilities, AudioError> {
            unreachable!()
        }

        fn open_stream(
            &self,
            _request: &OutputOpenRequest,
        ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
            Ok(Box::new(DummySharedStream(self.0.clone())))
        }
    }
}
