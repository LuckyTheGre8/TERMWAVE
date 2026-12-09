//! Blocking HTTP client construction, bounded retries, and `HttpTransferReader`.

use std::io::{ErrorKind, Read};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::redirect::Policy;

use super::config::{HttpClientConfig, RangeSupport, parse_content_range_start};
use super::recovery::{CancelSignal, HttpRecoveryStats, RecoveryPolicy};
use crate::audio::AudioError;

/// Reader wrapper around [`reqwest::blocking::Response`] that detects disconnects and
/// performs bounded HTTP `Range` resume when supported by the upstream server.
pub(super) struct HttpTransferReader {
    client: Client,
    parsed_url: reqwest::Url,
    basic_auth: Option<(String, Option<String>)>,
    response: Response,
    url: String,
    base_offset: u64,
    expected_content_length: Option<u64>,
    bytes_read: u64,
    range_support: RangeSupport,
    recovery: RecoveryPolicy,
    stats: Arc<HttpRecoveryStats>,
    cancel: Arc<CancelSignal>,
}

impl HttpTransferReader {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        client: Client,
        parsed_url: reqwest::Url,
        basic_auth: Option<(String, Option<String>)>,
        response: Response,
        url: &str,
        base_offset: u64,
        expected_content_length: Option<u64>,
        range_support: RangeSupport,
        recovery: RecoveryPolicy,
        stats: Arc<HttpRecoveryStats>,
        cancel: Arc<CancelSignal>,
    ) -> Self {
        Self {
            client,
            parsed_url,
            basic_auth,
            response,
            url: url.to_string(),
            base_offset,
            expected_content_length,
            bytes_read: 0,
            range_support,
            recovery,
            stats,
            cancel,
        }
    }

    /// Attempts bounded reconnection after a mid-stream network disconnect.
    ///
    /// Resumes from exact byte offset via `Range: bytes=<offset>-` when supported,
    /// or reconnects from the start for unbounded live streams. Never blocks
    /// indefinitely: enforces `max_retries`, `max_recovery_duration`, and `cancel`.
    fn try_recover(&mut self, cause: &str, cause_kind: ErrorKind) -> std::io::Result<()> {
        self.stats.disconnect_count.fetch_add(1, Ordering::AcqRel);
        let resume_offset = self.base_offset.saturating_add(self.bytes_read);

        if resume_offset > 0
            && self.expected_content_length.is_some()
            && !self.range_support.is_supported()
        {
            let msg = format!(
                "network disconnect for '{}' after {} bytes ({cause}); server does not support HTTP Range resume",
                self.url, resume_offset
            );
            self.stats.set_last_error(&msg);
            return Err(std::io::Error::new(cause_kind, msg));
        }

        if self.recovery.max_retries == 0 {
            let msg = format!(
                "network disconnect for '{}' at byte {resume_offset} ({cause}); automatic retries disabled",
                self.url
            );
            self.stats.set_last_error(&msg);
            return Err(std::io::Error::new(cause_kind, msg));
        }

        let deadline = Instant::now() + self.recovery.max_recovery_duration;
        let mut last_err_msg = cause.to_string();

        for attempt in 0..self.recovery.max_retries {
            if self.cancel.is_cancelled() {
                return Err(std::io::Error::new(
                    ErrorKind::BrokenPipe,
                    format!("HTTP transfer recovery cancelled for '{}'", self.url),
                ));
            }

            let now = Instant::now();
            if now >= deadline {
                break;
            }

            let wait = self
                .recovery
                .backoff_for_attempt(attempt)
                .min(deadline.saturating_duration_since(now));
            if !self.cancel.wait_unless_cancelled(wait) {
                return Err(std::io::Error::new(
                    ErrorKind::BrokenPipe,
                    format!("HTTP transfer recovery cancelled for '{}'", self.url),
                ));
            }

            self.stats.retry_attempts.fetch_add(1, Ordering::AcqRel);

            let mut req = build_get_request(
                &self.client,
                self.parsed_url.clone(),
                self.basic_auth.as_ref(),
            );
            if resume_offset > 0 && self.range_support.is_supported() {
                req = req.header(RANGE, format!("bytes={resume_offset}-"));
            }

            let resp = match req.send() {
                Ok(r) => r,
                Err(err) => {
                    last_err_msg = err.to_string();
                    self.stats.set_last_error(&last_err_msg);
                    continue;
                }
            };

            let status = resp.status();
            if resume_offset > 0 && self.range_support.is_supported() {
                if status == StatusCode::PARTIAL_CONTENT {
                    if let Some(cr_header) = resp
                        .headers()
                        .get(CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        && let Some(start) = parse_content_range_start(cr_header)
                        && start != resume_offset
                    {
                        last_err_msg = format!(
                            "HTTP Content-Range start {start} did not match resume offset {resume_offset}"
                        );
                        self.stats.set_last_error(&last_err_msg);
                        return Err(std::io::Error::new(ErrorKind::InvalidData, last_err_msg));
                    }
                    self.response = resp;
                    self.stats.successful_resumes.fetch_add(1, Ordering::AcqRel);
                    return Ok(());
                } else if status == StatusCode::OK {
                    let msg = format!(
                        "cannot resume HTTP transfer for '{}' at byte {resume_offset}: server ignored Range header and returned 200 OK",
                        self.url
                    );
                    self.stats.set_last_error(&msg);
                    return Err(std::io::Error::new(ErrorKind::Unsupported, msg));
                } else if is_transient_http_status(status) {
                    last_err_msg = format_http_status_error(status);
                    self.stats.set_last_error(&last_err_msg);
                    continue;
                } else {
                    let msg = format!(
                        "HTTP resume failed for '{}' at byte {resume_offset}: {}",
                        self.url,
                        format_http_status_error(status)
                    );
                    self.stats.set_last_error(&msg);
                    return Err(std::io::Error::other(msg));
                }
            } else if status.is_success() {
                self.response = resp;
                self.stats.successful_resumes.fetch_add(1, Ordering::AcqRel);
                return Ok(());
            } else if is_transient_http_status(status) {
                last_err_msg = format_http_status_error(status);
                self.stats.set_last_error(&last_err_msg);
                continue;
            } else {
                let msg = format!(
                    "HTTP reconnect failed for '{}': {}",
                    self.url,
                    format_http_status_error(status)
                );
                self.stats.set_last_error(&msg);
                return Err(std::io::Error::other(msg));
            }
        }

        let attempts = self.stats.retry_attempts.load(Ordering::Acquire);
        let msg = format!(
            "HTTP transfer recovery exhausted for '{}' at byte {resume_offset} after {attempts} attempt(s): {last_err_msg}",
            self.url
        );
        self.stats.set_last_error(&msg);
        Err(std::io::Error::new(cause_kind, msg))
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
                        let cause = format!(
                            "premature EOF after {} of {} bytes",
                            self.bytes_read, expected
                        );
                        self.try_recover(&cause, ErrorKind::UnexpectedEof)?;
                        continue;
                    }
                    return Ok(0);
                }
                Ok(n) => {
                    self.bytes_read = self.bytes_read.saturating_add(n as u64);
                    return Ok(n);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    let kind = err.kind();
                    let cause =
                        format!("stream read failed after {} bytes: {err}", self.bytes_read);
                    self.try_recover(&cause, kind)?;
                    continue;
                }
            }
        }
    }
}

pub(super) fn build_http_client(
    config: &HttpClientConfig,
    url: &str,
) -> Result<Client, AudioError> {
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

pub(super) fn is_transient_http_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

pub(super) fn build_get_request(
    client: &Client,
    url: reqwest::Url,
    basic_auth: Option<&(String, Option<String>)>,
) -> reqwest::blocking::RequestBuilder {
    let req = client.get(url);
    if let Some((user, pass)) = basic_auth {
        req.basic_auth(user, pass.as_deref())
    } else {
        req
    }
}

pub(super) fn send_with_bounded_retries(
    client: &Client,
    parsed_url: &reqwest::Url,
    raw_url: &str,
    basic_auth: Option<&(String, Option<String>)>,
    policy: &RecoveryPolicy,
    stats: &HttpRecoveryStats,
    cancel: &CancelSignal,
) -> Result<Response, AudioError> {
    let deadline = Instant::now() + policy.max_recovery_duration;
    let total_attempts = policy.max_retries.saturating_add(1);

    for attempt in 0..total_attempts {
        if cancel.is_cancelled() {
            return Err(AudioError::TransferInterrupted {
                url: raw_url.to_string(),
                reason: "HTTP stream open cancelled".to_string(),
            });
        }

        match build_get_request(client, parsed_url.clone(), basic_auth).send() {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    if attempt > 0 {
                        stats.successful_resumes.fetch_add(1, Ordering::AcqRel);
                    }
                    return Ok(resp);
                }
                if !is_transient_http_status(status) || attempt + 1 >= total_attempts {
                    let err = AudioError::HttpError {
                        url: raw_url.to_string(),
                        status: Some(status.as_u16()),
                        reason: if attempt > 0 {
                            format!(
                                "{} (after {} attempt(s))",
                                format_http_status_error(status),
                                attempt + 1
                            )
                        } else {
                            format_http_status_error(status)
                        },
                    };
                    tracing::error!(
                        url = %crate::logging::sanitize_url_for_log(raw_url),
                        status = status.as_u16(),
                        attempts = attempt + 1,
                        error = %crate::logging::redact_sensitive_text(&err.to_string()),
                        "HTTP audio stream request failed"
                    );
                    return Err(err);
                }
                tracing::warn!(
                    url = %crate::logging::sanitize_url_for_log(raw_url),
                    status = status.as_u16(),
                    attempt = attempt + 1,
                    "transient HTTP status received; retrying stream open"
                );
                stats.disconnect_count.fetch_add(1, Ordering::AcqRel);
                stats.set_last_error(format_http_status_error(status));
            }
            Err(err) => {
                let retryable = err.is_timeout() || err.is_connect();
                if !retryable || attempt + 1 >= total_attempts {
                    let mapped = map_reqwest_error(raw_url, err);
                    tracing::error!(
                        url = %crate::logging::sanitize_url_for_log(raw_url),
                        attempts = attempt + 1,
                        error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                        "network error opening HTTP audio stream"
                    );
                    return Err(mapped);
                }
                tracing::warn!(
                    url = %crate::logging::sanitize_url_for_log(raw_url),
                    attempt = attempt + 1,
                    error = %crate::logging::redact_sensitive_text(&err.to_string()),
                    "transient connection or timeout error opening stream; retrying"
                );
                stats.disconnect_count.fetch_add(1, Ordering::AcqRel);
                stats.set_last_error(err.to_string());
            }
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }
        stats.retry_attempts.fetch_add(1, Ordering::AcqRel);
        let backoff = policy
            .backoff_for_attempt(attempt)
            .min(deadline.saturating_duration_since(now));
        if !cancel.wait_unless_cancelled(backoff) {
            return Err(AudioError::TransferInterrupted {
                url: raw_url.to_string(),
                reason: "HTTP stream retry cancelled".to_string(),
            });
        }
    }

    Err(AudioError::NetworkTimeout {
        url: raw_url.to_string(),
        reason: format!(
            "exceeded network recovery budget ({:?}) opening stream",
            policy.max_recovery_duration
        ),
    })
}

pub(super) fn map_reqwest_error(url: &str, err: reqwest::Error) -> AudioError {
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

pub(super) fn format_http_status_error(status: StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("HTTP {} ({reason})", status.as_u16()),
        None => format!("HTTP {}", status.as_u16()),
    }
}
