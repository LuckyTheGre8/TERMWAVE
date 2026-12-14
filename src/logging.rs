//! Structured application logging, sensitive-data redaction, and diagnostic reports.
//!
//! Integrates `tracing` with configurable log levels (`AppConfig::logging`,
//! `TERMWAVE_LOG` / `RUST_LOG`, and `--log-level`), writes non-intrusive logs
//! without corrupting the raw-mode TUI, redacts credentials/tokens/user paths,
//! and builds sanitized diagnostic reports for troubleshooting.

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;

use crate::audio::{
    OutputCapabilities, available_output_backends, enumerate_output_devices,
    query_device_capabilities,
};
use crate::config::AppConfig;

/// Maximum number of formatted log lines retained in memory for diagnostics.
pub const MAX_DIAGNOSTIC_LOG_LINES: usize = 150;

/// Maximum single log line length preserved in the in-memory diagnostic ring buffer.
const MAX_DIAGNOSTIC_LINE_CHARS: usize = 512;

/// Environment variable overriding Termwave's configured log filter.
pub const TERMWAVE_LOG_ENV: &str = "TERMWAVE_LOG";

/// Errors produced when configuring logging or generating diagnostic reports.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LoggingError {
    /// Invalid log filter or level string.
    #[error("invalid log filter '{filter}': {reason}")]
    InvalidFilter { filter: String, reason: String },

    /// Failed to create or open log/report file on disk.
    #[error("logging I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Configurable application verbosity levels backed by `tracing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    /// Only critical failures (audio device lost, fatal decode/network errors).
    Error,
    /// Warnings and recoverable errors (fallback output, retries, unavailable shares).
    #[default]
    Warn,
    /// Lifecycle milestones (audio initialization, stream open, library scan summary).
    Info,
    /// Detailed operational telemetry (probe parameters, seek offsets, cache state).
    Debug,
    /// High-volume internal trace events.
    Trace,
}

impl LogLevel {
    /// Returns the lowercase `tracing` directive name.
    pub const fn as_directive(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_directive())
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => Ok(Self::Error),
            "warn" | "warning" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            other => Err(format!(
                "unsupported log level '{other}' (expected error, warn, info, debug, or trace)"
            )),
        }
    }
}

/// Persistent logging settings stored in [`AppConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    /// Default application log level when `TERMWAVE_LOG` / `--log-level` are unset.
    pub level: LogLevel,
    /// Optional path where structured log lines are appended.
    pub log_file: Option<PathBuf>,
    /// Whether formatted log lines include module target names.
    pub include_targets: bool,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Warn,
            log_file: None,
            include_targets: true,
        }
    }
}

impl LoggingConfig {
    /// Validates logging configuration values.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(path) = &self.log_file
            && path.to_string_lossy().trim().is_empty()
        {
            return Err("logging.log_file cannot be empty or whitespace-only".to_string());
        }
        Ok(())
    }
}

/// Shared runtime sink state routing formatted log records to memory, file, and optional stderr.
#[derive(Debug)]
struct DiagnosticSinkState {
    recent_lines: VecDeque<String>,
    file: Option<File>,
    allow_stderr: bool,
}

impl Default for DiagnosticSinkState {
    fn default() -> Self {
        Self {
            recent_lines: VecDeque::with_capacity(MAX_DIAGNOSTIC_LOG_LINES),
            file: None,
            allow_stderr: false,
        }
    }
}

impl DiagnosticSinkState {
    fn push_line(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        let redacted = redact_sensitive_text(trimmed);
        let bounded = if redacted.chars().count() > MAX_DIAGNOSTIC_LINE_CHARS {
            let truncated: String = redacted
                .chars()
                .take(MAX_DIAGNOSTIC_LINE_CHARS - 3)
                .collect();
            format!("{truncated}...")
        } else {
            redacted
        };

        if self.recent_lines.len() >= MAX_DIAGNOSTIC_LOG_LINES {
            self.recent_lines.pop_front();
        }
        self.recent_lines.push_back(bounded);
    }
}

fn shared_sink_state() -> &'static Arc<Mutex<DiagnosticSinkState>> {
    static STATE: OnceLock<Arc<Mutex<DiagnosticSinkState>>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(Mutex::new(DiagnosticSinkState::default())))
}

#[derive(Clone)]
struct DiagnosticMakeWriter {
    state: Arc<Mutex<DiagnosticSinkState>>,
}

struct DiagnosticLineWriter {
    state: Arc<Mutex<DiagnosticSinkState>>,
    buf: Vec<u8>,
}

impl<'a> MakeWriter<'a> for DiagnosticMakeWriter {
    type Writer = DiagnosticLineWriter;

    fn make_writer(&'a self) -> Self::Writer {
        DiagnosticLineWriter {
            state: Arc::clone(&self.state),
            buf: Vec::with_capacity(256),
        }
    }
}

impl Write for DiagnosticLineWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&self.buf);
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for line in text.lines() {
            guard.push_line(line);
        }
        if let Some(file) = guard.file.as_mut() {
            let clean = redact_sensitive_text(&text);
            let _ = file.write_all(clean.as_bytes());
        }
        if guard.allow_stderr {
            let clean = redact_sensitive_text(&text);
            let _ = io::stderr().write_all(clean.as_bytes());
        }
        drop(guard);
        self.buf.clear();
        Ok(())
    }
}

impl Drop for DiagnosticLineWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

static SUBSCRIBER_INIT: OnceLock<()> = OnceLock::new();

/// Initializes structured `tracing` logging once and configures output destinations.
///
/// Filter precedence: explicit `filter_override` > `TERMWAVE_LOG` > `RUST_LOG` > `config.level`.
/// Pass `allow_stderr = false` when running the raw-mode TUI so log output never corrupts
/// terminal rendering while still remaining captured for files and diagnostic reports.
pub fn init_logging(
    config: &LoggingConfig,
    filter_override: Option<&str>,
    allow_stderr: bool,
) -> Result<(), LoggingError> {
    if let Err(reason) = config.validate() {
        return Err(LoggingError::InvalidFilter {
            filter: String::new(),
            reason,
        });
    }

    let filter = build_env_filter(config.level, filter_override)?;

    let opened_file = match &config.log_file {
        Some(path) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            Some(OpenOptions::new().create(true).append(true).open(path)?)
        }
        None => None,
    };

    {
        let mut guard = shared_sink_state()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.allow_stderr = allow_stderr;
        if opened_file.is_some() {
            guard.file = opened_file;
        }
    }

    SUBSCRIBER_INIT.get_or_init(|| {
        let writer = DiagnosticMakeWriter {
            state: Arc::clone(shared_sink_state()),
        };
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_writer(writer)
            .with_ansi(false)
            .with_target(config.include_targets)
            .with_level(true);

        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(fmt_layer)
            .try_init();
    });

    Ok(())
}

/// Builds a validated [`EnvFilter`] following Termwave's environment and config precedence.
pub fn build_env_filter(
    default_level: LogLevel,
    filter_override: Option<&str>,
) -> Result<EnvFilter, LoggingError> {
    if let Some(raw) = filter_override.map(str::trim).filter(|s| !s.is_empty()) {
        return EnvFilter::try_new(raw).map_err(|err| LoggingError::InvalidFilter {
            filter: raw.to_string(),
            reason: err.to_string(),
        });
    }

    if let Ok(env_val) = std::env::var(TERMWAVE_LOG_ENV)
        && !env_val.trim().is_empty()
    {
        return EnvFilter::try_new(env_val.trim()).map_err(|err| LoggingError::InvalidFilter {
            filter: env_val,
            reason: err.to_string(),
        });
    }

    if let Ok(rust_log) = std::env::var("RUST_LOG")
        && !rust_log.trim().is_empty()
    {
        return EnvFilter::try_new(rust_log.trim()).map_err(|err| LoggingError::InvalidFilter {
            filter: rust_log,
            reason: err.to_string(),
        });
    }

    Ok(EnvFilter::new(default_level.as_directive()))
}

/// Returns a snapshot of recent sanitized diagnostic log lines captured in memory.
pub fn recent_diagnostic_logs() -> Vec<String> {
    shared_sink_state()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .recent_lines
        .iter()
        .cloned()
        .collect()
}

/// Sanitizes a URL before logging by stripping embedded credentials, query strings, and fragments.
pub fn sanitize_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(scheme_pos) = trimmed.find("://") else {
        return redact_sensitive_text(trimmed);
    };
    let scheme = &trimmed[..scheme_pos];
    let after_scheme = &trimmed[scheme_pos + 3..];

    let (base, has_query_or_frag) = match after_scheme.find(['?', '#']) {
        Some(idx) => (&after_scheme[..idx], Some(&after_scheme[idx..idx + 1])),
        None => (after_scheme, None),
    };

    let sanitized_authority_and_path = match base.find('/') {
        Some(slash_idx) => {
            let authority = &base[..slash_idx];
            let path = &base[slash_idx..];
            if let Some((_, host)) = authority.rsplit_once('@') {
                format!("[REDACTED]@{host}{path}")
            } else {
                base.to_string()
            }
        }
        None => {
            if let Some((_, host)) = base.rsplit_once('@') {
                format!("[REDACTED]@{host}")
            } else {
                base.to_string()
            }
        }
    };

    match has_query_or_frag {
        Some("?") => format!("{scheme}://{sanitized_authority_and_path}?[REDACTED]"),
        Some("#") => format!("{scheme}://{sanitized_authority_and_path}#[REDACTED]"),
        _ => format!("{scheme}://{sanitized_authority_and_path}"),
    }
}

/// Sanitizes a filesystem path by masking user-identifying home directory segments.
pub fn sanitize_path_for_log(path: &Path) -> String {
    let raw = path.to_string_lossy();
    redact_home_segments(&raw)
}

/// Redacts credentials, auth headers, tokens, query secrets, and home usernames from log text.
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = redact_url_credentials_in_text(input);
    out = redact_auth_headers_and_tokens(&out);
    out = redact_key_value_secrets(&out);
    redact_home_segments(&out)
}

fn redact_url_credentials_in_text(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(scheme_idx) = rest.find("://") {
        let prefix_end = scheme_idx + 3;
        result.push_str(&rest[..prefix_end]);
        let after = &rest[prefix_end..];

        let token_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']' | ',' | '>'))
            .unwrap_or(after.len());
        let url_tail = &after[..token_end];

        let path_or_query_start = url_tail.find(['/', '?', '#']).unwrap_or(url_tail.len());
        let authority = &url_tail[..path_or_query_start];
        let path_part = &url_tail[path_or_query_start..];

        if let Some((_, host)) = authority.rsplit_once('@') {
            result.push_str("[REDACTED]@");
            result.push_str(host);
        } else {
            result.push_str(authority);
        }

        if let Some(q_idx) = path_part.find(['?', '#']) {
            result.push_str(&path_part[..q_idx + 1]);
            result.push_str("[REDACTED]");
        } else {
            result.push_str(path_part);
        }

        rest = &after[token_end..];
    }

    result.push_str(rest);
    result
}

fn redact_auth_headers_and_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut result = input.to_string();

    for marker in [
        "authorization: basic ",
        "authorization: bearer ",
        "basic ",
        "bearer ",
    ] {
        let mut search_from = 0usize;
        while let Some(rel) = result.to_ascii_lowercase()[search_from..].find(marker) {
            let val_start = search_from + rel + marker.len();
            if val_start >= result.len() {
                break;
            }
            let remaining = &result[val_start..];
            let val_end_rel = remaining
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '\'' | '"'))
                .unwrap_or(remaining.len());
            if val_end_rel > 0 && &remaining[..val_end_rel] != "[REDACTED]" {
                result.replace_range(val_start..val_start + val_end_rel, "[REDACTED]");
                search_from = val_start + "[REDACTED]".len();
            } else {
                search_from = val_start;
            }
        }
    }

    let _ = lower;
    result
}

fn redact_key_value_secrets(input: &str) -> String {
    let mut result = input.to_string();
    for key in [
        "password=",
        "password:",
        "passwd=",
        "pass=",
        "secret=",
        "secret:",
        "token=",
        "token:",
        "api_key=",
        "apikey=",
    ] {
        let mut search_from = 0usize;
        while let Some(rel) = result.to_ascii_lowercase()[search_from..].find(key) {
            let mut val_start = search_from + rel + key.len();
            while result.as_bytes().get(val_start) == Some(&b' ') {
                val_start += 1;
            }
            if val_start >= result.len() {
                break;
            }
            let remaining = &result[val_start..];
            let val_end_rel = remaining
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '&' | ',' | ';' | '\'' | '"' | ')' | ']')
                })
                .unwrap_or(remaining.len());
            if val_end_rel > 0 && &remaining[..val_end_rel] != "[REDACTED]" {
                result.replace_range(val_start..val_start + val_end_rel, "[REDACTED]");
                search_from = val_start + "[REDACTED]".len();
            } else {
                search_from = val_start;
            }
        }
    }
    result
}

fn redact_home_segments(input: &str) -> String {
    let mut out = mask_prefix_segment(input, r"C:\Users\", "\\", "<USER_HOME>");
    out = mask_prefix_segment(&out, r"c:\users\", "\\", "<USER_HOME>");
    out = mask_prefix_segment(&out, "/home/", "/", "<USER_HOME>");
    out = mask_prefix_segment(&out, "/Users/", "/", "<USER_HOME>");
    out
}

fn mask_prefix_segment(input: &str, prefix: &str, sep: &str, replacement: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx]);
        result.push_str(replacement);
        let after = &rest[idx + prefix.len()..];
        let seg_end = after
            .find(|c: char| {
                c.to_string() == sep || c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']')
            })
            .unwrap_or(after.len());
        rest = &after[seg_end..];
    }

    result.push_str(rest);
    result
}

/// Sanitized snapshot of runtime, audio, configuration, and recent log telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticReport {
    /// Application version.
    pub app_version: String,
    /// Target operating system (`windows`, `linux`, etc.).
    pub os: String,
    /// CPU architecture (`x86_64`, `aarch64`, etc.).
    pub arch: String,
    /// Sanitized path to the configuration file.
    pub config_path: String,
    /// Configured log verbosity level.
    pub log_level: LogLevel,
    /// Compiled/available audio output backends.
    pub available_backends: Vec<String>,
    /// Enumerated audio output device descriptions.
    pub output_devices: Vec<String>,
    /// Default device capabilities if available.
    pub default_capabilities: Option<OutputCapabilities>,
    /// Error message if querying output devices or capabilities failed.
    pub audio_probe_error: Option<String>,
    /// Active playback settings summary.
    pub configured_backend: String,
    pub configured_mode: String,
    pub replay_gain_mode: String,
    pub equalizer_enabled: bool,
    pub visualizer_enabled: bool,
    pub buffer_capacity_bytes: usize,
    /// Recent sanitized in-memory log entries.
    pub recent_logs: Vec<String>,
}

impl DiagnosticReport {
    /// Formats the diagnostic report into a human-readable plain-text document safe to share.
    pub fn to_formatted_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Termwave Diagnostic Report\n==========================\nApp Version:        {}\nPlatform:           {} ({})\nConfig Path:        {}\nLog Level:          {}\n\nAudio Subsystem\n---------------\nAvailable Backends: {}\nConfigured Backend: {} ({})\n",
            self.app_version,
            self.os,
            self.arch,
            self.config_path,
            self.log_level,
            self.available_backends.join(", "),
            self.configured_backend,
            self.configured_mode,
        ));

        if let Some(err) = &self.audio_probe_error {
            out.push_str(&format!("Audio Probe Error:  {err}\n"));
        }

        if self.output_devices.is_empty() {
            out.push_str("Output Devices:     none detected\n");
        } else {
            out.push_str("Output Devices:\n");
            for dev in &self.output_devices {
                out.push_str(&format!("  - {dev}\n"));
            }
        }

        if let Some(caps) = &self.default_capabilities {
            out.push_str(&format!(
                "Default Device:     {} ({}, rates {:?}, channels {:?}, exclusive verified: {})\n",
                caps.device_name,
                caps.backend,
                caps.supported_sample_rates_hz,
                caps.supported_channels,
                caps.hardware_exclusive_verified,
            ));
        }

        out.push_str(&format!(
            "\nPlayback & DSP\n--------------\nReplayGain:         {}\nEqualizer Enabled:  {}\nVisualizer Enabled: {}\nStream Buffer Cap:  {} bytes\n\nRecent Logs (Sanitized)\n-----------------------\n",
            self.replay_gain_mode,
            self.equalizer_enabled,
            self.visualizer_enabled,
            self.buffer_capacity_bytes,
        ));

        if self.recent_logs.is_empty() {
            out.push_str("(no recent diagnostic log entries captured)\n");
        } else {
            for line in &self.recent_logs {
                out.push_str(line);
                out.push('\n');
            }
        }

        out
    }
}

/// Collects a sanitized diagnostic report from the active runtime, audio host, and configuration.
pub fn generate_diagnostic_report(config: &AppConfig, config_path: &Path) -> DiagnosticReport {
    let available_backends = available_output_backends()
        .into_iter()
        .map(|b| b.to_string())
        .collect();

    let mut audio_probe_error = None;
    let output_devices = match enumerate_output_devices() {
        Ok(devs) => devs
            .into_iter()
            .map(|d| {
                let def = if d.is_default { " [default]" } else { "" };
                let drv = d
                    .driver
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                format!("{}{drv}{def}", redact_sensitive_text(&d.name))
            })
            .collect(),
        Err(err) => {
            audio_probe_error = Some(redact_sensitive_text(&err.to_string()));
            Vec::new()
        }
    };

    let default_capabilities = query_device_capabilities(
        config.playback.output_device.as_deref(),
        config.playback.output_backend,
    )
    .ok();

    DiagnosticReport {
        app_version: format!("{} v{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        config_path: sanitize_path_for_log(config_path),
        log_level: config.logging.level,
        available_backends,
        output_devices,
        default_capabilities,
        audio_probe_error,
        configured_backend: config.playback.output_backend.to_string(),
        configured_mode: config.playback.output_mode.to_string(),
        replay_gain_mode: format!("{:?}", config.playback.replay_gain.mode),
        equalizer_enabled: config.playback.equalizer.enabled,
        visualizer_enabled: config.playback.visualizer.enabled,
        buffer_capacity_bytes: config.playback.stream_buffer.capacity_bytes,
        recent_logs: recent_diagnostic_logs(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_log_levels_and_builds_env_filters() {
        assert_eq!(LogLevel::default(), LogLevel::Warn);
        for (raw, expected) in [
            ("error", LogLevel::Error),
            ("WARN", LogLevel::Warn),
            ("info", LogLevel::Info),
            ("Debug", LogLevel::Debug),
            ("trace", LogLevel::Trace),
        ] {
            assert_eq!(<LogLevel as FromStr>::from_str(raw).unwrap(), expected);
        }
        assert!(<LogLevel as FromStr>::from_str("verbose").is_err());

        assert!(build_env_filter(LogLevel::Info, None).is_ok());
        assert!(build_env_filter(LogLevel::Warn, Some("termwave=debug")).is_ok());
        assert!(matches!(
            build_env_filter(LogLevel::Warn, Some("[bad{filter")),
            Err(LoggingError::InvalidFilter { .. })
        ));
    }

    #[test]
    fn redacts_urls_auth_headers_tokens_and_home_paths() {
        assert_eq!(
            sanitize_url_for_log("https://alice:s3cr3t@nas.local:8443/music/a.flac?token=xyz"),
            "https://[REDACTED]@nas.local:8443/music/a.flac?[REDACTED]"
        );
        assert_eq!(
            sanitize_url_for_log("webdav://user:pass@192.168.1.20/dav/track.flac#frag"),
            "webdav://[REDACTED]@192.168.1.20/dav/track.flac#[REDACTED]"
        );
        assert_eq!(
            sanitize_url_for_log("https://stream.example.com/live.flac"),
            "https://stream.example.com/live.flac"
        );

        let raw_err = r"failed request https://bob:hunter2@host/file.flac Authorization: Basic Ym9iOmh1bnRlcjI= password=topsecret C:\Users\alice\Music\track.flac";
        let clean = redact_sensitive_text(raw_err);
        assert!(!clean.contains("hunter2"));
        assert!(!clean.contains("Ym9iOmh1bnRlcjI="));
        assert!(!clean.contains("topsecret"));
        assert!(!clean.contains(r"\alice"));
        assert!(clean.contains("[REDACTED]@host/file.flac"));
        assert!(clean.contains("<USER_HOME>"));

        assert_eq!(
            sanitize_path_for_log(Path::new("/home/alice/.config/termwave/config.toml")),
            "<USER_HOME>/.config/termwave/config.toml"
        );
    }

    #[test]
    fn generates_sanitized_diagnostic_report_and_captures_recent_logs() {
        let cfg = AppConfig::default();
        let _ = init_logging(
            &LoggingConfig {
                level: LogLevel::Debug,
                log_file: None,
                include_targets: true,
            },
            Some("debug"),
            false,
        );

        let mut writer = DiagnosticMakeWriter {
            state: Arc::clone(shared_sink_state()),
        }
        .make_writer();
        writeln!(
            writer,
            "INFO network failure connecting to https://user:secret@nas.local/track.flac"
        )
        .unwrap();
        writer.flush().unwrap();

        let report = generate_diagnostic_report(
            &cfg,
            Path::new(r"C:\Users\bob\AppData\Roaming\termwave\config.toml"),
        );
        let formatted = report.to_formatted_text();
        assert!(formatted.contains("Termwave Diagnostic Report"));
        assert!(formatted.contains("<USER_HOME>"));
        assert!(!formatted.contains(r"\bob"));
        assert!(!formatted.contains("secret"));
        assert!(formatted.contains("[REDACTED]@nas.local"));
    }

    #[test]
    fn redacts_bearer_headers_query_tokens_and_nested_errors_in_logs() {
        let err_chain = "http stream failed for https://media_user:TopSecret99@cdn.example.net:8443/album/01.flac?token=abc123&sig=deadbeef; headers: Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig, api_key=key_live_987654, Authorization: Basic dXNlcjpwYXNz";
        let redacted = redact_sensitive_text(err_chain);

        for secret in [
            "media_user",
            "TopSecret99",
            "abc123",
            "deadbeef",
            "eyJhbGciOiJIUzI1NiJ9",
            "key_live_987654",
            "dXNlcjpwYXNz",
        ] {
            assert!(
                !redacted.contains(secret),
                "secret '{secret}' leaked into redacted output: {redacted}"
            );
        }

        assert!(
            redacted.contains("https://[REDACTED]@cdn.example.net:8443/album/01.flac?[REDACTED]")
        );
        assert!(redacted.contains("Authorization: Bearer [REDACTED]"));
        assert!(redacted.contains("api_key=[REDACTED]"));
        assert!(redacted.contains("Authorization: Basic [REDACTED]"));
    }
}
