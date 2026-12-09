//! HTTP client configuration, URL validation, and stream response metadata.

use std::fmt;
use std::time::Duration;

use reqwest::blocking::Response;
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_TYPE};

use super::recovery::RecoveryPolicy;
use crate::audio::AudioError;
use crate::audio::buffer::StreamBufferConfig;
use crate::audio::source::SourceCapabilities;

/// Default TCP/TLS connection establishment timeout (`10 seconds`).
pub const DEFAULT_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default idle socket read timeout (`10 seconds`) to prevent indefinite blocking.
pub const DEFAULT_HTTP_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Default maximum HTTP redirect hops followed when opening a stream.
pub const DEFAULT_HTTP_MAX_REDIRECTS: usize = 10;

/// Default HTTP `User-Agent` header sent by Termwave.
pub const DEFAULT_HTTP_USER_AGENT: &str = concat!("termwave/", env!("CARGO_PKG_VERSION"));

/// Configuration options for opening an [`super::HttpStreamSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfig {
    /// Maximum duration allowed to establish the TCP/TLS connection.
    pub connect_timeout: Duration,
    /// Optional idle socket read timeout to prevent indefinite blocking on stalled transfers.
    pub read_timeout: Option<Duration>,
    /// Optional overall request/response timeout (typically `None` for long-running streams).
    pub request_timeout: Option<Duration>,
    /// `User-Agent` header value sent on HTTP/HTTPS requests.
    pub user_agent: String,
    /// Maximum number of HTTP redirects to follow.
    pub max_redirects: usize,
    /// Bounded streaming buffer configuration used to decouple network reads.
    pub buffer_config: StreamBufferConfig,
    /// Bounded retry and resume policy for transient network failures.
    pub recovery: RecoveryPolicy,
    /// Optional HTTP Basic authentication credentials `(username, password)`.
    pub basic_auth: Option<(String, Option<String>)>,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        // Use a compact 8 KiB prebuffer for HTTP streams so progressive FLAC decoding
        // begins as soon as the container header and initial audio frames arrive.
        let buffer_config = StreamBufferConfig {
            prebuffer_bytes: 8 * 1024,
            ..Default::default()
        };
        Self {
            connect_timeout: DEFAULT_HTTP_CONNECT_TIMEOUT,
            read_timeout: Some(DEFAULT_HTTP_READ_TIMEOUT),
            request_timeout: None,
            user_agent: DEFAULT_HTTP_USER_AGENT.to_string(),
            max_redirects: DEFAULT_HTTP_MAX_REDIRECTS,
            buffer_config,
            recovery: RecoveryPolicy::default(),
            basic_auth: None,
        }
    }
}

impl HttpClientConfig {
    /// Sets the connection timeout.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Sets the idle socket read timeout.
    pub fn with_read_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.read_timeout = timeout;
        self
    }

    /// Sets an overall request timeout.
    pub fn with_request_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Sets the `User-Agent` header value.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Sets the streaming ring buffer configuration.
    pub fn with_buffer_config(mut self, buffer_config: StreamBufferConfig) -> Self {
        self.buffer_config = buffer_config;
        self
    }

    /// Sets the bounded network recovery policy.
    pub fn with_recovery_policy(mut self, recovery: RecoveryPolicy) -> Self {
        self.recovery = recovery;
        self
    }

    /// Sets optional HTTP Basic authentication credentials `(username, password)`.
    pub fn with_basic_auth(
        mut self,
        username: impl Into<String>,
        password: Option<String>,
    ) -> Self {
        self.basic_auth = Some((username.into(), password));
        self
    }
}

/// Validates that `raw_url` is a well-formed `http://` or `https://` URL with a host.
pub fn validate_http_url(raw_url: &str) -> Result<reqwest::Url, AudioError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(AudioError::InvalidUrl {
            url: raw_url.to_string(),
            reason: "URL cannot be empty".to_string(),
        });
    }

    let parsed = reqwest::Url::parse(trimmed).map_err(|err| AudioError::InvalidUrl {
        url: raw_url.to_string(),
        reason: err.to_string(),
    })?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(AudioError::InvalidUrl {
                url: raw_url.to_string(),
                reason: format!("unsupported URL scheme '{other}' (expected http or https)"),
            });
        }
    }

    if !parsed.has_host() {
        return Err(AudioError::InvalidUrl {
            url: raw_url.to_string(),
            reason: "URL must include a valid host".to_string(),
        });
    }

    Ok(parsed)
}

/// Server support level for HTTP byte-range (`Range: bytes=...`) requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RangeSupport {
    /// Server advertises byte-range support (`Accept-Ranges: bytes`) with known `Content-Length`.
    Supported,
    /// Server does not support byte ranges (`Accept-Ranges: none`/absent) or stream length is unknown.
    #[default]
    Unsupported,
}

impl RangeSupport {
    /// Returns `true` when HTTP byte-range seeking is supported.
    pub fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    /// Returns a user-facing indicator label describing range-seeking capability.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Supported => "Seekable (HTTP Range)",
            Self::Unsupported => "Non-Seekable (Live / No Range)",
        }
    }
}

impl fmt::Display for RangeSupport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_label())
    }
}

/// Metadata extracted from an HTTP/HTTPS audio stream response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpStreamMetadata {
    /// Final resolved stream URL (after any redirects).
    pub url: String,
    /// HTTP status code returned by the server (e.g. `200`).
    pub status: u16,
    /// Total stream byte length from `Content-Length`, if provided.
    pub content_length: Option<u64>,
    /// MIME type from `Content-Type`, if provided (e.g. `"audio/flac"`).
    pub content_type: Option<String>,
    /// Whether the server advertised `Accept-Ranges: bytes`.
    pub accept_ranges: bool,
    /// Optional stream/station name from `icy-name` header.
    pub icy_name: Option<String>,
}

impl HttpStreamMetadata {
    /// Extracts stream metadata from a successful HTTP response.
    pub(super) fn from_response(response: &Response) -> Self {
        let headers = response.headers();
        let content_length = response.content_length().or_else(|| {
            headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
        });

        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let accept_ranges = headers
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));

        let icy_name = headers
            .get("icy-name")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Self {
            url: response.url().to_string(),
            status: response.status().as_u16(),
            content_length,
            content_type,
            accept_ranges,
            icy_name,
        }
    }

    /// Infers a Symphonia container format hint from `Content-Type` or URL path extension.
    pub fn format_hint(&self) -> Option<String> {
        if let Some(ct) = &self.content_type {
            match ct.as_str() {
                "audio/flac" | "audio/x-flac" | "application/x-flac" => {
                    return Some("flac".to_string());
                }
                "audio/mpeg" | "audio/mp3" => return Some("mp3".to_string()),
                "audio/ogg" | "application/ogg" => return Some("ogg".to_string()),
                "audio/wav" | "audio/x-wav" | "audio/wave" => return Some("wav".to_string()),
                "audio/aac" | "audio/mp4" => return Some("aac".to_string()),
                _ => {}
            }
        }

        if let Ok(parsed) = reqwest::Url::parse(&self.url)
            && let Some(ext) = std::path::Path::new(parsed.path())
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
            && !ext.is_empty()
        {
            return Some(ext);
        }

        Some("flac".to_string())
    }

    /// Returns explicit HTTP byte-range seeking support status.
    ///
    /// Returns [`RangeSupport::Supported`] only when the server advertised
    /// `Accept-Ranges: bytes` and provided a known `Content-Length`.
    pub fn range_support(&self) -> RangeSupport {
        if self.accept_ranges && self.content_length.is_some() {
            RangeSupport::Supported
        } else {
            RangeSupport::Unsupported
        }
    }

    /// Builds [`SourceCapabilities`] describing this HTTP stream.
    pub fn to_capabilities(&self) -> SourceCapabilities {
        let mut caps = SourceCapabilities::streaming();
        if let Some(len) = self.content_length {
            caps = caps.with_content_length(len);
        }
        if let Some(ct) = &self.content_type {
            caps = caps.with_mime_type(ct.clone());
        }
        if let Some(hint) = self.format_hint() {
            caps = caps.with_format_hint(hint);
        }
        if let Some(title) = &self.icy_name {
            caps = caps.with_stream_title(title.clone());
        }
        caps.seekable(self.range_support().is_supported())
    }
}

pub(super) fn parse_content_range_start(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let rest = trimmed.strip_prefix("bytes")?.trim();
    let (range_part, _) = rest.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

pub(super) fn parse_content_range_total(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let rest = trimmed.strip_prefix("bytes")?.trim();
    let (_, total_str) = rest.split_once('/')?;
    total_str.trim().parse::<u64>().ok()
}
