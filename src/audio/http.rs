//! HTTP and HTTPS audio stream source powered by `reqwest`.
//!
//! Connects remote HTTP/HTTPS endpoints to the bounded [`BufferedStreamSource`]
//! architecture so network retrieval runs on a dedicated background thread,
//! strictly isolated from audio decoding and real-time audio callbacks.

use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::thread::JoinHandle;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_TYPE};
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
        caps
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
        Self {
            response,
            url: metadata.url.clone(),
            expected_content_length: metadata.content_length,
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
/// and real-time playback callbacks.
#[derive(Debug)]
pub struct HttpStreamSource {
    buffered: BufferedStreamSource,
    metadata: HttpStreamMetadata,
    producer_handle: Option<JoinHandle<()>>,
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
            .get(parsed_url)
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
            buffered,
            metadata,
            producer_handle: Some(producer_handle),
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
        self.buffered.read(buf)
    }
}

impl Seek for HttpStreamSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.buffered.seek(pos)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::MIN_STREAM_BUFFER_BYTES;
    use std::io::Write as _;
    use std::net::TcpListener;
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

        let mut source =
            HttpStreamSource::open_with_config(&url, test_config()).expect("open HTTP source");
        assert_eq!(source.kind(), SourceKind::HttpStream);
        assert_eq!(source.content_length(), Some(expected_len as u64));
        assert_eq!(source.content_type(), Some("audio/flac"));
        assert!(source.accepts_byte_ranges());
        assert_eq!(source.display_name(), "Termwave Test Radio");
        assert!(!source.is_seekable());

        // Seeking is unsupported in Phase 44 progressive HTTP streaming.
        let seek_err = source.seek(SeekFrom::Start(0)).unwrap_err();
        assert_eq!(seek_err.kind(), ErrorKind::Unsupported);

        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("decode remote FLAC over HTTP");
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
