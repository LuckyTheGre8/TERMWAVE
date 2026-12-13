//! HTTP and HTTPS audio stream source powered by `reqwest`.
//!
//! Connects remote HTTP/HTTPS endpoints to the bounded [`BufferedStreamSource`]
//! architecture so network retrieval runs on a dedicated background thread,
//! strictly isolated from audio decoding and real-time audio callbacks.

mod config;
mod reader;
mod recovery;

use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::thread::JoinHandle;

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_RANGE, RANGE};
use symphonia::core::io::MediaSource;

pub use config::{
    DEFAULT_HTTP_CONNECT_TIMEOUT, DEFAULT_HTTP_MAX_REDIRECTS, DEFAULT_HTTP_READ_TIMEOUT,
    DEFAULT_HTTP_USER_AGENT, HttpClientConfig, HttpStreamMetadata, RangeSupport, validate_http_url,
};
use config::{parse_content_range_start, parse_content_range_total};
use reader::{
    HttpTransferReader, build_get_request, build_http_client, format_http_status_error,
    map_reqwest_error, send_with_bounded_retries,
};
use recovery::{CancelSignal, HttpRecoveryStats};
pub use recovery::{DEFAULT_HTTP_MAX_RETRIES, RecoveryPolicy, RecoverySnapshot};

use crate::audio::AudioError;
use crate::audio::buffer::{BufferStatus, BufferedStreamSource, StreamBufferConsumer};
use crate::audio::decoder::FlacDecoder;
use crate::audio::source::{
    AudioSource, SourceCapabilities, SourceDescriptor, SourceKind, SourceLifecycleState,
};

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
    cancel_signal: Arc<CancelSignal>,
    recovery_stats: Arc<HttpRecoveryStats>,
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
    ///
    /// Applies bounded retries with exponential backoff on transient initial connection
    /// timeouts or `502`/`503`/`504`/`429` responses while failing fast on permanent client errors.
    pub fn open_with_config(url: &str, config: HttpClientConfig) -> Result<Self, AudioError> {
        let parsed_url = validate_http_url(url)?;
        config.buffer_config.validate()?;

        let client = build_http_client(&config, url)?;
        let recovery_stats = Arc::new(HttpRecoveryStats::default());
        let cancel_signal = Arc::new(CancelSignal::default());

        let response = send_with_bounded_retries(
            &client,
            &parsed_url,
            url,
            config.basic_auth.as_ref(),
            &config.recovery,
            &recovery_stats,
            &cancel_signal,
        )?;

        let final_url = response.url().clone();
        let metadata = HttpStreamMetadata::from_response(&response);
        let capabilities = metadata.to_capabilities();
        let transfer_reader = HttpTransferReader::new(
            client.clone(),
            final_url.clone(),
            config.basic_auth.clone(),
            response,
            &metadata.url,
            0,
            metadata.content_length,
            metadata.range_support(),
            config.recovery,
            Arc::clone(&recovery_stats),
            Arc::clone(&cancel_signal),
        );

        let mut effective_buf_cfg = config.buffer_config;
        if let Some(read_to) = config.read_timeout {
            let ms = u64::try_from(read_to.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            if effective_buf_cfg.underrun_timeout_ms == 0
                || ms < effective_buf_cfg.underrun_timeout_ms
            {
                effective_buf_cfg.underrun_timeout_ms = ms;
            }
        }

        let (buffered, producer_handle) = BufferedStreamSource::from_reader(
            metadata.url.clone(),
            SourceKind::HttpStream,
            transfer_reader,
            capabilities,
            effective_buf_cfg,
        )?;

        Ok(Self {
            client,
            parsed_url: final_url,
            config,
            buffered,
            metadata,
            producer_handle: Some(producer_handle),
            cancel_signal,
            recovery_stats,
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

    /// Returns a cloned consumer handle for observing live buffering/underrun states.
    pub fn buffer_consumer(&self) -> StreamBufferConsumer {
        self.buffered.buffer_consumer()
    }

    /// Returns a snapshot of network disconnect, retry, and resume recovery telemetry.
    pub fn recovery_snapshot(&self) -> RecoverySnapshot {
        self.recovery_stats.snapshot()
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
        let response = build_get_request(
            &self.client,
            self.parsed_url.clone(),
            self.config.basic_auth.as_ref(),
        )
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
        let response = build_get_request(
            &self.client,
            self.parsed_url.clone(),
            self.config.basic_auth.as_ref(),
        )
        .header(RANGE, range_header)
        .send()
        .map_err(|err| {
            let kind = if err.is_timeout() {
                ErrorKind::TimedOut
            } else {
                ErrorKind::Other
            };
            tracing::warn!(
                url = %crate::logging::sanitize_url_for_log(&self.metadata.url),
                target_byte = target,
                error = %crate::logging::redact_sensitive_text(&err.to_string()),
                "HTTP range seek request failed"
            );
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

        // Cleanly cancel any pending retry backoff and stop previous producer thread.
        self.cancel_signal.cancel();
        let _ = self.buffered.close();
        if let Some(handle) = self.producer_handle.take() {
            let _ = handle.join();
        }
        let next_cancel = Arc::new(CancelSignal::default());

        let expected_remaining = total_len.saturating_sub(target);
        let capabilities = self.metadata.to_capabilities();
        let transfer_reader = HttpTransferReader::new(
            self.client.clone(),
            self.parsed_url.clone(),
            self.config.basic_auth.clone(),
            response,
            &self.metadata.url,
            target,
            Some(expected_remaining),
            self.metadata.range_support(),
            self.config.recovery,
            Arc::clone(&self.recovery_stats),
            Arc::clone(&next_cancel),
        );

        let (buffered, producer_handle) = BufferedStreamSource::from_reader(
            self.metadata.url.clone(),
            SourceKind::HttpStream,
            transfer_reader,
            capabilities,
            self.config.buffer_config,
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;

        self.cancel_signal = next_cancel;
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
        self.cancel_signal.cancel();
        self.buffered.close()?;
        let _ = self.producer_handle.take();
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

impl Drop for HttpStreamSource {
    fn drop(&mut self) {
        self.cancel_signal.cancel();
        let _ = self.buffered.close();
        let _ = self.producer_handle.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::MIN_STREAM_BUFFER_BYTES;
    use crate::audio::buffer::StreamBufferConfig;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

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
        let cfg = test_config()
            .with_recovery_policy(RecoveryPolicy::disabled())
            .with_request_timeout(Some(Duration::from_millis(120)));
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

    #[test]
    fn recovers_from_mid_stream_disconnect_via_http_range_resume() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let flac_bytes = std::fs::read(fixture).expect("read flac fixture");
        let total = flac_bytes.len();
        let cutoff = 2048.min(total / 2);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind recovery server");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let server = thread::spawn(move || {
            let mut req_count = 0_usize;
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut req_buf = [0_u8; 4096];
                        let n = stream.read(&mut req_buf).unwrap_or(0);
                        if n == 0 {
                            continue;
                        }
                        req_count += 1;
                        let req_str = String::from_utf8_lossy(&req_buf[..n]);
                        let range_start = req_str.lines().find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("range") {
                                v.trim()
                                    .strip_prefix("bytes=")?
                                    .split_once('-')?
                                    .0
                                    .parse::<usize>()
                                    .ok()
                            } else {
                                None
                            }
                        });

                        if req_count == 1 && range_start.is_none() {
                            // First request: advertise full length + Accept-Ranges, drop mid-stream.
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&flac_bytes[..cutoff]);
                            let _ = stream.flush();
                        } else if let Some(start) = range_start {
                            let slice = &flac_bytes[start..];
                            let end = total.saturating_sub(1);
                            let resp = format!(
                                "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                                slice.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(slice);
                            let _ = stream.flush();
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let cfg = test_config().with_recovery_policy(RecoveryPolicy {
            max_retries: 3,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(40),
            max_recovery_duration: Duration::from_secs(3),
        });
        let url = format!("http://{addr}/recover.flac");
        let source = HttpStreamSource::open_with_config(&url, cfg).expect("open HTTP source");
        let recovery_stats = Arc::clone(&source.recovery_stats);

        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("decode recovered FLAC stream");
        let mut total_samples = 0_usize;
        while let Some(samples) = decoder.decode_next().expect("decode recovered frame") {
            total_samples += samples.len();
        }
        assert_eq!(total_samples, 4_410 * 2);

        let stats = recovery_stats.snapshot();
        assert!(stats.disconnect_count >= 1);
        assert!(stats.retry_attempts >= 1);
        assert!(stats.successful_resumes >= 1);

        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn retries_transient_503_errors_with_bounded_recovery_and_recovers() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let flac_bytes = std::fs::read(fixture).expect("read flac fixture");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind transient 503 port");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let server = thread::spawn(move || {
            let mut count = 0_usize;
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut req_buf = [0_u8; 1024];
                        let _ = stream.read(&mut req_buf);
                        count += 1;
                        if count == 1 {
                            let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nBusy";
                            let _ = stream.write_all(resp.as_bytes());
                        } else {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                                flac_bytes.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&flac_bytes);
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

        let cfg = test_config().with_recovery_policy(RecoveryPolicy {
            max_retries: 2,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(20),
            max_recovery_duration: Duration::from_secs(2),
        });
        let url = format!("http://{addr}/flaky.flac");
        let source = HttpStreamSource::open_with_config(&url, cfg)
            .expect("open should succeed after retry on 503");
        let stats = source.recovery_snapshot();
        assert_eq!(stats.disconnect_count, 1);
        assert_eq!(stats.retry_attempts, 1);
        assert_eq!(stats.successful_resumes, 1);

        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn exhausts_bounded_retries_without_indefinite_blocking_and_reports_useful_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind failing recovery port");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let server = thread::spawn(move || {
            let mut count = 0_usize;
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut req_buf = [0_u8; 1024];
                        let _ = stream.read(&mut req_buf);
                        count += 1;
                        if count == 1 {
                            let resp = "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&[0x11_u8; 256]);
                        } else {
                            let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nDown";
                            let _ = stream.write_all(resp.as_bytes());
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

        let cfg = test_config().with_recovery_policy(RecoveryPolicy {
            max_retries: 2,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(20),
            max_recovery_duration: Duration::from_secs(2),
        });
        let url = format!("http://{addr}/down.flac");
        let mut source =
            HttpStreamSource::open_with_config(&url, cfg).expect("open initial stream");

        let mut out = Vec::new();
        let err = source.read_to_end(&mut out).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("down.flac"), "missing URL in error: {msg}");
        assert!(msg.contains("256"), "missing byte offset in error: {msg}");
        assert!(
            msg.contains("2 attempt"),
            "missing retry count in error: {msg}"
        );
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Failed);

        stop.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn read_timeout_prevents_indefinite_blocking_on_stalled_body() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind body stall port");
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0_u8; 1024];
                let _ = stream.read(&mut req_buf);
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&[0x22_u8; 16]);
                let _ = stream.flush();
                // Hold the body open with no further bytes until test completes.
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            }
        });

        let cfg = test_config()
            .with_read_timeout(Some(Duration::from_millis(80)))
            .with_recovery_policy(RecoveryPolicy::disabled())
            .with_buffer_config(StreamBufferConfig {
                capacity_bytes: MIN_STREAM_BUFFER_BYTES,
                prebuffer_bytes: 0,
                read_chunk_size: 1024,
                underrun_timeout_ms: 500,
            });
        let url = format!("http://{addr}/stalled-body.flac");
        let mut source = HttpStreamSource::open_with_config(&url, cfg).expect("open HTTP headers");

        let mut out = Vec::new();
        let start = Instant::now();
        let err = source.read_to_end(&mut out).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(err.kind() == ErrorKind::BrokenPipe || err.kind() == ErrorKind::TimedOut);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Failed);

        let _ = done_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn streams_mp3_ogg_and_aiff_over_http_with_mime_probing_and_range_seeking() {
        let cases: &[(&str, &str, &str, &str)] = &[
            ("sine_vbr_44100_stereo.mp3", "audio/mpeg", "mp3", "MP3"),
            ("sine_44100_stereo.ogg", "audio/ogg", "ogg", "Vorbis"),
            ("sine_16bit_44100_stereo.aiff", "audio/aiff", "aiff", "PCM"),
        ];

        for (fixture_name, mime, expected_hint, expected_codec) in cases {
            let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("fixtures")
                .join(fixture_name);
            let payload = std::fs::read(fixture).expect("read codec fixture");
            let total = payload.len();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_srv = Arc::clone(&stop);

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind multi-codec HTTP port");
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let body_clone = payload.clone();
            let mime_str = mime.to_string();

            let server = thread::spawn(move || {
                while !stop_srv.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut buf = [0_u8; 4096];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                continue;
                            }
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let range_start = req
                                .lines()
                                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                                .and_then(|l| l.split_once("bytes="))
                                .and_then(|(_, r)| r.split_once('-'))
                                .and_then(|(s, _)| s.trim().parse::<usize>().ok());

                            if let Some(start) = range_start {
                                let start = start.min(body_clone.len().saturating_sub(1));
                                let end = body_clone.len().saturating_sub(1);
                                let slice = &body_clone[start..=end];
                                let hdr = format!(
                                    "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nContent-Type: {mime_str}\r\nConnection: close\r\n\r\n",
                                    slice.len()
                                );
                                let _ = stream.write_all(hdr.as_bytes());
                                let _ = stream.write_all(slice);
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: {mime_str}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(hdr.as_bytes());
                                let _ = stream.write_all(&body_clone);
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

            // Note: extensionless endpoint `/stream` relies solely on HTTP Content-Type probing!
            let url = format!("http://{addr}/stream");
            let source = HttpStreamSource::open_with_config(&url, test_config())
                .expect("open extensionless MIME-probed stream");
            let caps = source.capabilities();
            assert_eq!(caps.mime_type.as_deref(), Some(*mime));
            assert_eq!(caps.format_hint.as_deref(), Some(*expected_hint));
            assert!(caps.is_seekable);

            let mut decoder = FlacDecoder::from_audio_source(Box::new(source))
                .expect("decode remote multi-codec");
            assert_eq!(decoder.stream_info().codec, *expected_codec);
            let first = decoder.decode_next().unwrap().expect("initial chunk");
            assert!(!first.is_empty());

            let landed = decoder.seek(Duration::from_millis(120)).unwrap();
            assert!(landed <= Duration::from_millis(260));
            while decoder.decode_next().unwrap().is_some() {}

            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }
    }
}
