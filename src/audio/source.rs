//! Generalized audio source abstraction.
//!
//! Decouples audio decoding, playback state tracking, and queue management
//! from direct local filesystem paths. Defines explicit source capabilities,
//! seekability behaviors, and lifecycle states so local files, memory buffers,
//! and future network sources (`HttpStreamSource`, NAS) share the same
//! decoding and playback pipeline.

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use symphonia::core::io::MediaSource;

use super::{AudioError, ValidatedAudioFile, validate_audio_file};

/// Classification of where an audio stream originates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceKind {
    /// Audio stored on the local filesystem.
    #[default]
    LocalFile,
    /// Progressive HTTP or HTTPS stream (prepared for Phase 44).
    HttpStream,
    /// Network-attached storage or shared network file.
    NetworkFile,
    /// In-memory byte buffer (used for fixtures, tests, or pre-buffered audio).
    Memory,
}

impl SourceKind {
    /// Returns `true` if this source origin is completely local and does not require network access.
    pub fn is_local(self) -> bool {
        matches!(self, Self::LocalFile | Self::Memory)
    }

    /// Returns `true` if this source is streamed over an IP network.
    pub fn is_remote(self) -> bool {
        matches!(self, Self::HttpStream | Self::NetworkFile)
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::LocalFile => "Local File",
            Self::HttpStream => "HTTP Stream",
            Self::NetworkFile => "Network File",
            Self::Memory => "In-Memory",
        };
        f.write_str(label)
    }
}

/// Detailed seeking capability behavior of an audio source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeekBehavior {
    /// Source cannot seek; playback must proceed strictly sequentially.
    ///
    /// Operations attempting random-access seeking return [`AudioError::SeekUnsupported`].
    #[default]
    NonSeekable,
    /// Full arbitrary random-access seeking (forward, backward, and absolute) is supported.
    RandomAccess,
    /// Forward-only skipping by consuming and discarding unread bytes is supported.
    ForwardOnly,
}

impl SeekBehavior {
    /// Returns `true` if any seeking operation (random-access or forward skipping) is supported.
    pub fn can_seek(self) -> bool {
        matches!(self, Self::RandomAccess | Self::ForwardOnly)
    }

    /// Returns `true` if seeking backward to an earlier position is supported.
    pub fn can_seek_backward(self) -> bool {
        matches!(self, Self::RandomAccess)
    }

    /// Returns `true` if seeking forward to a later position is supported.
    pub fn can_seek_forward(self) -> bool {
        matches!(self, Self::RandomAccess | Self::ForwardOnly)
    }

    /// Returns `true` if true random-access seeking to any arbitrary timestamp is supported.
    pub fn is_random_access(self) -> bool {
        matches!(self, Self::RandomAccess)
    }

    /// Returns a concise human-readable seeking capability label.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::RandomAccess => "Seekable",
            Self::ForwardOnly => "Forward-Seekable",
            Self::NonSeekable => "Non-Seekable",
        }
    }
}

/// Static and dynamic operational capabilities of an audio source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCapabilities {
    /// Whether random-access seeking is supported.
    pub is_seekable: bool,
    /// Explicit seeking classification.
    pub seek_behavior: SeekBehavior,
    /// Total stream size in bytes if known (e.g. from local file metadata or HTTP Content-Length).
    pub content_length: Option<u64>,
    /// Expected or detected MIME type (e.g. `"audio/flac"`).
    pub mime_type: Option<String>,
    /// Format extension hint for demuxer probe selection (e.g. `"flac"`).
    pub format_hint: Option<String>,
    /// Whether playback operates fully offline without network access.
    pub is_local: bool,
    /// Optional live stream title, station name, or remote metadata.
    pub stream_title: Option<String>,
}

impl Default for SourceCapabilities {
    fn default() -> Self {
        Self {
            is_seekable: false,
            seek_behavior: SeekBehavior::NonSeekable,
            content_length: None,
            mime_type: None,
            format_hint: Some("flac".to_string()),
            is_local: true,
            stream_title: None,
        }
    }
}

impl SourceCapabilities {
    /// Creates capabilities for a local audio file with known size and full random-access seeking.
    pub fn local_file(content_length: Option<u64>) -> Self {
        Self {
            is_seekable: true,
            seek_behavior: SeekBehavior::RandomAccess,
            content_length,
            mime_type: Some("audio/flac".to_string()),
            format_hint: Some("flac".to_string()),
            is_local: true,
            stream_title: None,
        }
    }

    /// Creates capabilities for a progressive remote stream (default non-seekable).
    pub fn streaming() -> Self {
        Self {
            is_seekable: false,
            seek_behavior: SeekBehavior::NonSeekable,
            content_length: None,
            mime_type: None,
            format_hint: None,
            is_local: false,
            stream_title: None,
        }
    }

    /// Sets whether seeking is supported, updating the underlying [`SeekBehavior`].
    pub fn seekable(mut self, seekable: bool) -> Self {
        self.is_seekable = seekable;
        self.seek_behavior = if seekable {
            SeekBehavior::RandomAccess
        } else {
            SeekBehavior::NonSeekable
        };
        self
    }

    /// Explicitly sets the seeking behavior.
    pub fn with_seek_behavior(mut self, behavior: SeekBehavior) -> Self {
        self.seek_behavior = behavior;
        self.is_seekable = behavior.is_random_access();
        self
    }

    /// Configures known total content length in bytes.
    pub fn with_content_length(mut self, length: u64) -> Self {
        self.content_length = Some(length);
        self
    }

    /// Configures MIME type.
    pub fn with_mime_type(mut self, mime: impl Into<String>) -> Self {
        self.mime_type = Some(mime.into());
        self
    }

    /// Configures demuxer format hint.
    pub fn with_format_hint(mut self, hint: impl Into<String>) -> Self {
        self.format_hint = Some(hint.into());
        self
    }

    /// Configures stream title or station label.
    pub fn with_stream_title(mut self, title: impl Into<String>) -> Self {
        self.stream_title = Some(title.into());
        self
    }

    /// Returns `true` if seeking is supported.
    pub fn can_seek(&self) -> bool {
        self.is_seekable && self.seek_behavior.can_seek()
    }

    /// Returns `true` if backward seeking is supported.
    pub fn can_seek_backward(&self) -> bool {
        self.seek_behavior.can_seek_backward()
    }

    /// Returns `true` if forward seeking is supported.
    pub fn can_seek_forward(&self) -> bool {
        self.seek_behavior.can_seek_forward()
    }

    /// Returns a user-facing seeking capability indicator tailored to source origin.
    pub fn seek_indicator(&self) -> &'static str {
        match self.seek_behavior {
            SeekBehavior::RandomAccess if self.is_local => "Seekable",
            SeekBehavior::RandomAccess => "Seekable (Range)",
            SeekBehavior::ForwardOnly => "Forward-Seekable",
            SeekBehavior::NonSeekable => "Non-Seekable (Stream)",
        }
    }
}

/// Lifecycle state of an active or inactive audio source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceLifecycleState {
    /// Source configured but underlying handle not yet opened.
    #[default]
    Unopened,
    /// Connected, opened, and actively readable.
    Open,
    /// Source reached the end of the stream.
    EndOfStream,
    /// Source was explicitly closed and underlying resources released.
    Closed,
    /// Source encountered an unrecoverable I/O or network failure.
    Failed,
}

impl SourceLifecycleState {
    /// Returns `true` if the source is open and ready to provide audio samples.
    pub fn is_readable(self) -> bool {
        matches!(self, Self::Open)
    }

    /// Returns `true` if the source is in a terminal state.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::EndOfStream | Self::Closed | Self::Failed)
    }
}

/// Comprehensive descriptor identifying an audio source and its operational properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDescriptor {
    /// Unique identifier for this source (e.g. file path or URL).
    pub id: String,
    /// Origin category of this audio source.
    pub kind: SourceKind,
    /// Human-friendly display label (e.g. filename, stream station name).
    pub display_name: String,
    /// Static and dynamic operational capabilities.
    pub capabilities: SourceCapabilities,
}

impl SourceDescriptor {
    /// Creates a source descriptor for a local audio file.
    pub fn local_file(path: impl AsRef<Path>, size_bytes: u64) -> Self {
        let path = path.as_ref();
        let display_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| path.to_str().unwrap_or("local_file"))
            .to_string();

        let mut caps = SourceCapabilities::local_file(Some(size_bytes));
        if let Some(fmt) = super::validation::AudioFormat::from_path(path) {
            caps = caps.with_mime_type(fmt.mime_type());
            let ext_hint = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| fmt.extension().to_string());
            caps = caps.with_format_hint(ext_hint);
        }

        Self {
            id: path.to_string_lossy().to_string(),
            kind: SourceKind::LocalFile,
            display_name,
            capabilities: caps,
        }
    }

    /// Creates a source descriptor for an in-memory buffer.
    pub fn memory(id: impl Into<String>, size_bytes: usize, seekable: bool) -> Self {
        let id_str = id.into();
        Self {
            id: id_str.clone(),
            kind: SourceKind::Memory,
            display_name: id_str,
            capabilities: SourceCapabilities::local_file(Some(size_bytes as u64))
                .seekable(seekable),
        }
    }

    /// Returns `true` if the source operates completely offline.
    pub fn is_local(&self) -> bool {
        self.kind.is_local()
    }

    /// Returns `true` if the source supports seeking.
    pub fn is_seekable(&self) -> bool {
        self.capabilities.is_seekable
    }

    /// Returns the total stream size in bytes, if known.
    pub fn content_length(&self) -> Option<u64> {
        self.capabilities.content_length
    }
}

/// Generalized audio source abstraction.
///
/// Decouples the audio pipeline from direct filesystem access. Implementations
/// must provide standard [`Read`] and [`Seek`] behavior, thread-safe synchronization
/// ([`Send`] + [`Sync`]), and metadata capabilities.
pub trait AudioSource: Read + Seek + Send + Sync + 'static {
    /// Returns the unique identifier or URI of this audio source.
    fn source_id(&self) -> &str;

    /// Returns the origin category of this audio source.
    fn kind(&self) -> SourceKind;

    /// Returns the static and dynamic capabilities of this audio source.
    fn capabilities(&self) -> SourceCapabilities;

    /// Returns the current lifecycle state of this audio source.
    fn lifecycle_state(&self) -> SourceLifecycleState {
        SourceLifecycleState::Open
    }

    /// Returns a human-friendly display name for CLI and UI presentation.
    fn display_name(&self) -> String {
        self.source_id().to_string()
    }

    /// Generates a structured [`SourceDescriptor`] snapshot.
    fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            id: self.source_id().to_string(),
            kind: self.kind(),
            display_name: self.display_name(),
            capabilities: self.capabilities(),
        }
    }

    /// Explicitly closes the source and releases underlying file or network resources.
    fn close(&mut self) -> Result<(), AudioError> {
        Ok(())
    }

    /// Converts this boxed source into a Symphonia-compatible [`MediaSource`].
    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource>;
}

/// Adapter converting a boxed [`AudioSource`] into a Symphonia [`MediaSource`].
pub struct BoxedAudioSourceMediaBridge(pub Box<dyn AudioSource>);

impl fmt::Debug for BoxedAudioSourceMediaBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxedAudioSourceMediaBridge")
            .field("source_id", &self.0.source_id())
            .field("kind", &self.0.kind())
            .field("capabilities", &self.0.capabilities())
            .finish()
    }
}

impl Read for BoxedAudioSourceMediaBridge {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for BoxedAudioSourceMediaBridge {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for BoxedAudioSourceMediaBridge {
    fn is_seekable(&self) -> bool {
        self.0.capabilities().is_seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.0.capabilities().content_length
    }
}

/// Concrete audio source reading from a local filesystem file.
#[derive(Debug)]
pub struct LocalFileSource {
    id: String,
    path: PathBuf,
    file: File,
    validated: ValidatedAudioFile,
    capabilities: SourceCapabilities,
    lifecycle: SourceLifecycleState,
}

impl LocalFileSource {
    /// Opens and validates a local audio file for streaming playback.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AudioError> {
        let validated = validate_audio_file(path)?;
        let file = File::open(&validated.path).map_err(|err| match err.kind() {
            ErrorKind::NotFound => AudioError::FileNotFound {
                path: validated.path.clone(),
            },
            ErrorKind::PermissionDenied => AudioError::PermissionDenied {
                path: validated.path.clone(),
            },
            _ => AudioError::Io(err),
        })?;

        let id = validated.path.to_string_lossy().to_string();
        let capabilities = SourceCapabilities::local_file(Some(validated.size_bytes));

        Ok(Self {
            id,
            path: validated.path.clone(),
            file,
            validated,
            capabilities,
            lifecycle: SourceLifecycleState::Open,
        })
    }

    /// Creates a local file source from an already opened file and validation metadata.
    pub fn from_file_and_validated(file: File, validated: ValidatedAudioFile) -> Self {
        let id = validated.path.to_string_lossy().to_string();
        let capabilities = SourceCapabilities::local_file(Some(validated.size_bytes));
        Self {
            id,
            path: validated.path.clone(),
            file,
            validated,
            capabilities,
            lifecycle: SourceLifecycleState::Open,
        }
    }

    /// Returns the filesystem path to this local file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the validated file metadata.
    pub fn validated(&self) -> &ValidatedAudioFile {
        &self.validated
    }

    /// Returns the file size in bytes.
    pub fn file_size(&self) -> u64 {
        self.validated.size_bytes
    }

    /// Generates a structured [`SourceDescriptor`] snapshot.
    pub fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            id: self.id.clone(),
            kind: SourceKind::LocalFile,
            display_name: self.display_name(),
            capabilities: self.capabilities.clone(),
        }
    }
}

impl Read for LocalFileSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let bytes = self.file.read(buf)?;
        if bytes == 0 && !buf.is_empty() {
            self.lifecycle = SourceLifecycleState::EndOfStream;
        }
        Ok(bytes)
    }
}

impl Seek for LocalFileSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos)
    }
}

impl MediaSource for LocalFileSource {
    fn is_seekable(&self) -> bool {
        self.capabilities.is_seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.capabilities.content_length
    }
}

impl AudioSource for LocalFileSource {
    fn source_id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::LocalFile
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities.clone()
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        self.lifecycle
    }

    fn display_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&self.id)
            .to_string()
    }

    fn close(&mut self) -> Result<(), AudioError> {
        self.lifecycle = SourceLifecycleState::Closed;
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

/// In-memory audio source backed by a byte buffer.
#[derive(Debug)]
pub struct MemoryAudioSource {
    id: String,
    cursor: std::io::Cursor<Vec<u8>>,
    capabilities: SourceCapabilities,
    lifecycle: SourceLifecycleState,
}

impl MemoryAudioSource {
    /// Creates a new seekable in-memory audio source.
    pub fn new(id: impl Into<String>, data: Vec<u8>) -> Self {
        let size = data.len() as u64;
        let id_str = id.into();
        Self {
            id: id_str,
            cursor: std::io::Cursor::new(data),
            capabilities: SourceCapabilities::local_file(Some(size)),
            lifecycle: SourceLifecycleState::Open,
        }
    }

    /// Creates a non-seekable in-memory audio source to simulate streaming inputs.
    pub fn new_non_seekable(id: impl Into<String>, data: Vec<u8>) -> Self {
        let size = data.len() as u64;
        let id_str = id.into();
        Self {
            id: id_str,
            cursor: std::io::Cursor::new(data),
            capabilities: SourceCapabilities::streaming()
                .with_content_length(size)
                .seekable(false),
            lifecycle: SourceLifecycleState::Open,
        }
    }

    /// Generates a structured [`SourceDescriptor`] snapshot.
    pub fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            id: self.id.clone(),
            kind: SourceKind::Memory,
            display_name: self.id.clone(),
            capabilities: self.capabilities.clone(),
        }
    }
}

impl Read for MemoryAudioSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let bytes = self.cursor.read(buf)?;
        if bytes == 0 && !buf.is_empty() {
            self.lifecycle = SourceLifecycleState::EndOfStream;
        }
        Ok(bytes)
    }
}

impl Seek for MemoryAudioSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        if !self.capabilities.is_seekable {
            return Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "seeking unsupported on non-seekable audio source",
            ));
        }
        self.cursor.seek(pos)
    }
}

impl MediaSource for MemoryAudioSource {
    fn is_seekable(&self) -> bool {
        self.capabilities.is_seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.capabilities.content_length
    }
}

impl AudioSource for MemoryAudioSource {
    fn source_id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Memory
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities.clone()
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        self.lifecycle
    }

    fn close(&mut self) -> Result<(), AudioError> {
        self.lifecycle = SourceLifecycleState::Closed;
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

/// Adapter wrapping any reader to strictly enforce non-seekable streaming behavior.
pub struct NonSeekableSource<R: Read + Send + Sync + 'static> {
    id: String,
    reader: R,
    capabilities: SourceCapabilities,
    lifecycle: SourceLifecycleState,
}

impl<R: Read + Send + Sync + 'static> fmt::Debug for NonSeekableSource<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NonSeekableSource")
            .field("id", &self.id)
            .field("capabilities", &self.capabilities)
            .field("lifecycle", &self.lifecycle)
            .finish()
    }
}

impl<R: Read + Send + Sync + 'static> NonSeekableSource<R> {
    /// Creates a new non-seekable streaming source wrapping `reader`.
    pub fn new(id: impl Into<String>, reader: R) -> Self {
        Self {
            id: id.into(),
            reader,
            capabilities: SourceCapabilities::streaming(),
            lifecycle: SourceLifecycleState::Open,
        }
    }

    /// Generates a structured [`SourceDescriptor`] snapshot.
    pub fn descriptor(&self) -> SourceDescriptor {
        SourceDescriptor {
            id: self.id.clone(),
            kind: SourceKind::HttpStream,
            display_name: self.id.clone(),
            capabilities: self.capabilities.clone(),
        }
    }
}

impl<R: Read + Send + Sync + 'static> Read for NonSeekableSource<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let bytes = self.reader.read(buf)?;
        if bytes == 0 && !buf.is_empty() {
            self.lifecycle = SourceLifecycleState::EndOfStream;
        }
        Ok(bytes)
    }
}

impl<R: Read + Send + Sync + 'static> Seek for NonSeekableSource<R> {
    fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "seeking is not supported on this audio stream",
        ))
    }
}

impl<R: Read + Send + Sync + 'static> MediaSource for NonSeekableSource<R> {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

impl<R: Read + Send + Sync + 'static> AudioSource for NonSeekableSource<R> {
    fn source_id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::HttpStream
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities.clone()
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        self.lifecycle
    }

    fn close(&mut self) -> Result<(), AudioError> {
        self.lifecycle = SourceLifecycleState::Closed;
        Ok(())
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_kind_properties_and_display() {
        assert!(SourceKind::LocalFile.is_local());
        assert!(!SourceKind::LocalFile.is_remote());
        assert_eq!(SourceKind::LocalFile.to_string(), "Local File");

        assert!(SourceKind::Memory.is_local());
        assert!(!SourceKind::Memory.is_remote());
        assert_eq!(SourceKind::Memory.to_string(), "In-Memory");

        assert!(!SourceKind::HttpStream.is_local());
        assert!(SourceKind::HttpStream.is_remote());
        assert_eq!(SourceKind::HttpStream.to_string(), "HTTP Stream");

        assert!(!SourceKind::NetworkFile.is_local());
        assert!(SourceKind::NetworkFile.is_remote());
        assert_eq!(SourceKind::NetworkFile.to_string(), "Network File");
    }

    #[test]
    fn seek_behavior_methods() {
        let non_seekable = SeekBehavior::NonSeekable;
        assert!(!non_seekable.can_seek());
        assert!(!non_seekable.can_seek_backward());
        assert!(!non_seekable.can_seek_forward());
        assert!(!non_seekable.is_random_access());

        let random = SeekBehavior::RandomAccess;
        assert!(random.can_seek());
        assert!(random.can_seek_backward());
        assert!(random.can_seek_forward());
        assert!(random.is_random_access());

        let forward_only = SeekBehavior::ForwardOnly;
        assert!(forward_only.can_seek());
        assert!(!forward_only.can_seek_backward());
        assert!(forward_only.can_seek_forward());
        assert!(!forward_only.is_random_access());
    }

    #[test]
    fn source_capabilities_builder_and_defaults() {
        let caps = SourceCapabilities::local_file(Some(12345))
            .with_mime_type("audio/flac")
            .with_format_hint("flac")
            .with_stream_title("My Song");

        assert!(caps.is_seekable);
        assert!(caps.can_seek());
        assert!(caps.can_seek_backward());
        assert!(caps.can_seek_forward());
        assert_eq!(caps.content_length, Some(12345));
        assert_eq!(caps.mime_type.as_deref(), Some("audio/flac"));
        assert_eq!(caps.format_hint.as_deref(), Some("flac"));
        assert_eq!(caps.stream_title.as_deref(), Some("My Song"));
        assert!(caps.is_local);

        let stream_caps = SourceCapabilities::streaming();
        assert!(!stream_caps.is_seekable);
        assert!(!stream_caps.can_seek());
        assert!(!stream_caps.is_local);
    }

    #[test]
    fn source_lifecycle_state_checks() {
        assert!(!SourceLifecycleState::Unopened.is_readable());
        assert!(!SourceLifecycleState::Unopened.is_terminal());

        assert!(SourceLifecycleState::Open.is_readable());
        assert!(!SourceLifecycleState::Open.is_terminal());

        assert!(!SourceLifecycleState::EndOfStream.is_readable());
        assert!(SourceLifecycleState::EndOfStream.is_terminal());

        assert!(!SourceLifecycleState::Closed.is_readable());
        assert!(SourceLifecycleState::Closed.is_terminal());

        assert!(!SourceLifecycleState::Failed.is_readable());
        assert!(SourceLifecycleState::Failed.is_terminal());
    }

    #[test]
    fn source_descriptor_helpers() {
        let desc = SourceDescriptor::local_file("track.flac", 5000);
        assert!(desc.is_local());
        assert!(desc.is_seekable());
        assert_eq!(desc.content_length(), Some(5000));
        assert_eq!(desc.display_name, "track.flac");

        let mem_desc = SourceDescriptor::memory("buffer", 1024, false);
        assert!(mem_desc.is_local());
        assert!(!mem_desc.is_seekable());
        assert_eq!(mem_desc.content_length(), Some(1024));
    }

    #[test]
    fn memory_audio_source_read_and_seek() {
        let data = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let mut source = MemoryAudioSource::new("mem_test", data);

        assert_eq!(source.source_id(), "mem_test");
        assert_eq!(source.kind(), SourceKind::Memory);
        assert!(source.capabilities().is_seekable);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Open);

        let mut buf = [0_u8; 4];
        let n = source.read(&mut buf).expect("read 4 bytes");
        assert_eq!(n, 4);
        assert_eq!(&buf, &[1, 2, 3, 4]);

        // Seek back to start
        let pos = source.seek(SeekFrom::Start(0)).expect("seek to start");
        assert_eq!(pos, 0);

        let mut all = [0_u8; 8];
        let n = source.read(&mut all).expect("read all");
        assert_eq!(n, 8);
        assert_eq!(&all, &[1, 2, 3, 4, 5, 6, 7, 8]);

        // Read at EOF transitions lifecycle to EndOfStream
        let mut empty = [0_u8; 2];
        let n = source.read(&mut empty).expect("read at eof");
        assert_eq!(n, 0);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::EndOfStream);

        source.close().expect("close source");
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Closed);
    }

    #[test]
    fn memory_audio_source_non_seekable_rejects_seeking() {
        let data = vec![10, 20, 30, 40];
        let mut source = MemoryAudioSource::new_non_seekable("stream_test", data);

        assert!(!source.capabilities().is_seekable);
        let err = source.seek(SeekFrom::Start(0)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);

        let mut buf = [0_u8; 2];
        let n = source.read(&mut buf).unwrap();
        assert_eq!(n, 2);
        assert_eq!(&buf, &[10, 20]);
    }

    #[test]
    fn non_seekable_source_wrapper_rejects_seeking() {
        let cursor = std::io::Cursor::new(vec![1, 2, 3]);
        let mut source = NonSeekableSource::new("stream", cursor);

        assert_eq!(source.kind(), SourceKind::HttpStream);
        assert!(!source.capabilities().is_seekable);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Open);

        let err = source.seek(SeekFrom::Start(1)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);

        let mut buf = [0_u8; 3];
        let n = source.read(&mut buf).unwrap();
        assert_eq!(n, 3);
        assert_eq!(&buf, &[1, 2, 3]);
    }

    #[test]
    fn boxed_audio_source_media_bridge_bridges_symphonia() {
        let data = vec![42_u8; 16];
        let source = MemoryAudioSource::new("boxed_test", data);
        let mut bridge = BoxedAudioSourceMediaBridge(Box::new(source));

        assert!(bridge.is_seekable());
        assert_eq!(bridge.byte_len(), Some(16));

        let mut buf = [0_u8; 8];
        let n = bridge.read(&mut buf).unwrap();
        assert_eq!(n, 8);
        assert_eq!(buf, [42; 8]);

        let pos = bridge.seek(SeekFrom::Start(0)).unwrap();
        assert_eq!(pos, 0);
    }

    #[test]
    fn local_file_source_validates_and_opens_fixture() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");

        let mut source = LocalFileSource::open(&fixture).expect("open local file source");
        assert_eq!(source.kind(), SourceKind::LocalFile);
        assert!(source.capabilities().is_seekable);
        assert!(source.capabilities().is_local);
        assert_eq!(source.path(), fixture);
        assert_eq!(source.display_name(), "sine_16bit_44100_stereo.flac");
        assert!(source.file_size() > 0);
        assert_eq!(source.byte_len(), Some(source.file_size()));
        assert!(source.is_seekable());

        let mut header = [0_u8; 4];
        source.read_exact(&mut header).expect("read flac header");
        assert_eq!(&header, b"fLaC");

        let pos = source.seek(SeekFrom::Start(0)).expect("seek to start");
        assert_eq!(pos, 0);

        source.close().expect("close cleanly");
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Closed);
    }

    #[test]
    fn local_file_source_rejects_missing_file() {
        let missing = Path::new("tests/fixtures/does_not_exist_xyz.flac");
        let err = LocalFileSource::open(missing).unwrap_err();
        assert!(matches!(err, AudioError::FileNotFound { .. }));
    }

    #[test]
    fn seek_behavior_labels_and_capabilities_seek_indicators() {
        assert_eq!(SeekBehavior::RandomAccess.as_label(), "Seekable");
        assert_eq!(SeekBehavior::ForwardOnly.as_label(), "Forward-Seekable");
        assert_eq!(SeekBehavior::NonSeekable.as_label(), "Non-Seekable");

        let local_caps = SourceCapabilities::local_file(Some(4096));
        assert_eq!(local_caps.seek_indicator(), "Seekable");

        let remote_seekable = SourceCapabilities::streaming()
            .with_seek_behavior(SeekBehavior::RandomAccess)
            .with_content_length(8192);
        assert!(remote_seekable.can_seek());
        assert_eq!(remote_seekable.seek_indicator(), "Seekable (Range)");
        assert_eq!(remote_seekable.content_length, Some(8192));

        let forward_only =
            SourceCapabilities::streaming().with_seek_behavior(SeekBehavior::ForwardOnly);
        assert!(!forward_only.is_seekable);
        assert!(!forward_only.can_seek());
        assert!(forward_only.can_seek_forward());
        assert!(!forward_only.can_seek_backward());
        assert_eq!(forward_only.seek_indicator(), "Forward-Seekable");

        let toggled = local_caps.seekable(false);
        assert_eq!(toggled.seek_behavior, SeekBehavior::NonSeekable);
        assert_eq!(toggled.seek_indicator(), "Non-Seekable (Stream)");
    }

    #[test]
    fn sources_handle_zero_byte_reads_and_relative_seeks() {
        let mut mem = MemoryAudioSource::new("rel_seek", vec![10, 20, 30, 40, 50]);
        assert_eq!(mem.read(&mut []).unwrap(), 0);
        assert_eq!(mem.lifecycle_state(), SourceLifecycleState::Open);

        assert_eq!(mem.seek(SeekFrom::End(-2)).unwrap(), 3);
        let mut tail = [0_u8; 2];
        assert_eq!(mem.read(&mut tail).unwrap(), 2);
        assert_eq!(tail, [40, 50]);

        assert_eq!(mem.seek(SeekFrom::Current(-4)).unwrap(), 1);
        let mut second = [0_u8; 1];
        assert_eq!(mem.read(&mut second).unwrap(), 1);
        assert_eq!(second, [20]);

        let desc = mem.descriptor();
        assert_eq!(desc.id, "rel_seek");
        assert!(desc.is_local());
        assert!(desc.is_seekable());

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let validated = validate_audio_file(&fixture).unwrap();
        let file = File::open(&fixture).unwrap();
        let mut local = LocalFileSource::from_file_and_validated(file, validated.clone());
        assert_eq!(local.validated(), &validated);
        assert_eq!(local.read(&mut []).unwrap(), 0);
        assert_eq!(local.lifecycle_state(), SourceLifecycleState::Open);
        assert_eq!(local.seek(SeekFrom::End(0)).unwrap(), validated.size_bytes);
        let local_desc = local.descriptor();
        assert_eq!(local_desc.kind, SourceKind::LocalFile);
        assert_eq!(local_desc.content_length(), Some(validated.size_bytes));
    }

    #[test]
    fn non_seekable_source_tracks_eof_and_close_lifecycle() {
        let cursor = std::io::Cursor::new(vec![7_u8, 8, 9]);
        let mut source = NonSeekableSource::new("live-radio", cursor);

        assert_eq!(source.descriptor().kind, SourceKind::HttpStream);
        assert!(!source.is_seekable());
        assert_eq!(source.byte_len(), None);
        assert_eq!(source.read(&mut []).unwrap(), 0);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Open);

        let mut buf = [0_u8; 4];
        assert_eq!(source.read(&mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], &[7, 8, 9]);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Open);

        assert_eq!(source.read(&mut buf).unwrap(), 0);
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::EndOfStream);

        source.close().unwrap();
        assert_eq!(source.lifecycle_state(), SourceLifecycleState::Closed);
    }
}
