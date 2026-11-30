//! HTTP and HTTPS audio stream source powered by `reqwest`.
//!
//! Connects remote HTTP/HTTPS endpoints to the bounded [`BufferedStreamSource`]
//! architecture so network retrieval runs on a dedicated background thread,
//! strictly isolated from audio decoding and real-time audio callbacks.

use std::fmt;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::thread::JoinHandle;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::redirect::Policy;
use symphonia::core::io::MediaSource;

use super::AudioError;
use super::buffer::{BufferStatus, BufferedStreamSource, StreamBufferConfig};
use super::decoder::FlacDecoder;
use super::source::{
    AudioSource, SourceCapabilities, SourceDescriptor, SourceKind, SourceLifecycleState,
};

/// Default TCP/TLS connection establishment timeout (`10 seconds`).
pub const DEFAULT_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default maximum HTTP redirect hops followed when opening a stream.
pub const DEFAULT_HTTP_MAX_REDIRECTS: usize = 10;

/// Default HTTP `User-Agent` header sent by Termwave.
pub const DEFAULT_HTTP_USER_AGENT: &str = concat!("termwave/", env!("CARGO_PKG_VERSION"));

/// Configuration options for opening an [`HttpStreamSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfig {
    /// Maximum duration allowed to establish the TCP/TLS connection.
    pub connect_timeout: Duration,
    /// Optional overall request/response timeout (typically `None` for long-running streams).
    pub request_timeout: Option<Duration>,
    /// `User-Agent` header value sent on HTTP/HTTPS requests.
    pub user_agent: String,
    /// Maximum number of HTTP redirects to follow.
    pub max_redirects: usize,
    /// Bounded streaming buffer configuration used to decouple network reads.
    pub buffer_config: StreamBufferConfig,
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
            request_timeout: None,
            user_agent: DEFAULT_HTTP_USER_AGENT.to_string(),
            max_redirects: DEFAULT_HTTP_MAX_REDIRECTS,
            buffer_config,
        }
    }
}

impl HttpClientConfig {
    /// Sets the connection timeout.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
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
    fn from_response(response: &Response) -> Self {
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

/// Reader wrapper around [`reqwest::blocking::Response`] that detects interrupted or truncated transfers.
struct HttpTransferReader {
    response: Response,
    url: String,
    expected_content_length: Option<u64>,
    bytes_read: u64,
}

impl HttpTransferReader {
    fn new(response: Response, metadata: &HttpStreamMetadata) -> Self {
        Self::with_expected_length(response, &metadata.url, metadata.content_length)
    }

    fn with_expected_length(
        response: Response,
        url: &str,
        expected_content_length: Option<u64>,
    ) -> Self {
        Self {
            response,
            url: url.to_string(),
            expected_content_length,
            bytes_read: 0,
        }
    }
}

impl Read for HttpTransferReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.response.read(buf) {
                Ok(0) => {
                    if let Some(expected) = self.expected_content_length
                        && self.bytes_read < expected
                    {
                        return Err(std::io::Error::new(
                            ErrorKind::UnexpectedEof,
                            format!(
                                "interrupted HTTP transfer for '{}': received {} of {} bytes",
                                self.url, self.bytes_read, expected
                            ),
                        ));
                    }
                    return Ok(0);
                }
                Ok(n) => {
                    self.bytes_read = self.bytes_read.saturating_add(n as u64);
                    return Ok(n);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "HTTP stream transfer error for '{}' after {} bytes: {}",
                            self.url, self.bytes_read, err
                        ),
                    ));
                }
            }
        }
    }
}

/// Remote HTTP/HTTPS audio stream implementing [`AudioSource`].
///
/// Retrieves audio data via `reqwest` on a background producer thread into a
/// bounded [`BufferedStreamSource`], isolating network latency from audio decoding
/// and real-time playback callbacks. Supports HTTP `Range` seeking when the server
/// advertises `Accept-Ranges: bytes` with a known `Content-Length`.
#[derive(Debug)]
pub struct HttpStreamSource {
    client: Client,
    parsed_url: reqwest::Url,
    config: HttpClientConfig,
    buffered: BufferedStreamSource,
    metadata: HttpStreamMetadata,
    producer_handle: Option<JoinHandle<()>>,
    byte_pos: u64,
    eof_after_seek: bool,
    range_seek_count: u64,
}

impl HttpStreamSource {
    /// Opens an HTTP or HTTPS audio stream using default [`HttpClientConfig`].
    pub fn open(url: &str) -> Result<Self, AudioError> {
        Self::open_with_config(url, HttpClientConfig::default())
    }

    /// Opens an HTTP or HTTPS audio stream with explicit client and buffer configuration.
    pub fn open_with_config(url: &str, config: HttpClientConfig) -> Result<Self, AudioError> {
        let parsed_url = validate_http_url(url)?;
        config.buffer_config.validate()?;

        let client = build_http_client(&config, url)?;
        let response = client
            .get(parsed_url.clone())
            .send()
            .map_err(|err| map_reqwest_error(url, err))?;

        let status = response.status();
        if !status.is_success() {
            return Err(AudioError::HttpError {
                url: url.to_string(),
                status: Some(status.as_u16()),
                reason: format_http_status_error(status),
            });
        }

        let final_url = response.url().clone();
        let metadata = HttpStreamMetadata::from_response(&response);
        let capabilities = metadata.to_capabilities();
        let transfer_reader = HttpTransferReader::new(response, &metadata);

        let (buffered, producer_handle) = BufferedStreamSource::from_reader(
            metadata.url.clone(),
            SourceKind::HttpStream,
            transfer_reader,
            capabilities,
            config.buffer_config,
        )?;

        Ok(Self {
            client,
            parsed_url: final_url,
            config,
            buffered,
            metadata,
            producer_handle: Some(producer_handle),
            byte_pos: 0,
            eof_after_seek: false,
            range_seek_count: 0,
        })
    }

    /// Returns extracted HTTP response metadata.
    pub fn metadata(&self) -> &HttpStreamMetadata {
        &self.metadata
    }

    /// Returns current streaming ring buffer health and underrun metrics.
    pub fn buffer_status(&self) -> BufferStatus {
        self.buffered.buffer_status()
    }

    /// Returns the resolved stream URL.
    pub fn url(&self) -> &str {
        &self.metadata.url
    }

    /// Returns `Content-Length` in bytes, if reported by the server.
    pub fn content_length(&self) -> Option<u64> {
        self.metadata.content_length
    }

    /// Returns `Content-Type` MIME type, if reported by the server.
    pub fn content_type(&self) -> Option<&str> {
        self.metadata.content_type.as_deref()
    }

    /// Returns `true` if the server advertised `Accept-Ranges: bytes`.
    pub fn accepts_byte_ranges(&self) -> bool {
        self.metadata.accept_ranges
    }

    /// Returns whether HTTP byte-range seeking is supported on this endpoint.
    pub fn range_support(&self) -> RangeSupport {
        self.metadata.range_support()
    }

    /// Returns a clear human-readable indicator describing seeking capabilities.
    pub fn seek_capability_label(&self) -> &'static str {
        self.metadata.range_support().as_label()
    }

    /// Returns the current logical byte offset within the remote stream.
    pub fn byte_position(&self) -> u64 {
        self.byte_pos
    }

    /// Returns the number of HTTP `Range` requests issued by seeking operations.
    pub fn range_seek_count(&self) -> u64 {
        self.range_seek_count
    }

    /// Actively probes whether the server honors `Range: bytes=0-0` requests.
    pub fn probe_range_support(&self) -> Result<RangeSupport, AudioError> {
        let response = self
            .client
            .get(self.parsed_url.clone())
            .header(RANGE, "bytes=0-0")
            .send()
            .map_err(|err| map_reqwest_error(&self.metadata.url, err))?;

        let status = response.status();
        if status == StatusCode::PARTIAL_CONTENT {
            let has_total = self.metadata.content_length.is_some()
                || response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total)
                    .is_some();
            if has_total {
                return Ok(RangeSupport::Supported);
            }
        }

        if !status.is_success() {
            return Err(AudioError::HttpError {
                url: self.metadata.url.clone(),
                status: Some(status.as_u16()),
                reason: format_http_status_error(status),
            });
        }

        Ok(RangeSupport::Unsupported)
    }

    fn perform_range_seek(&mut self, target: u64, total_len: u64) -> std::io::Result<()> {
        let range_header = format!("bytes={target}-");
        let response = self
            .client
            .get(self.parsed_url.clone())
            .header(RANGE, range_header)
            .send()
            .map_err(|err| {
                let kind = if err.is_timeout() {
                    ErrorKind::TimedOut
                } else {
                    ErrorKind::Other
                };
                std::io::Error::new(
                    kind,
                    format!(
                        "HTTP range seek request failed for '{}' at byte {target}: {err}",
                        self.metadata.url
                    ),
                )
            })?;

        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("HTTP 416 Range Not Satisfiable at byte {target}"),
            ));
        }
        if status == StatusCode::OK && target > 0 {
            return Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "HTTP server ignored Range header and returned 200 OK",
            ));
        }
        if status != StatusCode::PARTIAL_CONTENT && status != StatusCode::OK {
            return Err(std::io::Error::other(format_http_status_error(status)));
        }

        if status == StatusCode::PARTIAL_CONTENT
            && let Some(cr_header) = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            && let Some(start) = parse_content_range_start(cr_header)
            && start != target
        {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "HTTP Content-Range start {start} did not match requested byte offset {target}"
                ),
            ));
        }

        // Cleanly stop previous background producer before installing the new ranged stream.
        let _ = self.buffered.close();
        if let Some(handle) = self.producer_handle.take() {
            let _ = handle.join();
        }

        let expected_remaining = total_len.saturating_sub(target);
        let capabilities = self.metadata.to_capabilities();
        let transfer_reader = HttpTransferReader::with_expected_length(
            response,
            &self.metadata.url,
            Some(expected_remaining),
        );

        let (buffered, producer_handle) = BufferedStreamSource::from_reader(
            self.metadata.url.clone(),
            SourceKind::HttpStream,
            transfer_reader,
            capabilities,
            self.config.buffer_config,
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;

        self.buffered = buffered;
        self.producer_handle = Some(producer_handle);
        self.byte_pos = target;
        self.eof_after_seek = false;
        self.range_seek_count = self.range_seek_count.saturating_add(1);
        Ok(())
    }

    /// Connects this HTTP stream to [`FlacDecoder`] for progressive decoding and
    /// extracts merged stream/HTTP metadata without waiting for full download.
    pub fn into_decoder_and_metadata(
        self,
    ) -> Result<
        (
            FlacDecoder,
            crate::metadata::TrackMetadata,
            SourceDescriptor,
        ),
        AudioError,
    > {
        let descriptor = self.descriptor();
        let icy_name = self.metadata.icy_name.clone();
        let decoder = FlacDecoder::from_audio_source(Box::new(self))?;

        let availability = decoder.metadata_availability();
        if !availability.has_stream_properties {
            return Err(AudioError::DecodeError(
                "remote FLAC stream is missing required audio stream properties".to_string(),
            ));
        }

        let mut metadata = decoder.metadata().clone();
        if metadata.title.is_none() {
            metadata.title = icy_name;
        }

        Ok((decoder, metadata, descriptor))
    }
}

impl Read for HttpStreamSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.eof_after_seek {
            return Ok(0);
        }
        let n = self.buffered.read(buf)?;
        self.byte_pos = self.byte_pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for HttpStreamSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        if !self.metadata.range_support().is_supported() {
            return Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "HTTP server does not support byte-range seeking",
            ));
        }

        let total_len = self.metadata.content_length.ok_or_else(|| {
            std::io::Error::new(
                ErrorKind::Unsupported,
                "cannot seek HTTP stream with unknown Content-Length",
            )
        })?;

        let target_i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.byte_pos) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(total_len) + i128::from(delta),
        };

        if target_i128 < 0 {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "cannot seek before byte 0 of HTTP stream",
            ));
        }

        let target = target_i128 as u64;
        if target == self.byte_pos && !self.eof_after_seek {
            return Ok(self.byte_pos);
        }

        if target >= total_len {
            let _ = self.buffered.close();
            if let Some(handle) = self.producer_handle.take() {
                let _ = handle.join();
            }
            self.byte_pos = total_len;
            self.eof_after_seek = true;
            return Ok(total_len);
        }

        self.perform_range_seek(target, total_len)?;
        Ok(target)
    }
}

impl MediaSource for HttpStreamSource {
    fn is_seekable(&self) -> bool {
        self.buffered.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.buffered.byte_len()
    }
}

impl AudioSource for HttpStreamSource {
    fn source_id(&self) -> &str {
        self.buffered.source_id()
    }

    fn kind(&self) -> SourceKind {
        SourceKind::HttpStream
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.buffered.capabilities()
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        self.buffered.lifecycle_state()
    }

    fn display_name(&self) -> String {
        self.metadata
            .icy_name
            .clone()
            .unwrap_or_else(|| self.metadata.url.clone())
    }

    fn close(&mut self) -> Result<(), AudioError> {
        self.buffered.close()?;
        if let Some(handle) = self.producer_handle.take() {
            let _ = handle.join();
        }
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

fn build_http_client(config: &HttpClientConfig, url: &str) -> Result<Client, AudioError> {
    let mut builder = Client::builder()
        .connect_timeout(config.connect_timeout)
        .user_agent(&config.user_agent)
        .redirect(Policy::limited(config.max_redirects));

    if let Some(timeout) = config.request_timeout {
        builder = builder.timeout(timeout);
    }

    builder.build().map_err(|err| AudioError::HttpError {
        url: url.to_string(),
        status: None,
        reason: format!("failed to initialize HTTP client: {err}"),
    })
}

fn map_reqwest_error(url: &str, err: reqwest::Error) -> AudioError {
    let status = err.status().map(|s| s.as_u16());
    if err.is_timeout() {
        return AudioError::NetworkTimeout {
            url: url.to_string(),
            reason: err.to_string(),
        };
    }
    if err.is_body() || err.is_decode() {
        return AudioError::TransferInterrupted {
            url: url.to_string(),
            reason: err.to_string(),
        };
    }
    AudioError::HttpError {
        url: url.to_string(),
        status,
        reason: err.to_string(),
    }
}

fn format_http_status_error(status: StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("HTTP {} ({reason})", status.as_u16()),
        None => format!("HTTP {}", status.as_u16()),
    }
}

fn parse_content_range_start(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let rest = trimmed.strip_prefix("bytes")?.trim();
    let (range_part, _) = rest.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let rest = trimmed.strip_prefix("bytes")?.trim();
    let (_, total_str) = rest.split_once('/')?;
    total_str.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::MIN_STREAM_BUFFER_BYTES;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    fn test_config() -> HttpClientConfig {
        HttpClientConfig::default()
            .with_connect_timeout(Duration::from_secs(2))
            .with_request_timeout(Some(Duration::from_secs(5)))
            .with_buffer_config(StreamBufferConfig {
                capacity_bytes: MIN_STREAM_BUFFER_BYTES,
                prebuffer_bytes: 1024,
                read_chunk_size: 1024,
                underrun_timeout_ms: 2_000,
            })
    }

    fn spawn_single_response_server(
        status_line: &'static str,
        headers: &'static str,
        body: Vec<u8>,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost port");
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0_u8; 1024];
                let _ = stream.read(&mut req_buf);
                let header = format!("{status_line}\r\n{headers}\r\n");
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/track.flac"), handle)
    }

    fn spawn_range_server(
        body: Vec<u8>,
        advertise_ranges: bool,
        ignore_range_header: bool,
    ) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind range server port");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut req_buf = [0_u8; 4096];
                        let n = stream.read(&mut req_buf).unwrap_or(0);
                        if n == 0 {
                            continue;
                        }
                        let req_str = String::from_utf8_lossy(&req_buf[..n]);
                        let range_line = req_str.lines().find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("range") {
                                Some(v.trim().to_string())
                            } else {
                                None
                            }
                        });

                        let total = body.len();
                        let accept_hdr = if advertise_ranges {
                            "Accept-Ranges: bytes\r\n"
                        } else {
                            "Accept-Ranges: none\r\n"
                        };

                        if let Some(range_val) = range_line
                            && !ignore_range_header
                            && let Some(spec) = range_val.strip_prefix("bytes=")
                        {
                            let (start_s, end_s) = spec.split_once('-').unwrap_or((spec, ""));
                            let start = start_s.trim().parse::<usize>().unwrap_or(0);
                            let end = if end_s.trim().is_empty() {
                                total.saturating_sub(1)
                            } else {
                                end_s
                                    .trim()
                                    .parse::<usize>()
                                    .unwrap_or(total.saturating_sub(1))
                                    .min(total.saturating_sub(1))
                            };

                            if start >= total || end < start {
                                let resp = format!(
                                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            } else {
                                let slice = &body[start..=end];
                                let resp = format!(
                                    "HTTP/1.1 206 Partial Content\r\n{accept_hdr}Content-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                                    slice.len()
                                );
                                let _ = stream.write_all(resp.as_bytes());
                                let _ = stream.write_all(slice);
                            }
                        } else {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\n{accept_hdr}Content-Length: {total}\r\nContent-Type: audio/flac\r\nicy-name: Range Test Radio\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&body);
                        }
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        (format!("http://{addr}/stream.flac"), stop, handle)
    }

    #[test]
    fn validates_http_and_https_urls_and_rejects_invalid_ones() {
        assert!(validate_http_url("http://example.com/stream.flac").is_ok());
        assert!(validate_http_url("https://cdn.example.com:8443/album/01.flac").is_ok());

        for bad in [
            "",
            "   ",
            "not a url",
            "ftp://example.com/file.flac",
            "file:///music/file.flac",
            "http://",
        ] {
            let err = validate_http_url(bad).unwrap_err();
            assert!(
                matches!(err, AudioError::InvalidUrl { .. }),
                "expected InvalidUrl for '{bad}', got {err:?}"
            );
        }
    }

    #[test]
    fn builds_https_client_configuration_cleanly() {
        let cfg = test_config();
        let client = build_http_client(&cfg, "https://example.com/stream.flac");
        assert!(client.is_ok());
    }

    #[test]
    fn retrieves_remote_flac_stream_and_decodes_cleanly() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let flac_bytes = std::fs::read(fixture).expect("read flac fixture");
        let expected_len = flac_bytes.len();
        let headers = Box::leak(
            format!(
                "Content-Length: {expected_len}\r\nContent-Type: audio/flac\r\nAccept-Ranges: bytes\r\nicy-name: Termwave Test Radio\r\nConnection: close\r\n"
            )
            .into_boxed_str(),
        );

        let (url, server) = spawn_single_response_server("HTTP/1.1 200 OK", headers, flac_bytes);

        let source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open HTTP source");
        assert_eq!(source.kind(), SourceKind::HttpStream);
        assert_eq!(source.content_length(), Some(expected_len as u64));
        assert_eq!(source.content_type(), Some("audio/flac"));
        assert!(source.accepts_byte_ranges());
        assert_eq!(source.range_support(), RangeSupport::Supported);
        assert_eq!(source.seek_capability_label(), "Seekable (HTTP Range)");
        assert_eq!(source.display_name(), "Termwave Test Radio");
        assert!(source.is_seekable());

        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("decode remote FLAC over HTTP");
        assert!(decoder.is_seekable());
        assert_eq!(decoder.stream_info().sample_rate, 44_100);
        assert_eq!(decoder.stream_info().channels, 2);

        let mut total_samples = 0_usize;
        while let Some(samples) = decoder.decode_next().expect("decode HTTP packet") {
            total_samples += samples.len();
        }
        assert_eq!(total_samples, 4_410 * 2);

        server.join().unwrap();
    }

    #[test]
    fn handles_server_without_range_support_cleanly() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let flac_bytes = std::fs::read(fixture).expect("read flac fixture");

        let (url, stop, server) = spawn_range_server(flac_bytes, false, false);

        let mut source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open non-range HTTP");
        assert!(!source.accepts_byte_ranges());
        assert_eq!(source.range_support(), RangeSupport::Unsupported);
        assert_eq!(
            source.seek_capability_label(),
            "Non-Seekable (Live / No Range)"
        );
        assert!(!source.is_seekable());
        assert_eq!(
            source.capabilities().seek_indicator(),
            "Non-Seekable (Stream)"
        );

        let seek_err = source.seek(SeekFrom::Start(0)).unwrap_err();
        assert_eq!(seek_err.kind(), ErrorKind::Unsupported);

        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("decode non-range HTTP FLAC");
        assert!(!decoder.is_seekable());
        assert!(matches!(
            decoder.seek(Duration::from_millis(10)),
            Err(AudioError::SeekUnsupported(_))
        ));

        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn performs_http_range_seeking_and_decoder_time_seeking() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_192000_stereo.flac");
        let flac_bytes = std::fs::read(fixture).expect("read flac fixture");
        let total_len = flac_bytes.len() as u64;

        let (url, stop, server) = spawn_range_server(flac_bytes.clone(), true, false);

        let mut source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open range HTTP");
        assert!(source.is_seekable());
        assert_eq!(source.range_support(), RangeSupport::Supported);
        assert_eq!(source.capabilities().seek_indicator(), "Seekable (Range)");
        assert_eq!(
            source.probe_range_support().unwrap(),
            RangeSupport::Supported
        );

        // Byte-level seek backward/forward across Start/Current/End
        let mut head = [0_u8; 4];
        source.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"fLaC");
        assert_eq!(source.byte_position(), 4);

        let seek_mid = source.seek(SeekFrom::Start(128)).unwrap();
        assert_eq!(seek_mid, 128);
        assert!(source.range_seek_count() >= 1);

        let mut at_mid = [0_u8; 16];
        source.read_exact(&mut at_mid).unwrap();
        assert_eq!(&at_mid, &flac_bytes[128..144]);

        let seek_end = source.seek(SeekFrom::End(-8)).unwrap();
        assert_eq!(seek_end, total_len - 8);
        let mut tail = [0_u8; 8];
        source.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, &flac_bytes[flac_bytes.len() - 8..]);

        // Negative seek returns InvalidInput
        let neg_err = source.seek(SeekFrom::Start(0)).map(|_| {
            source
                .seek(SeekFrom::Current(-10))
                .expect_err("negative seek must fail")
        });
        assert_eq!(neg_err.unwrap().kind(), ErrorKind::InvalidInput);

        // Decoder timestamp seeking over HTTP Range requests
        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("open decoder on range-seekable HTTP source");
        assert!(decoder.is_seekable());
        let landed = decoder
            .seek(Duration::from_millis(50))
            .expect("HTTP Range timestamp seek succeeds");
        assert!(
            landed >= Duration::from_millis(45) && landed <= Duration::from_millis(55),
            "unexpected HTTP seek position: {landed:?}"
        );

        let mut after_seek_samples = 0_usize;
        while let Some(samples) = decoder.decode_next().unwrap() {
            after_seek_samples += samples.len();
        }
        assert!(after_seek_samples > 0);
        assert!(after_seek_samples < 19_200 * 2);

        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn handles_server_ignoring_range_header_with_200_ok() {
        let data = vec![0x33_u8; 1024];
        let (url, stop, server) = spawn_range_server(data, true, true);

        let mut source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open HTTP source");
        assert!(source.is_seekable());

        // Seeking to non-zero offset when server returns 200 OK instead of 206 must fail cleanly
        let err = source.seek(SeekFrom::Start(256)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);

        source.close().unwrap();
        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn handles_http_error_status_codes() {
        let (url, server) = spawn_single_response_server(
            "HTTP/1.1 404 Not Found",
            "Content-Length: 9\r\nConnection: close\r\n",
            b"Not Found".to_vec(),
        );

        let err = HttpStreamSource::open_with_config(&url, test_config()).unwrap_err();
        assert!(
            matches!(
                err,
                AudioError::HttpError {
                    status: Some(404),
                    ..
                }
            ),
            "expected HttpError(404), got {err:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn handles_connection_and_response_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stall port");
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        let server = thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                // Hold the TCP connection open without writing HTTP headers until client times out.
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            }
        });

        let url = format!("http://{addr}/stalled.flac");
        let cfg = test_config().with_request_timeout(Some(Duration::from_millis(120)));
        let err = HttpStreamSource::open_with_config(&url, cfg).unwrap_err();
        assert!(
            matches!(err, AudioError::NetworkTimeout { .. }),
            "expected NetworkTimeout, got {err:?}"
        );

        let _ = done_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn detects_interrupted_http_transfers() {
        // Advertise 2048 bytes, but drop connection after only 128 bytes.
        let (url, server) = spawn_single_response_server(
            "HTTP/1.1 200 OK",
            "Content-Length: 2048\r\nContent-Type: audio/flac\r\nConnection: close\r\n",
            vec![0x55_u8; 128],
        );

        let mut source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open HTTP source");
        let mut out = Vec::new();
        let err = source.read_to_end(&mut out).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof),
            "expected BrokenPipe or UnexpectedEof, got {err:?}"
        );
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Failed);

        source.close().unwrap();
        server.join().unwrap();
    }
}
