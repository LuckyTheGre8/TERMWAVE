//! Network-hosted audio file source abstraction (`NetworkFileSource`).
//!
//! Supports NAS and network shares (Windows UNC `\\server\share`, mounted SMB/CIFS
//! paths, and `smb://` URI translation) as well as WebDAV (`http://`, `https://`,
//! `webdav://`, `webdavs://`) endpoints while reporting unavailable network
//! resources cleanly without affecting offline local playback.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use symphonia::core::io::MediaSource;

use super::AudioError;
use super::buffer::StreamBufferConsumer;
use super::decoder::FlacDecoder;
use super::http::{HttpClientConfig, HttpStreamSource};
use super::source::{
    AudioSource, SourceCapabilities, SourceDescriptor, SourceKind, SourceLifecycleState,
};
use super::validation::{ValidatedAudioFile, validate_audio_file};

/// Parsed representation of a network-hosted audio resource location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkLocation {
    /// Mounted filesystem path or Windows UNC share (`\\server\share\track.flac`).
    MountedPath {
        /// Original location string or URI.
        display_uri: String,
        /// Resolved OS filesystem path.
        fs_path: PathBuf,
    },
    /// Remote WebDAV / HTTP(S) resource URL.
    WebDavUrl {
        /// Normalized `http://` or `https://` URL.
        url: String,
    },
}

/// Resolves an `smb://host/share/path` URI into an OS-accessible UNC path on Windows.
///
/// On POSIX systems without a built-in kernel SMB client at user space, returns an
/// actionable [`AudioError::NetworkUnavailable`] directing the user to mount the share
/// or provide a local mount path / WebDAV URL.
pub fn resolve_smb_uri(uri: &str) -> Result<PathBuf, AudioError> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("smb://")
        .or_else(|| trimmed.strip_prefix("SMB://"))
        .ok_or_else(|| AudioError::InvalidUrl {
            url: uri.to_string(),
            reason: "expected 'smb://' URI prefix".to_string(),
        })?;

    let mut parts = rest.splitn(3, '/').filter(|s| !s.is_empty());
    let server = parts.next().ok_or_else(|| AudioError::InvalidUrl {
        url: uri.to_string(),
        reason: "SMB URI missing server hostname".to_string(),
    })?;
    let share = parts.next().ok_or_else(|| AudioError::InvalidUrl {
        url: uri.to_string(),
        reason: "SMB URI missing share name".to_string(),
    })?;
    let sub_path = parts.next().unwrap_or("");

    #[cfg(target_os = "windows")]
    {
        let mut unc = format!(r"\\{server}\{share}");
        if !sub_path.is_empty() {
            unc.push('\\');
            unc.push_str(&sub_path.replace('/', "\\"));
        }
        Ok(PathBuf::from(unc))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (server, share, sub_path);
        Err(AudioError::NetworkUnavailable {
            location: uri.to_string(),
            reason: "unmounted 'smb://' URIs require a mounted CIFS/GVFS directory path or WebDAV URL on this platform".to_string(),
        })
    }
}

/// Parses a network location string (`http://`, `https://`, `webdav://`, `webdavs://`,
/// `smb://`, Windows UNC `\\server\share`, or mounted NAS path).
pub fn parse_network_location(location: &str) -> Result<NetworkLocation, AudioError> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err(AudioError::NetworkUnavailable {
            location: location.to_string(),
            reason: "network location cannot be empty".to_string(),
        });
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(NetworkLocation::WebDavUrl {
            url: trimmed.to_string(),
        });
    }
    if let Some(rest) = trimmed
        .strip_prefix("webdav://")
        .or_else(|| trimmed.strip_prefix("WEBDAV://"))
    {
        return Ok(NetworkLocation::WebDavUrl {
            url: format!("http://{rest}"),
        });
    }
    if let Some(rest) = trimmed
        .strip_prefix("webdavs://")
        .or_else(|| trimmed.strip_prefix("WEBDAVS://"))
    {
        return Ok(NetworkLocation::WebDavUrl {
            url: format!("https://{rest}"),
        });
    }
    if lower.starts_with("smb://") {
        let resolved = resolve_smb_uri(trimmed)?;
        return Ok(NetworkLocation::MountedPath {
            display_uri: trimmed.to_string(),
            fs_path: resolved,
        });
    }

    Ok(NetworkLocation::MountedPath {
        display_uri: trimmed.to_string(),
        fs_path: PathBuf::from(trimmed),
    })
}

/// Checks whether a mounted NAS / UNC path is currently reachable.
///
/// Maps missing hosts, disconnected shares, permission failures, and timeouts
/// into [`AudioError::NetworkUnavailable`].
pub fn verify_nas_path_reachable(path: &Path, display_uri: &str) -> Result<(), AudioError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(()),
        Err(err) => Err(map_nas_io_error(display_uri, err)),
    }
}

fn map_nas_io_error(location: &str, err: std::io::Error) -> AudioError {
    let detail = match err.kind() {
        ErrorKind::NotFound => "network path not found or share is offline".to_string(),
        ErrorKind::PermissionDenied => "permission denied accessing network share".to_string(),
        ErrorKind::TimedOut => "timed out contacting network share".to_string(),
        ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset => {
            "network share refused or dropped connection".to_string()
        }
        _ => err.to_string(),
    };
    AudioError::NetworkUnavailable {
        location: location.to_string(),
        reason: detail,
    }
}

#[derive(Debug)]
enum NetworkFileInner {
    MountedFile {
        id: String,
        display_name: String,
        file: File,
        validated: ValidatedAudioFile,
        capabilities: SourceCapabilities,
        lifecycle: SourceLifecycleState,
    },
    WebDav(Box<HttpStreamSource>),
}

/// Audio source reading from NAS / SMB mounted paths or remote WebDAV endpoints.
///
/// Always identifies as [`SourceKind::NetworkFile`] (`is_local == false`) and isolates
/// network failures so local offline playback continues uninterrupted.
#[derive(Debug)]
pub struct NetworkFileSource {
    inner: NetworkFileInner,
}

impl NetworkFileSource {
    /// Opens a network-hosted FLAC file using default [`HttpClientConfig`].
    pub fn open(location: &str) -> Result<Self, AudioError> {
        Self::open_with_config(location, HttpClientConfig::default())
    }

    /// Opens a network-hosted FLAC file with explicit HTTP/WebDAV client configuration.
    pub fn open_with_config(location: &str, config: HttpClientConfig) -> Result<Self, AudioError> {
        match parse_network_location(location)? {
            NetworkLocation::WebDavUrl { url } => {
                let http = HttpStreamSource::open_with_config(&url, config).map_err(|err| {
                    let mapped = match err {
                        AudioError::HttpError {
                            status: None,
                            reason,
                            ..
                        }
                        | AudioError::NetworkTimeout { reason, .. } => {
                            AudioError::NetworkUnavailable {
                                location: url.clone(),
                                reason,
                            }
                        }
                        other => other,
                    };
                    tracing::error!(
                        location = %crate::logging::sanitize_url_for_log(&url),
                        error = %crate::logging::redact_sensitive_text(&mapped.to_string()),
                        "WebDAV audio source unavailable"
                    );
                    mapped
                })?;
                tracing::info!(
                    location = %crate::logging::sanitize_url_for_log(&url),
                    "opened WebDAV network audio source"
                );
                Ok(Self {
                    inner: NetworkFileInner::WebDav(Box::new(http)),
                })
            }
            NetworkLocation::MountedPath {
                display_uri,
                fs_path,
            } => {
                verify_nas_path_reachable(&fs_path, &display_uri).inspect_err(|err| {
                    tracing::error!(
                        location = %crate::logging::redact_sensitive_text(&display_uri),
                        error = %crate::logging::redact_sensitive_text(&err.to_string()),
                        "network share path unreachable"
                    );
                })?;
                let validated = validate_audio_file(&fs_path).map_err(|err| match err {
                    AudioError::FileNotFound { .. } => AudioError::NetworkUnavailable {
                        location: display_uri.clone(),
                        reason: "network file is missing or share is unreachable".to_string(),
                    },
                    AudioError::PermissionDenied { .. } => AudioError::NetworkUnavailable {
                        location: display_uri.clone(),
                        reason: "permission denied opening network file".to_string(),
                    },
                    AudioError::Io(io_err) => map_nas_io_error(&display_uri, io_err),
                    other => other,
                })?;
                let file = File::open(&validated.path)
                    .map_err(|err| map_nas_io_error(&display_uri, err))?;

                let mut capabilities = SourceCapabilities::local_file(Some(validated.size_bytes));
                capabilities.is_local = false;

                let display_name = validated
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&display_uri)
                    .to_string();

                Ok(Self {
                    inner: NetworkFileInner::MountedFile {
                        id: display_uri,
                        display_name,
                        file,
                        validated,
                        capabilities,
                        lifecycle: SourceLifecycleState::Open,
                    },
                })
            }
        }
    }

    /// Returns a cloned buffer consumer handle when backed by a streaming WebDAV connection.
    pub fn buffer_consumer(&self) -> Option<StreamBufferConsumer> {
        match &self.inner {
            NetworkFileInner::MountedFile { .. } => None,
            NetworkFileInner::WebDav(http) => Some(http.buffer_consumer()),
        }
    }

    /// Connects this network file source to [`FlacDecoder`] and extracts track metadata.
    pub fn into_decoder_and_metadata(
        self,
    ) -> Result<
        (
            FlacDecoder,
            crate::metadata::TrackMetadata,
            SourceDescriptor,
            Option<ValidatedAudioFile>,
        ),
        AudioError,
    > {
        let descriptor = self.descriptor();
        match self.inner {
            NetworkFileInner::MountedFile { validated, .. } => {
                let path = validated.path.clone();
                let source = NetworkFileSource {
                    inner: NetworkFileInner::MountedFile {
                        id: descriptor.id.clone(),
                        display_name: descriptor.display_name.clone(),
                        file: File::open(&path)
                            .map_err(|err| map_nas_io_error(&descriptor.id, err))?,
                        validated: validated.clone(),
                        capabilities: descriptor.capabilities.clone(),
                        lifecycle: SourceLifecycleState::Open,
                    },
                };
                let decoder = FlacDecoder::from_audio_source(Box::new(source))?;
                let mut metadata = crate::metadata::extract_metadata_or_default(&path);
                if metadata.duration.is_none() {
                    metadata = decoder.metadata().clone();
                }
                Ok((decoder, metadata, descriptor, Some(validated)))
            }
            NetworkFileInner::WebDav(http) => {
                let (decoder, metadata, _http_desc) = http.into_decoder_and_metadata()?;
                Ok((decoder, metadata, descriptor, None))
            }
        }
    }
}

impl Read for NetworkFileSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match &mut self.inner {
            NetworkFileInner::MountedFile {
                file, lifecycle, ..
            } => match file.read(buf) {
                Ok(0) if !buf.is_empty() => {
                    *lifecycle = SourceLifecycleState::EndOfStream;
                    Ok(0)
                }
                Ok(n) => Ok(n),
                Err(err) => {
                    *lifecycle = SourceLifecycleState::Failed;
                    Err(err)
                }
            },
            NetworkFileInner::WebDav(http) => http.read(buf),
        }
    }
}

impl Seek for NetworkFileSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match &mut self.inner {
            NetworkFileInner::MountedFile { file, .. } => file.seek(pos),
            NetworkFileInner::WebDav(http) => http.seek(pos),
        }
    }
}

impl MediaSource for NetworkFileSource {
    fn is_seekable(&self) -> bool {
        match &self.inner {
            NetworkFileInner::MountedFile { capabilities, .. } => capabilities.is_seekable,
            NetworkFileInner::WebDav(http) => http.is_seekable(),
        }
    }

    fn byte_len(&self) -> Option<u64> {
        match &self.inner {
            NetworkFileInner::MountedFile { capabilities, .. } => capabilities.content_length,
            NetworkFileInner::WebDav(http) => http.byte_len(),
        }
    }
}

impl AudioSource for NetworkFileSource {
    fn source_id(&self) -> &str {
        match &self.inner {
            NetworkFileInner::MountedFile { id, .. } => id,
            NetworkFileInner::WebDav(http) => http.source_id(),
        }
    }

    fn kind(&self) -> SourceKind {
        SourceKind::NetworkFile
    }

    fn capabilities(&self) -> SourceCapabilities {
        match &self.inner {
            NetworkFileInner::MountedFile { capabilities, .. } => capabilities.clone(),
            NetworkFileInner::WebDav(http) => {
                let mut caps = http.capabilities();
                caps.is_local = false;
                caps
            }
        }
    }

    fn lifecycle_state(&self) -> SourceLifecycleState {
        match &self.inner {
            NetworkFileInner::MountedFile { lifecycle, .. } => *lifecycle,
            NetworkFileInner::WebDav(http) => http.lifecycle_state(),
        }
    }

    fn display_name(&self) -> String {
        match &self.inner {
            NetworkFileInner::MountedFile { display_name, .. } => display_name.clone(),
            NetworkFileInner::WebDav(http) => http.display_name(),
        }
    }

    fn close(&mut self) -> Result<(), AudioError> {
        match &mut self.inner {
            NetworkFileInner::MountedFile { lifecycle, .. } => {
                *lifecycle = SourceLifecycleState::Closed;
                Ok(())
            }
            NetworkFileInner::WebDav(http) => http.close(),
        }
    }

    fn into_media_source(self: Box<Self>) -> Box<dyn MediaSource> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{FlacDecoder, MIN_STREAM_BUFFER_BYTES, RecoveryPolicy, StreamBufferConfig};
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parses_webdav_and_smb_network_locations() {
        assert_eq!(
            parse_network_location("webdav://nas.local/music/01.flac").unwrap(),
            NetworkLocation::WebDavUrl {
                url: "http://nas.local/music/01.flac".to_string()
            }
        );
        assert_eq!(
            parse_network_location("webdavs://nas.local/music/01.flac").unwrap(),
            NetworkLocation::WebDavUrl {
                url: "https://nas.local/music/01.flac".to_string()
            }
        );
        assert_eq!(
            parse_network_location("https://media.example.org/album/02.flac").unwrap(),
            NetworkLocation::WebDavUrl {
                url: "https://media.example.org/album/02.flac".to_string()
            }
        );

        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                resolve_smb_uri("smb://nas/music/Jazz/track.flac").unwrap(),
                PathBuf::from(r"\\nas\music\Jazz\track.flac")
            );
        }

        let err = parse_network_location("   ").unwrap_err();
        assert!(matches!(err, AudioError::NetworkUnavailable { .. }));
    }

    #[test]
    fn reports_unavailable_network_share_cleanly() {
        let missing_unc = if cfg!(target_os = "windows") {
            r"\\127.0.0.1\nonexistent_termwave_share_xyz\track.flac"
        } else {
            "/nonexistent_termwave_nas_mount/track.flac"
        };

        let err = NetworkFileSource::open(missing_unc).unwrap_err();
        assert!(
            matches!(err, AudioError::NetworkUnavailable { .. }),
            "expected NetworkUnavailable, got {err:?}"
        );
    }

    #[test]
    fn opens_mounted_network_path_as_network_file_source() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");

        let source =
            NetworkFileSource::open(&fixture.to_string_lossy()).expect("open mounted NAS fixture");
        assert_eq!(source.kind(), SourceKind::NetworkFile);
        assert!(!source.capabilities().is_local);
        assert!(source.capabilities().is_seekable);

        let mut decoder =
            FlacDecoder::from_audio_source(Box::new(source)).expect("decode mounted NAS FLAC");
        assert_eq!(decoder.stream_info().sample_rate, 44_100);
        assert!(decoder.decode_next().unwrap().is_some());
    }

    #[test]
    fn opens_webdav_source_with_basic_auth_and_preserves_local_playback() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let flac_bytes = std::fs::read(&fixture).expect("read flac fixture");
        let total = flac_bytes.len();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind webdav mock port");
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0_u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let has_auth = req
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("authorization: basic "));
                if has_auth {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&flac_bytes);
                } else {
                    let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                }
                let _ = stream.flush();
            }
        });

        let cfg = HttpClientConfig::default()
            .with_basic_auth("nas_user", Some("secret".to_string()))
            .with_recovery_policy(RecoveryPolicy::disabled())
            .with_buffer_config(StreamBufferConfig {
                capacity_bytes: MIN_STREAM_BUFFER_BYTES,
                prebuffer_bytes: 1024,
                read_chunk_size: 1024,
                underrun_timeout_ms: 2_000,
            });
        let webdav_uri = format!("webdav://{addr}/Library/sine.flac");
        let source = NetworkFileSource::open_with_config(&webdav_uri, cfg)
            .expect("open authenticated WebDAV");
        assert_eq!(source.kind(), SourceKind::NetworkFile);
        assert!(source.is_seekable());

        let mut decoder =
            FlacDecoder::from_audio_source(Box::new(source)).expect("decode WebDAV FLAC");
        let mut decoded_samples = 0_usize;
        while let Some(chunk) = decoder.decode_next().unwrap() {
            decoded_samples += chunk.len();
        }
        assert_eq!(decoded_samples, 4_410 * 2);

        server.join().unwrap();

        // Failing a network location does not affect offline local playback.
        let bad_net = NetworkFileSource::open("http://127.0.0.1:9/offline/track.flac");
        assert!(bad_net.is_err());
        let local_dec = FlacDecoder::open(&fixture).expect("local playback stays intact");
        assert_eq!(local_dec.stream_info().sample_rate, 44_100);
    }
}
