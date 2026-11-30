//! Bounded streaming buffer architecture.
//!
//! Decouples network or asynchronous stream producers from the audio decoder
//! and real-time audio callback. Provides a thread-safe, bounded byte ring
//! buffer with configurable capacity, prebuffering thresholds, partial-read
//! handling, backpressure, and explicit underrun detection.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use symphonia::core::io::MediaSource;

use super::AudioError;
use super::source::{AudioSource, SourceCapabilities, SourceKind, SourceLifecycleState};

/// Minimum allowed streaming ring buffer capacity (`16 KiB`).
pub const MIN_STREAM_BUFFER_BYTES: usize = 16 * 1024;

/// Default streaming ring buffer capacity (`2 MiB`).
pub const DEFAULT_STREAM_BUFFER_BYTES: usize = 2 * 1024 * 1024;

/// Maximum allowed streaming ring buffer capacity (`64 MiB`).
pub const MAX_STREAM_BUFFER_BYTES: usize = 64 * 1024 * 1024;

/// Default prebuffer threshold before decoding begins (`64 KiB`).
pub const DEFAULT_PREBUFFER_BYTES: usize = 64 * 1024;

/// Minimum allowed producer read chunk size (`1 KiB`).
pub const MIN_READ_CHUNK_BYTES: usize = 1024;

/// Default producer read chunk size (`16 KiB`).
pub const DEFAULT_READ_CHUNK_BYTES: usize = 16 * 1024;

/// Maximum allowed producer read chunk size (`1 MiB`).
pub const MAX_READ_CHUNK_BYTES: usize = 1024 * 1024;

/// Default underrun wait timeout in milliseconds (`15 seconds`).
pub const DEFAULT_UNDERRUN_TIMEOUT_MS: u64 = 15_000;

/// Configurable parameters for bounded audio stream buffering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamBufferConfig {
    /// Maximum bounded ring buffer capacity in bytes (`16 KiB..=64 MiB`).
    pub capacity_bytes: usize,
    /// Minimum bytes to buffer before starting playback (`0..=capacity_bytes`).
    pub prebuffer_bytes: usize,
    /// Chunk size used by background producer reads (`1 KiB..=1 MiB`).
    pub read_chunk_size: usize,
    /// Maximum wait duration in milliseconds during a buffer underrun (`0` = wait indefinitely).
    pub underrun_timeout_ms: u64,
}

impl Default for StreamBufferConfig {
    fn default() -> Self {
        Self {
            capacity_bytes: DEFAULT_STREAM_BUFFER_BYTES,
            prebuffer_bytes: DEFAULT_PREBUFFER_BYTES,
            read_chunk_size: DEFAULT_READ_CHUNK_BYTES,
            underrun_timeout_ms: DEFAULT_UNDERRUN_TIMEOUT_MS,
        }
    }
}

impl StreamBufferConfig {
    /// Creates a new configuration with explicit buffer capacity and default derived thresholds.
    pub fn with_capacity(capacity_bytes: usize) -> Self {
        let clamped_cap = capacity_bytes.clamp(MIN_STREAM_BUFFER_BYTES, MAX_STREAM_BUFFER_BYTES);
        Self {
            capacity_bytes: clamped_cap,
            prebuffer_bytes: DEFAULT_PREBUFFER_BYTES.min(clamped_cap),
            read_chunk_size: DEFAULT_READ_CHUNK_BYTES.min(clamped_cap),
            underrun_timeout_ms: DEFAULT_UNDERRUN_TIMEOUT_MS,
        }
    }

    /// Validates that all buffer parameters fall within safe operational bounds.
    pub fn validate(&self) -> Result<(), AudioError> {
        if !(MIN_STREAM_BUFFER_BYTES..=MAX_STREAM_BUFFER_BYTES).contains(&self.capacity_bytes) {
            return Err(AudioError::UnsupportedConfiguration(format!(
                "stream buffer capacity {} bytes must be between {} and {} bytes",
                self.capacity_bytes, MIN_STREAM_BUFFER_BYTES, MAX_STREAM_BUFFER_BYTES
            )));
        }
        if self.prebuffer_bytes > self.capacity_bytes {
            return Err(AudioError::UnsupportedConfiguration(format!(
                "prebuffer_bytes {} cannot exceed capacity_bytes {}",
                self.prebuffer_bytes, self.capacity_bytes
            )));
        }
        if !(MIN_READ_CHUNK_BYTES..=MAX_READ_CHUNK_BYTES).contains(&self.read_chunk_size) {
            return Err(AudioError::UnsupportedConfiguration(format!(
                "read_chunk_size {} bytes must be between {} and {} bytes",
                self.read_chunk_size, MIN_READ_CHUNK_BYTES, MAX_READ_CHUNK_BYTES
            )));
        }
        Ok(())
    }

    /// Returns a clamped copy guaranteed to pass [`Self::validate`].
    pub fn clamped(mut self) -> Self {
        self.capacity_bytes = self
            .capacity_bytes
            .clamp(MIN_STREAM_BUFFER_BYTES, MAX_STREAM_BUFFER_BYTES);
        self.prebuffer_bytes = self.prebuffer_bytes.min(self.capacity_bytes);
        self.read_chunk_size = self
            .read_chunk_size
            .clamp(MIN_READ_CHUNK_BYTES, MAX_READ_CHUNK_BYTES);
        self
    }

    /// Returns the underrun timeout as a [`Duration`], or `None` when configured to wait indefinitely.
    pub fn underrun_timeout(&self) -> Option<Duration> {
        if self.underrun_timeout_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(self.underrun_timeout_ms))
        }
    }
}

/// Point-in-time health and telemetry snapshot of a [`StreamBuffer`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BufferStatus {
    /// Bytes currently available to read in the ring buffer.
    pub buffered_bytes: usize,
    /// Maximum bounded capacity in bytes.
    pub capacity_bytes: usize,
    /// Cumulative bytes pushed into the buffer by the producer.
    pub total_bytes_written: u64,
    /// Cumulative bytes consumed from the buffer by the reader.
    pub total_bytes_read: u64,
    /// Number of buffer underrun events experienced by the reader.
    pub underrun_count: u64,
    /// Whether the producer signaled clean end-of-stream.
    pub eof_reached: bool,
    /// Whether the buffer has been closed.
    pub closed: bool,
    /// Whether the reader is currently blocked on an empty buffer waiting for data.
    pub is_underrun: bool,
    /// Error message recorded if the producer failed.
    pub producer_error: Option<String>,
}

impl BufferStatus {
    /// Returns the buffer fill ratio in `0.0..=1.0`.
    pub fn fill_ratio(&self) -> f32 {
        if self.capacity_bytes == 0 {
            return 0.0;
        }
        (self.buffered_bytes as f32 / self.capacity_bytes as f32).clamp(0.0, 1.0)
    }

    /// Returns the buffer fill percentage (`0..=100`).
    pub fn fill_percent(&self) -> u8 {
        (self.fill_ratio() * 100.0).round() as u8
    }

    /// Returns remaining writable capacity in bytes before backpressure blocks the producer.
    pub fn available_space(&self) -> usize {
        self.capacity_bytes.saturating_sub(self.buffered_bytes)
    }
}

#[derive(Debug)]
struct RingBufferState {
    buf: VecDeque<u8>,
    config: StreamBufferConfig,
    total_bytes_written: u64,
    total_bytes_read: u64,
    underrun_count: u64,
    eof: bool,
    closed: bool,
    currently_underrun: bool,
    error: Option<String>,
}

impl RingBufferState {
    fn snapshot(&self) -> BufferStatus {
        BufferStatus {
            buffered_bytes: self.buf.len(),
            capacity_bytes: self.config.capacity_bytes,
            total_bytes_written: self.total_bytes_written,
            total_bytes_read: self.total_bytes_read,
            underrun_count: self.underrun_count,
            eof_reached: self.eof,
            closed: self.closed,
            is_underrun: self.currently_underrun,
            producer_error: self.error.clone(),
        }
    }
}

#[derive(Debug)]
struct StreamBufferShared {
    state: Mutex<RingBufferState>,
    not_empty: Condvar,
    not_full: Condvar,
}

/// Thread-safe, bounded byte ring buffer for streaming audio sources.
///
/// Splits into a [`StreamBufferProducer`] (used by background network/I/O threads)
/// and a [`StreamBufferConsumer`] (used by the audio decoder thread).
#[derive(Debug, Clone)]
pub struct StreamBuffer {
    shared: Arc<StreamBufferShared>,
}

impl StreamBuffer {
    /// Creates a new bounded [`StreamBuffer`] with validated configuration.
    pub fn new(config: StreamBufferConfig) -> Result<Self, AudioError> {
        config.validate()?;
        let state = RingBufferState {
            buf: VecDeque::with_capacity(config.capacity_bytes),
            config,
            total_bytes_written: 0,
            total_bytes_read: 0,
            underrun_count: 0,
            eof: false,
            closed: false,
            currently_underrun: false,
            error: None,
        };
        Ok(Self {
            shared: Arc::new(StreamBufferShared {
                state: Mutex::new(state),
                not_empty: Condvar::new(),
                not_full: Condvar::new(),
            }),
        })
    }

    /// Creates a [`StreamBuffer`] using [`StreamBufferConfig::default`].
    pub fn with_defaults() -> Self {
        Self::new(StreamBufferConfig::default()).expect("default StreamBufferConfig is valid")
    }

    /// Splits this buffer into producer and consumer handles.
    pub fn split(self) -> (StreamBufferProducer, StreamBufferConsumer) {
        (
            StreamBufferProducer {
                shared: Arc::clone(&self.shared),
            },
            StreamBufferConsumer {
                shared: self.shared,
            },
        )
    }

    /// Returns a producer handle sharing this buffer.
    pub fn producer(&self) -> StreamBufferProducer {
        StreamBufferProducer {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Returns a consumer handle sharing this buffer.
    pub fn consumer(&self) -> StreamBufferConsumer {
        StreamBufferConsumer {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Returns a point-in-time snapshot of buffer metrics and state.
    pub fn status(&self) -> BufferStatus {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }
}

/// Producer handle pushing incoming stream bytes into a bounded [`StreamBuffer`].
#[derive(Debug, Clone)]
pub struct StreamBufferProducer {
    shared: Arc<StreamBufferShared>,
}

impl StreamBufferProducer {
    /// Writes up to `data.len()` bytes into the buffer, blocking if the buffer is full.
    ///
    /// Returns the number of bytes written (`0` if `data` is empty), or an error if the
    /// buffer was closed by the consumer.
    pub fn write_chunk(&self, data: &[u8]) -> Result<usize, AudioError> {
        if data.is_empty() {
            return Ok(0);
        }

        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());

        while guard.buf.len() >= guard.config.capacity_bytes && !guard.closed {
            guard = self
                .shared
                .not_full
                .wait(guard)
                .unwrap_or_else(|p| p.into_inner());
        }

        if guard.closed {
            return Err(AudioError::Io(std::io::Error::new(
                ErrorKind::BrokenPipe,
                "stream buffer closed by consumer",
            )));
        }

        let space = guard.config.capacity_bytes.saturating_sub(guard.buf.len());
        let to_write = data.len().min(space);
        guard.buf.extend(&data[..to_write]);
        guard.total_bytes_written = guard.total_bytes_written.saturating_add(to_write as u64);
        guard.currently_underrun = false;

        self.shared.not_empty.notify_all();
        Ok(to_write)
    }

    /// Writes the entire `data` slice into the buffer, looping across partial writes
    /// and applying backpressure when full.
    pub fn write_all(&self, mut data: &[u8]) -> Result<(), AudioError> {
        while !data.is_empty() {
            let written = self.write_chunk(data)?;
            if written == 0 {
                return Err(AudioError::Io(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "failed to write chunk into stream buffer",
                )));
            }
            data = &data[written..];
        }
        Ok(())
    }

    /// Attempts a non-blocking write into the buffer.
    ///
    /// Returns `Ok(0)` immediately if the buffer is currently full.
    pub fn try_write(&self, data: &[u8]) -> Result<usize, AudioError> {
        if data.is_empty() {
            return Ok(0);
        }

        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());

        if guard.closed {
            return Err(AudioError::Io(std::io::Error::new(
                ErrorKind::BrokenPipe,
                "stream buffer closed by consumer",
            )));
        }

        let space = guard.config.capacity_bytes.saturating_sub(guard.buf.len());
        if space == 0 {
            return Ok(0);
        }

        let to_write = data.len().min(space);
        guard.buf.extend(&data[..to_write]);
        guard.total_bytes_written = guard.total_bytes_written.saturating_add(to_write as u64);
        guard.currently_underrun = false;

        self.shared.not_empty.notify_all();
        Ok(to_write)
    }

    /// Signals that the upstream source reached clean end-of-stream.
    pub fn finish_eof(&self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.eof = true;
        guard.currently_underrun = false;
        self.shared.not_empty.notify_all();
    }

    /// Records a fatal producer/network error and wakes any waiting reader.
    pub fn fail(&self, reason: impl Into<String>) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.error = Some(reason.into());
        guard.currently_underrun = false;
        self.shared.not_empty.notify_all();
        self.shared.not_full.notify_all();
    }

    /// Explicitly closes the buffer.
    pub fn close(&self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.closed = true;
        guard.currently_underrun = false;
        self.shared.not_empty.notify_all();
        self.shared.not_full.notify_all();
    }

    /// Returns a point-in-time snapshot of buffer metrics.
    pub fn status(&self) -> BufferStatus {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }
}

/// Consumer handle reading buffered bytes for audio decoding.
#[derive(Debug, Clone)]
pub struct StreamBufferConsumer {
    shared: Arc<StreamBufferShared>,
}

impl StreamBufferConsumer {
    /// Blocks until the configured prebuffer threshold is satisfied, EOF is reached,
    /// or the buffer is closed/failed.
    pub fn wait_for_prebuffer(&self) -> Result<(), AudioError> {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());

        let target = guard.config.prebuffer_bytes;
        let timeout = guard.config.underrun_timeout();

        while guard.buf.len() < target && !guard.eof && !guard.closed && guard.error.is_none() {
            guard = match timeout {
                Some(dur) => {
                    let (next, res) = self
                        .shared
                        .not_empty
                        .wait_timeout(guard, dur)
                        .unwrap_or_else(|p| p.into_inner());
                    if res.timed_out()
                        && next.buf.len() < target
                        && !next.eof
                        && !next.closed
                        && next.error.is_none()
                    {
                        if !next.buf.is_empty() {
                            // Allow playback to proceed with partial prebuffer data after timeout.
                            return Ok(());
                        }
                        return Err(AudioError::Io(std::io::Error::new(
                            ErrorKind::TimedOut,
                            "timed out waiting for stream prebuffer",
                        )));
                    }
                    next
                }
                None => self
                    .shared
                    .not_empty
                    .wait(guard)
                    .unwrap_or_else(|p| p.into_inner()),
            };
        }

        if let Some(err) = &guard.error
            && guard.buf.is_empty()
        {
            return Err(AudioError::Io(std::io::Error::new(
                ErrorKind::BrokenPipe,
                err.clone(),
            )));
        }

        Ok(())
    }

    /// Reads available bytes into `dst`, handling partial reads and underrun waits cleanly.
    ///
    /// Returns immediately with `1..=dst.len()` bytes whenever at least 1 byte is buffered.
    /// If the buffer is empty while the stream remains open, records an underrun event and
    /// blocks until data arrives, EOF is reached, or the configured underrun timeout expires.
    pub fn read_bytes(&self, dst: &mut [u8]) -> std::io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }

        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());

        if guard.buf.is_empty() && !guard.eof && !guard.closed && guard.error.is_none() {
            // Record buffer underrun event.
            guard.underrun_count = guard.underrun_count.saturating_add(1);
            guard.currently_underrun = true;

            let timeout = guard.config.underrun_timeout();
            while guard.buf.is_empty() && !guard.eof && !guard.closed && guard.error.is_none() {
                guard = match timeout {
                    Some(dur) => {
                        let (next, res) = self
                            .shared
                            .not_empty
                            .wait_timeout(guard, dur)
                            .unwrap_or_else(|p| p.into_inner());
                        if res.timed_out()
                            && next.buf.is_empty()
                            && !next.eof
                            && !next.closed
                            && next.error.is_none()
                        {
                            let mut timed_out_guard = next;
                            timed_out_guard.currently_underrun = false;
                            return Err(std::io::Error::new(
                                ErrorKind::TimedOut,
                                "stream buffer underrun timeout",
                            ));
                        }
                        next
                    }
                    None => self
                        .shared
                        .not_empty
                        .wait(guard)
                        .unwrap_or_else(|p| p.into_inner()),
                };
            }
            guard.currently_underrun = false;
        }

        if guard.buf.is_empty() {
            if let Some(err) = &guard.error {
                return Err(std::io::Error::new(ErrorKind::BrokenPipe, err.clone()));
            }
            return Ok(0);
        }

        let to_read = dst.len().min(guard.buf.len());
        let (first, second) = guard.buf.as_slices();
        let first_len = to_read.min(first.len());
        dst[..first_len].copy_from_slice(&first[..first_len]);
        let remaining = to_read - first_len;
        if remaining > 0 {
            dst[first_len..to_read].copy_from_slice(&second[..remaining]);
        }
        guard.buf.drain(..to_read);
        guard.total_bytes_read = guard.total_bytes_read.saturating_add(to_read as u64);
        guard.currently_underrun = false;

        self.shared.not_full.notify_all();
        Ok(to_read)
    }

    /// Attempts a non-blocking read from the buffer.
    ///
    /// Returns `Err(ErrorKind::WouldBlock)` when empty while stream is still open.
    pub fn try_read(&self, dst: &mut [u8]) -> std::io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }

        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());

        if guard.buf.is_empty() {
            if let Some(err) = &guard.error {
                return Err(std::io::Error::new(ErrorKind::BrokenPipe, err.clone()));
            }
            if guard.eof || guard.closed {
                return Ok(0);
            }
            return Err(std::io::Error::new(
                ErrorKind::WouldBlock,
                "stream buffer temporarily empty",
            ));
        }

        let to_read = dst.len().min(guard.buf.len());
        let (first, second) = guard.buf.as_slices();
        let first_len = to_read.min(first.len());
        dst[..first_len].copy_from_slice(&first[..first_len]);
        let remaining = to_read - first_len;
        if remaining > 0 {
            dst[first_len..to_read].copy_from_slice(&second[..remaining]);
        }
        guard.buf.drain(..to_read);
        guard.total_bytes_read = guard.total_bytes_read.saturating_add(to_read as u64);
        guard.currently_underrun = false;

        self.shared.not_full.notify_all();
        Ok(to_read)
    }

    /// Closes the consumer side, waking any blocked producer so it can shut down cleanly.
    pub fn close(&self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.closed = true;
        guard.currently_underrun = false;
        self.shared.not_empty.notify_all();
        self.shared.not_full.notify_all();
    }

    /// Returns a point-in-time snapshot of buffer metrics.
    pub fn status(&self) -> BufferStatus {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }
}

/// [`AudioSource`] implementation backed by a bounded streaming ring buffer.
///
/// Separates asynchronous/network stream production from decoding and audio callbacks.
#[derive(Debug)]
pub struct BufferedStreamSource {
    id: String,
    kind: SourceKind,
    consumer: StreamBufferConsumer,
    capabilities: SourceCapabilities,
    lifecycle: SourceLifecycleState,
    prebuffered: bool,
}

impl BufferedStreamSource {
    /// Creates a new [`BufferedStreamSource`] consuming from `consumer`.
    pub fn new(
        id: impl Into<String>,
        kind: SourceKind,
        consumer: StreamBufferConsumer,
        capabilities: SourceCapabilities,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            consumer,
            capabilities,
            lifecycle: SourceLifecycleState::Open,
            prebuffered: false,
        }
    }

    /// Spawns a background producer thread reading from `reader` into a bounded [`StreamBuffer`],
    /// returning the [`BufferedStreamSource`] consumer and the producer thread handle.
    ///
    /// Handles partial reads and `ErrorKind::Interrupted` cleanly while isolating upstream I/O
    /// from decoding and real-time audio callbacks.
    pub fn from_reader<R: Read + Send + 'static>(
        id: impl Into<String>,
        kind: SourceKind,
        mut reader: R,
        capabilities: SourceCapabilities,
        config: StreamBufferConfig,
    ) -> Result<(Self, JoinHandle<()>), AudioError> {
        let buffer = StreamBuffer::new(config)?;
        let (producer, consumer) = buffer.split();
        let chunk_size = config.read_chunk_size;

        let handle = thread::Builder::new()
            .name("termwave-stream-producer".to_string())
            .spawn(move || {
                let mut chunk = vec![0_u8; chunk_size];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => {
                            producer.finish_eof();
                            break;
                        }
                        Ok(n) => {
                            if producer.write_all(&chunk[..n]).is_err() {
                                // Consumer closed the buffer; terminate cleanly.
                                break;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            producer.fail(err.to_string());
                            break;
                        }
                    }
                }
            })
            .map_err(AudioError::Io)?;

        Ok((Self::new(id, kind, consumer, capabilities), handle))
    }

    /// Ensures the initial prebuffer threshold has been met before decoding begins.
    pub fn ensure_prebuffered(&mut self) -> Result<(), AudioError> {
        if !self.prebuffered {
            self.consumer.wait_for_prebuffer()?;
            self.prebuffered = true;
        }
        Ok(())
    }

    /// Returns current ring buffer health and underrun telemetry.
    pub fn buffer_status(&self) -> BufferStatus {
        self.consumer.status()
    }

    /// Returns a cloned consumer handle to observe buffer state from playback controllers.
    pub fn buffer_consumer(&self) -> StreamBufferConsumer {
        self.consumer.clone()
    }
}

impl Read for BufferedStreamSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        if !self.prebuffered {
            if let Err(err) = self.consumer.wait_for_prebuffer() {
                self.lifecycle = SourceLifecycleState::Failed;
                return Err(match err {
                    AudioError::Io(io_err) => io_err,
                    other => std::io::Error::other(other.to_string()),
                });
            }
            self.prebuffered = true;
        }

        match self.consumer.read_bytes(buf) {
            Ok(0) => {
                self.lifecycle = SourceLifecycleState::EndOfStream;
                Ok(0)
            }
            Ok(n) => Ok(n),
            Err(err) => {
                self.lifecycle = SourceLifecycleState::Failed;
                Err(err)
            }
        }
    }
}

impl Seek for BufferedStreamSource {
    fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "seeking is not supported on buffered streaming source",
        ))
    }
}

impl MediaSource for BufferedStreamSource {
    fn is_seekable(&self) -> bool {
        self.capabilities.is_seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.capabilities.content_length
    }
}

impl AudioSource for BufferedStreamSource {
    fn source_id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        self.kind
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities.clone()
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        self.lifecycle
    }

    fn close(&mut self) -> Result<(), AudioError> {
        self.consumer.close();
        self.lifecycle = SourceLifecycleState::Closed;
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

impl Drop for BufferedStreamSource {
    fn drop(&mut self) {
        self.consumer.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct ChunkedPartialReader {
        data: Vec<u8>,
        pos: usize,
        max_chunk: usize,
        interrupt_once: bool,
    }

    impl Read for ChunkedPartialReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.interrupt_once {
                self.interrupt_once = false;
                return Err(std::io::Error::new(
                    ErrorKind::Interrupted,
                    "transient interrupt",
                ));
            }
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let remaining = self.data.len() - self.pos;
            let count = remaining.min(self.max_chunk).min(buf.len());
            buf[..count].copy_from_slice(&self.data[self.pos..self.pos + count]);
            self.pos += count;
            Ok(count)
        }
    }

    #[test]
    fn stream_buffer_config_validates_bounds_and_clamps() {
        let default_cfg = StreamBufferConfig::default();
        assert!(default_cfg.validate().is_ok());
        assert_eq!(default_cfg.capacity_bytes, DEFAULT_STREAM_BUFFER_BYTES);

        let too_small = StreamBufferConfig {
            capacity_bytes: 512,
            ..default_cfg
        };
        assert!(too_small.validate().is_err());
        let clamped = too_small.clamped();
        assert_eq!(clamped.capacity_bytes, MIN_STREAM_BUFFER_BYTES);
        assert!(clamped.validate().is_ok());

        let prebuffer_too_large = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: MIN_STREAM_BUFFER_BYTES + 1,
            ..default_cfg
        };
        assert!(prebuffer_too_large.validate().is_err());
    }

    #[test]
    fn ring_buffer_enforces_bounded_capacity_and_tracks_metrics() {
        let cfg = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 0,
            read_chunk_size: 4096,
            underrun_timeout_ms: 500,
        };
        let buffer = StreamBuffer::new(cfg).unwrap();
        let (producer, consumer) = buffer.split();

        let payload = vec![0xAA_u8; MIN_STREAM_BUFFER_BYTES + 1024];
        // try_write respects bounded capacity and writes at most capacity_bytes.
        let written = producer.try_write(&payload).unwrap();
        assert_eq!(written, MIN_STREAM_BUFFER_BYTES);

        let status = producer.status();
        assert_eq!(status.buffered_bytes, MIN_STREAM_BUFFER_BYTES);
        assert_eq!(status.available_space(), 0);
        assert_eq!(status.fill_percent(), 100);

        // Next try_write returns 0 while full.
        assert_eq!(producer.try_write(&[1, 2, 3]).unwrap(), 0);

        // Read half the buffer and verify space frees up.
        let mut out = vec![0_u8; 4096];
        let read = consumer.read_bytes(&mut out).unwrap();
        assert_eq!(read, 4096);
        assert!(out.iter().all(|&b| b == 0xAA));

        let status_after = consumer.status();
        assert_eq!(status_after.buffered_bytes, MIN_STREAM_BUFFER_BYTES - 4096);
        assert_eq!(status_after.available_space(), 4096);
        assert_eq!(status_after.total_bytes_read, 4096);
    }

    #[test]
    fn consumer_handles_partial_reads_and_underruns() {
        let cfg = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 0,
            read_chunk_size: 2048,
            underrun_timeout_ms: 50,
        };
        let buffer = StreamBuffer::new(cfg).unwrap();
        let (producer, consumer) = buffer.split();

        // Reading when empty triggers an underrun and times out cleanly.
        let mut buf = [0_u8; 64];
        let err = consumer.read_bytes(&mut buf).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert_eq!(consumer.status().underrun_count, 1);

        // Push only 5 bytes (partial relative to 64-byte request); read returns 5 immediately.
        producer.write_all(&[1, 2, 3, 4, 5]).unwrap();
        let n = consumer.read_bytes(&mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf[..5], &[1, 2, 3, 4, 5]);

        // Producer finishes EOF.
        producer.finish_eof();
        assert_eq!(consumer.read_bytes(&mut buf).unwrap(), 0);
        assert!(consumer.status().eof_reached);
    }

    #[test]
    fn producer_backpressure_and_threaded_transfer_preserve_data() {
        let cfg = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 4096,
            read_chunk_size: 1024,
            underrun_timeout_ms: 2_000,
        };
        let expected: Vec<u8> = (0..65_536).map(|i| (i % 251) as u8).collect();
        let reader = ChunkedPartialReader {
            data: expected.clone(),
            pos: 0,
            max_chunk: 777, // intentionally unaligned partial reads
            interrupt_once: true,
        };

        let (mut source, handle) = BufferedStreamSource::from_reader(
            "http://example.test/stream.flac",
            SourceKind::HttpStream,
            reader,
            SourceCapabilities::streaming(),
            cfg,
        )
        .unwrap();

        let mut received = Vec::new();
        source.read_to_end(&mut received).unwrap();
        handle.join().unwrap();

        assert_eq!(received, expected);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::EndOfStream);
        assert!(source.buffer_status().eof_reached);
    }

    #[test]
    fn buffered_stream_source_propagates_producer_errors() {
        let cfg = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 0,
            read_chunk_size: 1024,
            underrun_timeout_ms: 1_000,
        };
        let buffer = StreamBuffer::new(cfg).unwrap();
        let (producer, consumer) = buffer.split();

        let mut source = BufferedStreamSource::new(
            "http://example.test/broken.flac",
            SourceKind::HttpStream,
            consumer,
            SourceCapabilities::streaming(),
        );

        producer.fail("connection reset by peer");
        let mut buf = [0_u8; 32];
        let err = source.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::BrokenPipe);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Failed);
    }

    #[test]
    fn buffered_stream_source_decodes_flac_without_filesystem_coupling() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let bytes = std::fs::read(fixture).expect("read flac fixture");

        let cfg = StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 2048,
            read_chunk_size: 1024,
            underrun_timeout_ms: 2_000,
        };
        let (source, handle) = BufferedStreamSource::from_reader(
            "http://example.test/sine.flac",
            SourceKind::HttpStream,
            Cursor::new(bytes),
            SourceCapabilities::streaming(),
            cfg,
        )
        .unwrap();

        let mut decoder = crate::audio::FlacDecoder::from_audio_source(Box::new(source))
            .expect("decode buffered FLAC stream");
        assert!(!decoder.is_seekable());
        assert_eq!(decoder.stream_info().sample_rate, 44_100);

        let mut total_samples = 0_usize;
        while let Some(samples) = decoder.decode_next().unwrap() {
            total_samples += samples.len();
        }
        assert_eq!(total_samples, 4_410 * 2);
        handle.join().unwrap();
    }
}
