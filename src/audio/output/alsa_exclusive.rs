#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
//! Linux exclusive ALSA `hw:X,Y`, PipeWire clock locking, and JACK backend logic.
//!
//! Keeps platform-independent `/proc/asound`, `pw-metadata`, and capability/fallback
//! orchestration compilable and mock-tested across all OS targets while isolating Linux
//! system calls (`/proc/asound` reads, `pw-metadata`, ALSA `hw:` CPAL host probing)
//! strictly behind `#[cfg(target_os = "linux")]`.

#[cfg(any(test, target_os = "linux"))]
use super::OutputDeviceInfo;
use super::{
    AudioDeviceDescriptor, AudioOutputBackend, AudioOutputStream, FallbackOutputStream,
    OutputBackend, OutputCapabilities, OutputMode, OutputOpenRequest,
};
use crate::audio::AudioError;

/// Linux host driver classification inferred from backend selection and active device/daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinuxHostKind {
    /// Direct ALSA hardware node (`hw:X,Y` or `plughw:X,Y`).
    AlsaHardware,
    /// PipeWire server (via `pipewire` ALSA PCM plugin or `pw-metadata`).
    PipeWire,
    /// JACK Audio Connection Kit graph.
    Jack,
    /// Shared ALSA desktop mixer (`default`, `dmix`, `pulse`, etc.).
    AlsaShared,
}

/// Entry parsed from `/proc/asound/cards`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlsaCardEntry {
    pub(crate) card_index: u32,
    pub(crate) id: String,
    pub(crate) description: String,
}

/// Hardware parameters snapshot read from `/proc/asound/card{x}/pcm{y}p/sub0/hw_params`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AlsaHwParamsSnapshot {
    pub(crate) closed: bool,
    pub(crate) access: Option<String>,
    pub(crate) format: Option<String>,
    pub(crate) channels: Option<u16>,
    pub(crate) rate_hz: Option<u32>,
    pub(crate) period_size: Option<u32>,
    pub(crate) buffer_size: Option<u32>,
}

/// PipeWire daemon clock state queried from `pw-metadata -n settings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PipeWireClockInfo {
    pub(crate) default_rate_hz: Option<u32>,
    pub(crate) force_rate_hz: Option<u32>,
    pub(crate) allowed_rates_hz: Vec<u32>,
}

impl PipeWireClockInfo {
    /// Active PipeWire graph sample rate without guessing (`force-rate` overrides `clock.rate`).
    pub(crate) fn effective_rate_hz(&self) -> Option<u32> {
        self.force_rate_hz
            .filter(|&rate| rate > 0)
            .or(self.default_rate_hz.filter(|&rate| rate > 0))
    }

    /// Returns `true` if `rate_hz` can run on the PipeWire graph (forced, allowed, or active).
    pub(crate) fn supports_rate(&self, rate_hz: u32) -> bool {
        rate_hz > 0
            && (self.effective_rate_hz() == Some(rate_hz)
                || self.allowed_rates_hz.contains(&rate_hz))
    }
}

/// Abstraction over Linux audio inspection and PipeWire clock locking for deterministic testing.
pub(crate) trait LinuxHardwareProber: Send + Sync {
    fn is_pipewire_active(&self) -> bool;
    fn query_pipewire_clock(&self) -> Option<PipeWireClockInfo>;
    fn set_pipewire_force_rate(&self, rate_hz: u32) -> Result<u32, String>;
    fn list_alsa_cards(&self) -> Vec<AlsaCardEntry>;
    fn query_alsa_hw_params(&self, card: u32, device: u32) -> Option<AlsaHwParamsSnapshot>;
}

/// Classifies the Linux output path using backend preference, device name, and daemon state.
pub(crate) fn detect_linux_host_kind(
    backend: OutputBackend,
    device_name: &str,
    pipewire_active: bool,
) -> LinuxHostKind {
    if backend == OutputBackend::Jack {
        return LinuxHostKind::Jack;
    }
    let lower = device_name.trim().to_ascii_lowercase();
    if is_alsa_hardware_pcm_name(&lower) {
        LinuxHostKind::AlsaHardware
    } else if lower.contains("pipewire")
        || ((lower.is_empty() || lower == "default") && pipewire_active)
    {
        LinuxHostKind::PipeWire
    } else {
        LinuxHostKind::AlsaShared
    }
}

/// Returns `true` when `device_name` targets a direct ALSA `hw:` or `plughw:` PCM endpoint.
pub(crate) fn is_alsa_hardware_pcm_name(device_name: &str) -> bool {
    let lower = device_name.trim().to_ascii_lowercase();
    lower.starts_with("hw:")
        || lower.starts_with("plughw:")
        || lower.starts_with("front:")
        || lower.contains("(hw:")
}

/// Parses direct ALSA hardware address (`hw:1,0`, `hw:CARD=DAC,DEV=0`, `plughw:0,1`) into `(card, dev)`.
pub(crate) fn parse_alsa_hw_address(
    device_name: &str,
    cards: &[AlsaCardEntry],
) -> Option<(u32, u32)> {
    let trimmed = device_name.trim();
    let addr = trimmed
        .strip_prefix("hw:")
        .or_else(|| trimmed.strip_prefix("plughw:"))
        .or_else(|| {
            trimmed
                .find("(hw:")
                .map(|idx| trimmed[idx + 4..].trim_end_matches(')'))
        })?;

    if let Some((card_part, dev_part)) = addr.split_once(',') {
        let card = parse_card_token(card_part, cards)?;
        let dev_str = dev_part
            .trim()
            .strip_prefix("DEV=")
            .unwrap_or(dev_part.trim());
        let dev = dev_str.parse::<u32>().ok()?;
        Some((card, dev))
    } else {
        let card = parse_card_token(addr, cards)?;
        Some((card, 0))
    }
}

fn parse_card_token(token: &str, cards: &[AlsaCardEntry]) -> Option<u32> {
    let cleaned = token.trim().strip_prefix("CARD=").unwrap_or(token.trim());
    if let Ok(idx) = cleaned.parse::<u32>() {
        return Some(idx);
    }
    cards
        .iter()
        .find(|card| card.id.eq_ignore_ascii_case(cleaned))
        .map(|card| card.card_index)
}

/// Resolves a direct ALSA `hw:X,Y` string for a preferred device or card description match.
pub(crate) fn resolve_alsa_hw_target(
    preferred_device: Option<&str>,
    cards: &[AlsaCardEntry],
) -> Option<(u32, u32, String)> {
    let preferred = preferred_device.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some((card, dev)) = parse_alsa_hw_address(preferred, cards) {
        return Some((card, dev, format!("hw:{card},{dev}")));
    }
    let lower = preferred.to_ascii_lowercase();
    cards
        .iter()
        .find(|card| {
            lower.contains(&card.id.to_ascii_lowercase())
                || lower.contains(&card.description.to_ascii_lowercase())
        })
        .map(|card| (card.card_index, 0, format!("hw:{},0", card.card_index)))
}

/// Parses `/proc/asound/cards` into structured card entries without guessing indices or IDs.
pub(crate) fn parse_proc_asound_cards(contents: &str) -> Vec<AlsaCardEntry> {
    let mut cards = Vec::new();
    for line in contents.lines() {
        let trimmed = line.trim_start();
        let Some((idx_str, rest)) = trimmed.split_once('[') else {
            continue;
        };
        let Ok(card_index) = idx_str.trim().parse::<u32>() else {
            continue;
        };
        let Some((id_part, tail)) = rest.split_once("]:") else {
            continue;
        };
        let card_name = tail
            .split_once(" - ")
            .map(|(_, name)| name.trim())
            .unwrap_or_else(|| tail.trim());
        cards.push(AlsaCardEntry {
            card_index,
            id: id_part.trim().to_string(),
            description: card_name.to_string(),
        });
    }
    cards
}

/// Parses `/proc/asound/card{x}/pcm{y}p/sub0/hw_params` safely.
pub(crate) fn parse_proc_hw_params(contents: &str) -> AlsaHwParamsSnapshot {
    let trimmed = contents.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("closed") {
        return AlsaHwParamsSnapshot {
            closed: true,
            ..Default::default()
        };
    }

    let mut snapshot = AlsaHwParamsSnapshot::default();
    for line in trimmed.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = value.trim();
        match key {
            "access" => snapshot.access = Some(val.to_string()),
            "format" => snapshot.format = Some(val.to_string()),
            "channels" => snapshot.channels = val.parse::<u16>().ok(),
            "rate" => {
                // Format is commonly `"48000 (48000/1)"` or `"96000"`
                snapshot.rate_hz = val
                    .split_whitespace()
                    .next()
                    .and_then(|num| num.parse::<u32>().ok());
            }
            "period_size" => snapshot.period_size = val.parse::<u32>().ok(),
            "buffer_size" => snapshot.buffer_size = val.parse::<u32>().ok(),
            _ => {}
        }
    }
    snapshot
}

/// Parses `pw-metadata -n settings` output for active/forced/allowed clock rates.
pub(crate) fn parse_pw_metadata_settings(contents: &str) -> PipeWireClockInfo {
    let mut info = PipeWireClockInfo::default();
    for line in contents.lines() {
        let Some(key) = extract_quoted_field(line, "key:'") else {
            continue;
        };
        let Some(value) = extract_quoted_field(line, "value:'") else {
            continue;
        };
        match key {
            "clock.rate" => {
                info.default_rate_hz = value.trim().parse::<u32>().ok();
            }
            "clock.force-rate" => {
                info.force_rate_hz = value.trim().parse::<u32>().ok();
            }
            "clock.allowed-rates" => {
                let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
                info.allowed_rates_hz = inner
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter_map(|tok| tok.trim().parse::<u32>().ok())
                    .filter(|&rate| rate > 0)
                    .collect();
            }
            _ => {}
        }
    }
    info
}

fn extract_quoted_field<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let start = line.find(marker)? + marker.len();
    let rest = &line[start..];
    let end = rest.find('\'')?;
    Some(&rest[..end])
}

/// Maps `LinuxExclusiveBackend` hardware open outcomes (or test doubles) with shared fallback.
pub(crate) struct LinuxExclusiveBackend<S, P> {
    shared_fallback: S,
    prober: P,
    #[allow(clippy::type_complexity)]
    hardware_opener: Option<
        Box<
            dyn Fn(
                    &OutputOpenRequest,
                    &(u32, u32, String),
                    &P,
                ) -> Result<Box<dyn AudioOutputStream>, String>
                + Send
                + Sync,
        >,
    >,
}

impl<S, P> LinuxExclusiveBackend<S, P> {
    pub(crate) fn new(shared_fallback: S, prober: P) -> Self {
        Self {
            shared_fallback,
            prober,
            hardware_opener: None,
        }
    }

    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn with_hardware_opener(
        mut self,
        opener: Box<
            dyn Fn(
                    &OutputOpenRequest,
                    &(u32, u32, String),
                    &P,
                ) -> Result<Box<dyn AudioOutputStream>, String>
                + Send
                + Sync,
        >,
    ) -> Self {
        self.hardware_opener = Some(opener);
        self
    }

    fn try_open_exclusive_path(
        &self,
        request: &OutputOpenRequest,
    ) -> Result<Box<dyn AudioOutputStream>, String>
    where
        S: AudioOutputBackend,
        P: LinuxHardwareProber,
    {
        let target_rate = request
            .target_sample_rate
            .filter(|&r| r > 0)
            .ok_or_else(|| {
                "no target sample rate specified for Linux exclusive locking; using shared output"
                    .to_string()
            })?;

        let cards = self.prober.list_alsa_cards();
        let pw_active = self.prober.is_pipewire_active();
        let dev_hint = request.preferred_device.as_deref().unwrap_or("default");
        let host_kind = detect_linux_host_kind(request.backend, dev_hint, pw_active);

        match host_kind {
            LinuxHostKind::AlsaHardware => {
                let target = resolve_alsa_hw_target(Some(dev_hint), &cards).ok_or_else(|| {
                    format!(
                        "could not map '{dev_hint}' to an ALSA hw:X,Y node; using shared output"
                    )
                })?;
                if let Some(hw_params) = self.prober.query_alsa_hw_params(target.0, target.1)
                    && !hw_params.closed
                    && let Some(active_rate) = hw_params.rate_hz
                    && active_rate != target_rate
                {
                    return Err(format!(
                        "ALSA {} is currently busy at {} Hz (requested {} Hz); falling back to shared output",
                        target.2, active_rate, target_rate
                    ));
                }

                if let Some(ref opener) = self.hardware_opener {
                    return opener(request, &target, &self.prober);
                }

                #[cfg(target_os = "linux")]
                {
                    return open_linux_alsa_hw_stream(request, &target, &self.prober);
                }

                #[cfg(not(target_os = "linux"))]
                {
                    Err(format!(
                        "direct ALSA {} locking is only available on Linux",
                        target.2
                    ))
                }
            }
            LinuxHostKind::PipeWire => {
                let clock = self.prober.query_pipewire_clock().ok_or_else(|| {
                    "unable to query active PipeWire clock metadata without guessing; falling back to shared output".to_string()
                })?;

                let locked_pw = if clock.effective_rate_hz() == Some(target_rate) {
                    false
                } else if clock.supports_rate(target_rate) {
                    let applied = self.prober.set_pipewire_force_rate(target_rate)?;
                    if applied != target_rate {
                        return Err(format!(
                            "PipeWire clock stayed at {applied} Hz instead of requested {target_rate} Hz; falling back to shared output"
                        ));
                    }
                    true
                } else {
                    return Err(format!(
                        "PipeWire allowed-rates {:?} does not include {} Hz (active {:?} Hz); falling back to shared output",
                        clock.allowed_rates_hz,
                        target_rate,
                        clock.effective_rate_hz()
                    ));
                };

                let stream = self.shared_fallback.open_stream(request).map_err(|err| {
                    if locked_pw {
                        let _ = self.prober.set_pipewire_force_rate(0);
                    }
                    format!("PipeWire stream open failed ({err}); falling back to shared output")
                })?;

                if stream.device_info().sample_rate != target_rate {
                    let actual = stream.device_info().sample_rate;
                    drop(stream);
                    if locked_pw {
                        let _ = self.prober.set_pipewire_force_rate(0);
                    }
                    return Err(format!(
                        "PipeWire stream opened at {actual} Hz instead of requested {target_rate} Hz; falling back to shared output"
                    ));
                }
                Ok(stream)
            }
            LinuxHostKind::Jack => {
                let stream = self.shared_fallback.open_stream(request).map_err(|err| {
                    format!("JACK stream open failed ({err}); falling back to shared output")
                })?;
                if stream.device_info().sample_rate != target_rate {
                    let actual = stream.device_info().sample_rate;
                    return Err(format!(
                        "JACK graph runs at {actual} Hz while track is {target_rate} Hz; falling back to shared output"
                    ));
                }
                Ok(stream)
            }
            LinuxHostKind::AlsaShared => {
                // If explicit `Auto` or `Alsa` names a card description resolvable to `hw:X,Y`,
                // try direct ALSA `hw:X,Y` locking first when available.
                if let Some(target) =
                    resolve_alsa_hw_target(request.preferred_device.as_deref(), &cards)
                {
                    if let Some(ref opener) = self.hardware_opener {
                        return opener(request, &target, &self.prober);
                    }
                    #[cfg(target_os = "linux")]
                    {
                        return open_linux_alsa_hw_stream(request, &target, &self.prober);
                    }
                }
                let stream = self.shared_fallback.open_stream(request).map_err(|err| {
                    format!("ALSA rate-matched open failed ({err}); falling back to shared output")
                })?;
                if stream.device_info().mode != OutputMode::Exclusive {
                    return Err(stream
                        .device_info()
                        .fallback_reason
                        .clone()
                        .unwrap_or_else(|| "ALSA mixer fell back to shared output".to_string()));
                }
                Ok(stream)
            }
        }
    }
}

impl<S, P> AudioOutputBackend for LinuxExclusiveBackend<S, P>
where
    S: AudioOutputBackend,
    P: LinuxHardwareProber,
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
        let cards = self.prober.list_alsa_cards();
        let pw_clock = self.prober.query_pipewire_clock();
        let pw_active = pw_clock.is_some() || self.prober.is_pipewire_active();
        let host_kind = detect_linux_host_kind(
            backend,
            preferred_device.unwrap_or(&caps.device_name),
            pw_active,
        );

        match host_kind {
            LinuxHostKind::PipeWire => {
                if !caps.backend.contains("PipeWire") {
                    caps.backend = "PipeWire (via ALSA)".to_string();
                }
                if let Some(clock) = pw_clock {
                    for &rate in &clock.allowed_rates_hz {
                        let pair = (rate, rate);
                        if !caps.supported_sample_rates_hz.contains(&pair) {
                            caps.supported_sample_rates_hz.push(pair);
                        }
                    }
                    if let Some(active) = clock.effective_rate_hz() {
                        let pair = (active, active);
                        if !caps.supported_sample_rates_hz.contains(&pair) {
                            caps.supported_sample_rates_hz.push(pair);
                        }
                        // Non-empty PipeWire clock metadata confirms real clock reporting.
                        caps.hardware_exclusive_verified = true;
                    }
                }
            }
            LinuxHostKind::AlsaHardware | LinuxHostKind::AlsaShared => {
                if let Some((card, dev, _)) =
                    resolve_alsa_hw_target(preferred_device.or(Some(&caps.device_name)), &cards)
                    && let Some(hw) = self.prober.query_alsa_hw_params(card, dev)
                {
                    caps.hardware_exclusive_verified = true;
                    if let Some(rate) = hw.rate_hz {
                        let pair = (rate, rate);
                        if !caps.supported_sample_rates_hz.contains(&pair) {
                            caps.supported_sample_rates_hz.push(pair);
                        }
                    }
                    if let Some(ch) = hw.channels
                        && !caps.supported_channels.contains(&ch)
                    {
                        caps.supported_channels.push(ch);
                        caps.supported_channels.sort_unstable();
                    }
                    if let Some(fmt) = hw.format {
                        let label = format!("{fmt} (ALSA hw:{card},{dev})");
                        if !caps.supported_formats.contains(&label) {
                            caps.supported_formats.push(label);
                        }
                    }
                }
            }
            LinuxHostKind::Jack => {}
        }

        Ok(caps)
    }

    fn open_stream(
        &self,
        request: &OutputOpenRequest,
    ) -> Result<Box<dyn AudioOutputStream>, AudioError> {
        if request.mode != OutputMode::Exclusive {
            return self.shared_fallback.open_stream(request);
        }

        match self.try_open_exclusive_path(request) {
            Ok(stream) => Ok(stream),
            Err(fallback_reason) => {
                tracing::warn!(
                    backend = %request.backend,
                    device = request.preferred_device.as_deref().unwrap_or("default"),
                    reason = %fallback_reason,
                    "Linux exclusive/rate-matched output unavailable; falling back to shared output"
                );
                let mut shared_req = request.clone();
                shared_req.mode = OutputMode::Shared;
                let inner = self.shared_fallback.open_stream(&shared_req)?;
                Ok(Box::new(FallbackOutputStream::new(inner, fallback_reason)))
            }
        }
    }
}

/// Real Linux `/proc/asound` and `pw-metadata` hardware prober.
#[cfg(target_os = "linux")]
pub(crate) struct SysLinuxHardwareProber;

#[cfg(target_os = "linux")]
impl LinuxHardwareProber for SysLinuxHardwareProber {
    fn is_pipewire_active(&self) -> bool {
        if let Ok(xdg_runtime) = std::env::var("XDG_RUNTIME_DIR")
            && std::path::Path::new(&xdg_runtime)
                .join("pipewire-0")
                .exists()
        {
            return true;
        }
        std::process::Command::new("pw-metadata")
            .args(["-n", "settings"])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn query_pipewire_clock(&self) -> Option<PipeWireClockInfo> {
        let output = std::process::Command::new("pw-metadata")
            .args(["-n", "settings"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let parsed = parse_pw_metadata_settings(&text);
        if parsed.effective_rate_hz().is_none() && parsed.allowed_rates_hz.is_empty() {
            None
        } else {
            Some(parsed)
        }
    }

    fn set_pipewire_force_rate(&self, rate_hz: u32) -> Result<u32, String> {
        let status = std::process::Command::new("pw-metadata")
            .args([
                "-n",
                "settings",
                "0",
                "clock.force-rate",
                &rate_hz.to_string(),
            ])
            .status()
            .map_err(|err| format!("failed to execute pw-metadata: {err}"))?;
        if !status.success() {
            return Err(format!("pw-metadata exited with status {status}"));
        }
        if rate_hz == 0 {
            return Ok(0);
        }
        self.query_pipewire_clock()
            .and_then(|c| c.effective_rate_hz())
            .ok_or_else(|| "PipeWire did not report updated clock rate".to_string())
    }

    fn list_alsa_cards(&self) -> Vec<AlsaCardEntry> {
        std::fs::read_to_string("/proc/asound/cards")
            .map(|text| parse_proc_asound_cards(&text))
            .unwrap_or_default()
    }

    fn query_alsa_hw_params(&self, card: u32, device: u32) -> Option<AlsaHwParamsSnapshot> {
        let path = format!("/proc/asound/card{card}/pcm{device}p/sub0/hw_params");
        let text = std::fs::read_to_string(path).ok()?;
        Some(parse_proc_hw_params(&text))
    }
}

#[cfg(target_os = "linux")]
fn open_linux_alsa_hw_stream<P: LinuxHardwareProber>(
    request: &OutputOpenRequest,
    target: &(u32, u32, String),
    prober: &P,
) -> Result<Box<dyn AudioOutputStream>, String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};

    let target_rate = request
        .target_sample_rate
        .filter(|&r| r > 0)
        .ok_or_else(|| "target sample rate missing for ALSA hw open".to_string())?;
    let host = rodio::cpal::host_from_id(rodio::cpal::HostId::Alsa)
        .map_err(|err| format!("failed to open ALSA host ({err})"))?;
    let devices = host
        .output_devices()
        .map_err(|err| format!("failed to enumerate ALSA devices ({err})"))?;

    let (card, dev, hw_name) = target;
    let hw_dev = devices
        .into_iter()
        .find(|d| {
            d.description().ok().is_some_and(|desc| {
                let n = desc.name().trim().to_ascii_lowercase();
                n == hw_name.to_ascii_lowercase() || n.contains(&format!("hw:{card},{dev}"))
            })
        })
        .ok_or_else(|| {
            format!("ALSA endpoint '{hw_name}' not enumerated; falling back to shared")
        })?;

    let mut chosen = None;
    let ranges = hw_dev
        .supported_output_configs()
        .map_err(|err| format!("failed querying {hw_name} configs ({err})"))?;
    for range in ranges {
        if range.min_sample_rate() <= target_rate && target_rate <= range.max_sample_rate() {
            let ch_ok = request
                .target_channels
                .is_none_or(|ch| range.channels() == ch);
            let cfg = range.with_sample_rate(target_rate);
            if ch_ok {
                chosen = Some(cfg);
                break;
            } else if chosen.is_none() {
                chosen = Some(cfg);
            }
        }
    }
    let config = chosen.ok_or_else(|| {
        format!("ALSA {hw_name} does not support {target_rate} Hz hardware locking")
    })?;

    let sink = rodio::DeviceSinkBuilder::from_device(hw_dev)
        .map_err(|err| format!("failed building ALSA {hw_name} sink ({err})"))?
        .with_supported_config(&config)
        .open_stream()
        .map_err(|err| format!("ALSA {hw_name} exclusive open busy/failed ({err})"))?;

    let verified_hw = prober.query_alsa_hw_params(*card, *dev);
    let actual_rate = verified_hw
        .as_ref()
        .and_then(|hw| hw.rate_hz)
        .unwrap_or(config.sample_rate().get());
    let actual_format = verified_hw
        .as_ref()
        .and_then(|hw| hw.format.clone())
        .unwrap_or_else(|| format!("{:?}", config.sample_format()));

    if actual_rate != target_rate {
        drop(sink);
        return Err(format!(
            "ALSA {hw_name} locked at {actual_rate} Hz instead of requested {target_rate} Hz"
        ));
    }

    let info = OutputDeviceInfo {
        name: hw_name.clone(),
        sample_rate: actual_rate,
        channels: config.channel_count().get(),
        sample_format: format!("{actual_format} (Exclusive)"),
        backend: "ALSA".to_string(),
        mode: OutputMode::Exclusive,
        bit_perfect_verified: false,
        fallback_reason: None,
    };

    Ok(Box::new(LinuxAlsaHwStream { sink, info }))
}

#[cfg(target_os = "linux")]
struct LinuxAlsaHwStream {
    sink: rodio::MixerDeviceSink,
    info: OutputDeviceInfo,
}

#[cfg(target_os = "linux")]
impl AudioOutputStream for LinuxAlsaHwStream {
    fn create_player(&self) -> super::OutputPlayer {
        super::cpal_backend::wrap_rodio_player(rodio::Player::connect_new(self.sink.mixer()))
    }

    fn device_info(&self) -> &OutputDeviceInfo {
        &self.info
    }

    fn is_device_still_available(&self) -> bool {
        super::is_output_device_available(&self.info.name)
    }

    #[cfg(test)]
    fn mixer(&self) -> Option<&rodio::mixer::Mixer> {
        Some(self.sink.mixer())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use crate::audio::output::{AudioOutput, OutputPlayer};

    use super::*;

    struct MockLinuxProber {
        pipewire_active: bool,
        pipewire_clock: Mutex<Option<PipeWireClockInfo>>,
        cards: Vec<AlsaCardEntry>,
        hw_params: Mutex<Option<AlsaHwParamsSnapshot>>,
        reject_force_rate: bool,
    }

    impl LinuxHardwareProber for MockLinuxProber {
        fn is_pipewire_active(&self) -> bool {
            self.pipewire_active
        }

        fn query_pipewire_clock(&self) -> Option<PipeWireClockInfo> {
            self.pipewire_clock.lock().unwrap().clone()
        }

        fn set_pipewire_force_rate(&self, rate_hz: u32) -> Result<u32, String> {
            if self.reject_force_rate {
                return Err("PipeWire daemon denied clock.force-rate update".to_string());
            }
            if let Some(ref mut clock) = *self.pipewire_clock.lock().unwrap() {
                clock.force_rate_hz = (rate_hz > 0).then_some(rate_hz);
            }
            Ok(rate_hz)
        }

        fn list_alsa_cards(&self) -> Vec<AlsaCardEntry> {
            self.cards.clone()
        }

        fn query_alsa_hw_params(&self, _card: u32, _device: u32) -> Option<AlsaHwParamsSnapshot> {
            self.hw_params.lock().unwrap().clone()
        }
    }

    struct StubStream(OutputDeviceInfo);

    impl AudioOutputStream for StubStream {
        fn create_player(&self) -> OutputPlayer {
            unreachable!("not used in metadata/fallback test")
        }

        fn device_info(&self) -> &OutputDeviceInfo {
            &self.0
        }

        fn is_device_still_available(&self) -> bool {
            true
        }
    }

    struct StubAlsaSharedBackend {
        opened_rate: u32,
        backend_label: &'static str,
    }

    impl AudioOutputBackend for StubAlsaSharedBackend {
        fn enumerate_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, AudioError> {
            Ok(vec![AudioDeviceDescriptor {
                name: "default".to_string(),
                is_default: true,
                driver: Some(self.backend_label.to_string()),
            }])
        }

        fn query_capabilities(
            &self,
            preferred_device: Option<&str>,
            _backend: OutputBackend,
        ) -> Result<OutputCapabilities, AudioError> {
            Ok(OutputCapabilities {
                device_name: preferred_device.unwrap_or("default").to_string(),
                backend: self.backend_label.to_string(),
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
            let effective_rate = if request.mode == OutputMode::Shared {
                self.opened_rate
            } else {
                request.target_sample_rate.unwrap_or(self.opened_rate)
            };
            Ok(Box::new(StubStream(OutputDeviceInfo {
                name: request
                    .preferred_device
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
                sample_rate: effective_rate,
                channels: 2,
                sample_format: "S32_LE".to_string(),
                backend: self.backend_label.to_string(),
                mode: request.mode,
                bit_perfect_verified: false,
                fallback_reason: None,
            })))
        }
    }

    #[test]
    fn parses_proc_asound_cards_and_hw_addresses() {
        let cards_txt = "\
 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0xef240000 irq 138
 1 [D90            ]: USB-Audio - Topping D90SE
                      Topping D90SE at usb-0000:00:14.0-3, high speed
";
        let cards = parse_proc_asound_cards(cards_txt);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].card_index, 0);
        assert_eq!(cards[0].id, "PCH");
        assert_eq!(cards[1].card_index, 1);
        assert_eq!(cards[1].id, "D90");
        assert_eq!(cards[1].description, "Topping D90SE");

        assert_eq!(parse_alsa_hw_address("hw:1,0", &cards), Some((1, 0)));
        assert_eq!(parse_alsa_hw_address("plughw:D90,1", &cards), Some((1, 1)));
        assert_eq!(
            parse_alsa_hw_address("Topping D90SE (hw:1,0)", &cards),
            Some((1, 0))
        );
        assert_eq!(
            resolve_alsa_hw_target(Some("Topping D90SE USB DAC"), &cards),
            Some((1, 0, "hw:1,0".to_string()))
        );
    }

    #[test]
    fn parses_proc_hw_params_and_pipewire_metadata_without_guessing() {
        let closed = parse_proc_hw_params("closed\n");
        assert!(closed.closed);
        assert_eq!(closed.rate_hz, None);

        let active_txt = "\
access: MMAP_INTERLEAVED
format: S32_LE
subformat: STD
channels: 2
rate: 96000 (96000/1)
period_size: 1024
buffer_size: 4096
";
        let active = parse_proc_hw_params(active_txt);
        assert!(!active.closed);
        assert_eq!(active.format.as_deref(), Some("S32_LE"));
        assert_eq!(active.channels, Some(2));
        assert_eq!(active.rate_hz, Some(96_000));
        assert_eq!(active.period_size, Some(1024));
        assert_eq!(active.buffer_size, Some(4096));

        let pw_txt = "\
Found \"settings\" metadata 31
update: id:0 key:'clock.rate' value:'48000' type:''
update: id:0 key:'clock.allowed-rates' value:'[ 44100 48000 88200 96000 192000 ]' type:''
update: id:0 key:'clock.force-rate' value:'0' type:''
";
        let pw = parse_pw_metadata_settings(pw_txt);
        assert_eq!(pw.default_rate_hz, Some(48_000));
        assert_eq!(pw.force_rate_hz, Some(0));
        assert_eq!(pw.effective_rate_hz(), Some(48_000));
        assert_eq!(
            pw.allowed_rates_hz,
            vec![44_100, 48_000, 88_200, 96_000, 192_000]
        );
        assert!(pw.supports_rate(96_000));
        assert!(!pw.supports_rate(384_000));
    }

    #[test]
    fn classifies_linux_host_kinds_accurately() {
        assert_eq!(
            detect_linux_host_kind(OutputBackend::Jack, "jack", true),
            LinuxHostKind::Jack
        );
        assert_eq!(
            detect_linux_host_kind(OutputBackend::Alsa, "hw:1,0", true),
            LinuxHostKind::AlsaHardware
        );
        assert_eq!(
            detect_linux_host_kind(OutputBackend::Auto, "pipewire", true),
            LinuxHostKind::PipeWire
        );
        assert_eq!(
            detect_linux_host_kind(OutputBackend::Auto, "default", true),
            LinuxHostKind::PipeWire
        );
        assert_eq!(
            detect_linux_host_kind(OutputBackend::Alsa, "dmix:0,0", false),
            LinuxHostKind::AlsaShared
        );
    }

    #[test]
    fn pipewire_locks_allowed_rate_and_falls_back_cleanly_when_unsupported() {
        let prober = MockLinuxProber {
            pipewire_active: true,
            pipewire_clock: Mutex::new(Some(PipeWireClockInfo {
                default_rate_hz: Some(48_000),
                force_rate_hz: Some(0),
                allowed_rates_hz: vec![44_100, 48_000, 96_000],
            })),
            cards: Vec::new(),
            hw_params: Mutex::new(None),
            reject_force_rate: false,
        };
        let backend = LinuxExclusiveBackend::new(
            StubAlsaSharedBackend {
                opened_rate: 48_000,
                backend_label: "PipeWire (via ALSA)",
            },
            prober,
        );

        let caps = backend
            .query_capabilities(Some("pipewire"), OutputBackend::Auto)
            .expect("capabilities should load");
        assert!(caps.hardware_exclusive_verified);
        assert!(caps.supports_sample_rate(96_000));

        // Allowed 96 kHz track locks PipeWire force-rate cleanly.
        let locked = AudioOutput::open_with_backend(
            &backend,
            &OutputOpenRequest {
                preferred_device: Some("pipewire".to_string()),
                backend: OutputBackend::Auto,
                mode: OutputMode::Exclusive,
                target_sample_rate: Some(96_000),
                target_channels: Some(2),
                error_sink: None,
            },
        )
        .expect("96 kHz allowed PipeWire exclusive stream should succeed");
        assert_eq!(locked.device_info().mode, OutputMode::Exclusive);
        assert_eq!(locked.device_info().sample_rate, 96_000);
        assert_eq!(locked.device_info().fallback_reason, None);

        // Unsupported 192 kHz falls back automatically to shared 48 kHz with clear fallback_reason.
        let fallback = AudioOutput::open_with_backend(
            &backend,
            &OutputOpenRequest {
                preferred_device: Some("pipewire".to_string()),
                backend: OutputBackend::Auto,
                mode: OutputMode::Exclusive,
                target_sample_rate: Some(192_000),
                target_channels: Some(2),
                error_sink: None,
            },
        )
        .expect("unsupported rate should gracefully fall back to shared output");
        assert_eq!(fallback.device_info().mode, OutputMode::Shared);
        assert_eq!(fallback.device_info().sample_rate, 48_000);
        assert!(
            fallback
                .device_info()
                .fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("192000 Hz"))
        );
    }

    #[test]
    fn alsa_hw_busy_node_falls_back_to_shared_with_reason() {
        let prober = MockLinuxProber {
            pipewire_active: false,
            pipewire_clock: Mutex::new(None),
            cards: vec![AlsaCardEntry {
                card_index: 1,
                id: "DAC".to_string(),
                description: "USB HiFi DAC".to_string(),
            }],
            hw_params: Mutex::new(Some(AlsaHwParamsSnapshot {
                closed: false,
                access: Some("MMAP_INTERLEAVED".to_string()),
                format: Some("S32_LE".to_string()),
                channels: Some(2),
                rate_hz: Some(48_000),
                period_size: Some(1024),
                buffer_size: Some(4096),
            })),
            reject_force_rate: false,
        };
        let backend = LinuxExclusiveBackend::new(
            StubAlsaSharedBackend {
                opened_rate: 48_000,
                backend_label: "ALSA",
            },
            prober,
        )
        .with_hardware_opener(Box::new(|_, target, _| {
            Err(format!("ALSA {} busy (EBUSY)", target.2))
        }));

        let caps = backend
            .query_capabilities(Some("hw:1,0"), OutputBackend::Alsa)
            .expect("hw capabilities should populate from /proc/asound");
        assert!(caps.hardware_exclusive_verified);
        assert!(
            caps.supported_formats
                .iter()
                .any(|f| f.contains("S32_LE (ALSA hw:1,0)"))
        );

        let fallback = AudioOutput::open_with_backend(
            &backend,
            &OutputOpenRequest {
                preferred_device: Some("hw:1,0".to_string()),
                backend: OutputBackend::Alsa,
                mode: OutputMode::Exclusive,
                target_sample_rate: Some(96_000),
                target_channels: Some(2),
                error_sink: None,
            },
        )
        .expect("busy ALSA hw node should fall back cleanly to shared mode");
        assert_eq!(fallback.device_info().mode, OutputMode::Shared);
        assert!(
            fallback
                .device_info()
                .fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("hw:1,0") && r.contains("busy"))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_sys_prober_queries_proc_asound_without_panicking() {
        let prober = SysLinuxHardwareProber;
        let _cards = prober.list_alsa_cards();
        let _pw = prober.query_pipewire_clock();
    }
}
