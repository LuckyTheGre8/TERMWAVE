//! Local audio file validation.
//!
//! Verifies path validity, existence, regular-file type, readability,
//! and supported container signatures before handing a file to decoders.

use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use super::AudioError;

/// FLAC stream marker magic bytes (`"fLaC"`).
const FLAC_MAGIC: &[u8; 4] = b"fLaC";

/// Supported audio container formats recognized by file validation and scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    /// Free Lossless Audio Codec (`.flac`).
    Flac,
    /// Waveform Audio File Format (`.wav`).
    Wav,
    /// Audio Interchange File Format (`.aiff`, `.aif`, `.aifc`).
    Aiff,
    /// MPEG Layer III Audio (`.mp3`).
    Mp3,
    /// Ogg Vorbis (`.ogg`, `.oga`).
    OggVorbis,
    /// Apple Lossless Audio Codec (`.alac`, `.m4a`).
    Alac,
    /// Advanced Audio Coding (`.aac`, `.m4a`).
    Aac,
}

impl AudioFormat {
    /// Identifies a supported audio format from a file extension without allocating.
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("flac") {
            Some(Self::Flac)
        } else if ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("wave") {
            Some(Self::Wav)
        } else if ext.eq_ignore_ascii_case("aiff")
            || ext.eq_ignore_ascii_case("aif")
            || ext.eq_ignore_ascii_case("aifc")
        {
            Some(Self::Aiff)
        } else if ext.eq_ignore_ascii_case("mp3") {
            Some(Self::Mp3)
        } else if ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga") {
            Some(Self::OggVorbis)
        } else if ext.eq_ignore_ascii_case("alac") {
            Some(Self::Alac)
        } else if ext.eq_ignore_ascii_case("aac") || ext.eq_ignore_ascii_case("m4a") {
            Some(Self::Aac)
        } else {
            None
        }
    }

    /// Identifies a supported audio format from a file path's extension without allocating.
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|value| value.to_str())
            .and_then(Self::from_extension)
    }

    /// Canonical lowercase extension without a leading dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Aiff => "aiff",
            Self::Mp3 => "mp3",
            Self::OggVorbis => "ogg",
            Self::Alac => "alac",
            Self::Aac => "aac",
        }
    }

    /// Canonical MIME type for this audio format.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
            Self::Aiff => "audio/aiff",
            Self::Mp3 => "audio/mpeg",
            Self::OggVorbis => "audio/ogg",
            Self::Alac => "audio/mp4",
            Self::Aac => "audio/aac",
        }
    }

    /// Resolves an HTTP `Content-Type` header value (ignoring parameters like `; charset=...`)
    /// into a recognized [`AudioFormat`].
    pub fn from_mime_type(mime: &str) -> Option<Self> {
        let base = mime.split(';').next()?.trim();
        if base.eq_ignore_ascii_case("audio/flac")
            || base.eq_ignore_ascii_case("audio/x-flac")
            || base.eq_ignore_ascii_case("application/x-flac")
        {
            Some(Self::Flac)
        } else if base.eq_ignore_ascii_case("audio/wav")
            || base.eq_ignore_ascii_case("audio/x-wav")
            || base.eq_ignore_ascii_case("audio/wave")
            || base.eq_ignore_ascii_case("audio/vnd.wave")
        {
            Some(Self::Wav)
        } else if base.eq_ignore_ascii_case("audio/aiff")
            || base.eq_ignore_ascii_case("audio/x-aiff")
        {
            Some(Self::Aiff)
        } else if base.eq_ignore_ascii_case("audio/mpeg")
            || base.eq_ignore_ascii_case("audio/mp3")
            || base.eq_ignore_ascii_case("audio/x-mp3")
        {
            Some(Self::Mp3)
        } else if base.eq_ignore_ascii_case("audio/ogg")
            || base.eq_ignore_ascii_case("application/ogg")
            || base.eq_ignore_ascii_case("audio/vorbis")
            || base.eq_ignore_ascii_case("audio/x-vorbis+ogg")
        {
            Some(Self::OggVorbis)
        } else if base.eq_ignore_ascii_case("audio/alac")
            || base.eq_ignore_ascii_case("audio/x-alac")
        {
            Some(Self::Alac)
        } else if base.eq_ignore_ascii_case("audio/aac")
            || base.eq_ignore_ascii_case("audio/aacp")
            || base.eq_ignore_ascii_case("audio/mp4")
            || base.eq_ignore_ascii_case("audio/x-m4a")
            || base.eq_ignore_ascii_case("audio/m4a")
        {
            Some(Self::Aac)
        } else {
            None
        }
    }

    /// Returns `true` if `header` begins with a valid container magic signature for `self`.
    pub fn has_valid_magic_prefix(self, header: &[u8]) -> bool {
        match self {
            Self::Flac => header.len() >= FLAC_MAGIC.len() && &header[..4] == FLAC_MAGIC,
            Self::Wav => header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WAVE",
            Self::Aiff => {
                header.len() >= 12
                    && &header[..4] == b"FORM"
                    && (&header[8..12] == b"AIFF" || &header[8..12] == b"AIFC")
            }
            Self::Mp3 => {
                (header.len() >= 3 && &header[..3] == b"ID3")
                    || (header.len() >= 2
                        && header[0] == 0xFF
                        && (header[1] & 0xE0) == 0xE0
                        && (header[1] & 0x06) != 0x00)
            }
            Self::OggVorbis => header.len() >= 4 && &header[..4] == b"OggS",
            Self::Alac => header.len() >= 8 && &header[4..8] == b"ftyp",
            Self::Aac => {
                (header.len() >= 8 && &header[4..8] == b"ftyp")
                    || (header.len() >= 2 && header[0] == 0xFF && (header[1] & 0xF0) == 0xF0)
            }
        }
    }
}

impl fmt::Display for AudioFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Flac => "FLAC",
            Self::Wav => "WAV",
            Self::Aiff => "AIFF",
            Self::Mp3 => "MP3",
            Self::OggVorbis => "OGG",
            Self::Alac => "ALAC",
            Self::Aac => "AAC",
        };
        f.write_str(label)
    }
}

/// Metadata produced by validating a local audio file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAudioFile {
    /// Validated path to the audio file.
    pub path: PathBuf,
    /// Detected audio format.
    pub format: AudioFormat,
    /// File size in bytes.
    pub size_bytes: u64,
}

/// Validates a local audio file for existence, readability, and supported format.
///
/// Checks are ordered to surface actionable diagnostics:
/// 1. Non-empty, non-whitespace path check.
/// 2. Filesystem metadata lookup (existence, permissions, path validity).
/// 3. Regular file and non-zero size checks.
/// 4. Open and header-read verification (read permissions and container signature).
pub fn validate_audio_file(path: impl AsRef<Path>) -> Result<ValidatedAudioFile, AudioError> {
    let path = path.as_ref();
    validate_path_syntax(path)?;

    let metadata = fs::metadata(path).map_err(|err| map_io_error(path, "access", err))?;

    if !metadata.is_file() {
        return Err(AudioError::NotAFile {
            path: path.to_path_buf(),
        });
    }

    let size_bytes = metadata.len();
    if size_bytes == 0 {
        return Err(AudioError::EmptyFile {
            path: path.to_path_buf(),
        });
    }

    let format = detect_format_by_extension(path)?;
    verify_readable_header(path, format)?;

    Ok(ValidatedAudioFile {
        path: path.to_path_buf(),
        format,
        size_bytes,
    })
}

/// Rejects obviously invalid path strings before touching the filesystem.
fn validate_path_syntax(path: &Path) -> Result<(), AudioError> {
    let raw = path.as_os_str();
    if raw.is_empty() || path.to_string_lossy().trim().is_empty() {
        return Err(AudioError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path cannot be empty or whitespace-only".to_string(),
        });
    }
    Ok(())
}

/// Detects the expected audio format from the file extension without allocating.
fn detect_format_by_extension(path: &Path) -> Result<AudioFormat, AudioError> {
    if let Some(format) = AudioFormat::from_path(path) {
        return Ok(format);
    }

    match path.extension().and_then(|value| value.to_str()) {
        Some(other) => Err(AudioError::UnsupportedFormat {
            path: path.to_path_buf(),
            reason: format!("extension '.{other}' is not supported"),
        }),
        None => Err(AudioError::UnsupportedFormat {
            path: path.to_path_buf(),
            reason: "missing file extension".to_string(),
        }),
    }
}

/// Opens the file to verify OS read access and validates the container header.
fn verify_readable_header(path: &Path, format: AudioFormat) -> Result<(), AudioError> {
    let mut file = File::open(path).map_err(|err| map_io_error(path, "open", err))?;

    let mut header = [0_u8; 12];
    let bytes_read = read_header_prefix(&mut file, &mut header)
        .map_err(|err| map_io_error(path, "read", err))?;

    if !format.has_valid_magic_prefix(&header[..bytes_read]) {
        let reason = match format {
            AudioFormat::Flac => {
                "file does not begin with a valid 'fLaC' stream marker".to_string()
            }
            other => format!("file does not begin with a valid {other} container signature"),
        };
        return Err(AudioError::UnsupportedFormat {
            path: path.to_path_buf(),
            reason,
        });
    }

    Ok(())
}

/// Reads up to `buf.len()` bytes while retrying `ErrorKind::Interrupted`.
fn read_header_prefix(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

/// Maps filesystem I/O errors into descriptive [`AudioError`] variants.
fn map_io_error(path: &Path, action: &str, err: std::io::Error) -> AudioError {
    #[cfg(windows)]
    if err.raw_os_error() == Some(32) || err.raw_os_error() == Some(33) {
        return AudioError::InvalidPath {
            path: path.to_path_buf(),
            reason: "file is locked by another process (sharing violation)".to_string(),
        };
    }

    match err.kind() {
        ErrorKind::NotFound => AudioError::FileNotFound {
            path: path.to_path_buf(),
        },
        ErrorKind::PermissionDenied => AudioError::PermissionDenied {
            path: path.to_path_buf(),
        },
        ErrorKind::InvalidInput | ErrorKind::NotADirectory => AudioError::InvalidPath {
            path: path.to_path_buf(),
            reason: format!("cannot {action} path: {err}"),
        },
        _ => AudioError::InvalidPath {
            path: path.to_path_buf(),
            reason: format!("failed to {action} file: {err}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "termwave_test_{prefix}_{}_{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temporary test directory");
            Self { path }
        }

        fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let file_path = self.path.join(name);
            let mut file = File::create(&file_path).expect("create test file");
            file.write_all(bytes).expect("write test bytes");
            file_path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn validates_existing_flac_file_case_insensitively() {
        let dir = TempDirGuard::new("valid_flac");
        let path = dir.write_file("Track01.FLAC", b"fLaC\x00\x00\x00\x22payload");

        let validated = validate_audio_file(&path).expect("valid FLAC file should pass");
        assert_eq!(validated.path, path);
        assert_eq!(validated.format, AudioFormat::Flac);
        assert_eq!(validated.size_bytes, 15);
    }

    #[test]
    fn rejects_empty_or_whitespace_path() {
        for raw in ["", "   ", "\t"] {
            let err = validate_audio_file(raw).unwrap_err();
            assert!(matches!(err, AudioError::InvalidPath { .. }));
        }
    }

    #[test]
    fn rejects_missing_file() {
        let dir = TempDirGuard::new("missing");
        let missing = dir.path.join("does_not_exist.flac");

        let err = validate_audio_file(&missing).unwrap_err();
        assert!(matches!(err, AudioError::FileNotFound { .. }));
        assert!(err.to_string().contains("does_not_exist.flac"));
    }

    #[test]
    fn rejects_directory_path() {
        let dir = TempDirGuard::new("dir_not_file");

        let err = validate_audio_file(&dir.path).unwrap_err();
        assert!(matches!(err, AudioError::NotAFile { .. }));
    }

    #[test]
    fn rejects_empty_file() {
        let dir = TempDirGuard::new("empty_file");
        let empty = dir.write_file("empty.flac", b"");

        let err = validate_audio_file(&empty).unwrap_err();
        assert!(matches!(err, AudioError::EmptyFile { .. }));
    }

    #[test]
    fn rejects_unsupported_extension_and_missing_extension() {
        let dir = TempDirGuard::new("unsupported_ext");
        let txt = dir.write_file("notes.txt", b"hello world");
        let wma = dir.write_file("song.wma", b"\x30\x26\xB2\x75");
        let no_ext = dir.write_file("README", b"fLaC1234");

        let err_txt = validate_audio_file(&txt).unwrap_err();
        assert!(matches!(err_txt, AudioError::UnsupportedFormat { .. }));
        assert!(err_txt.to_string().contains(".txt"));

        let err_wma = validate_audio_file(&wma).unwrap_err();
        assert!(matches!(err_wma, AudioError::UnsupportedFormat { .. }));
        assert!(err_wma.to_string().contains(".wma"));

        let err_no_ext = validate_audio_file(&no_ext).unwrap_err();
        assert!(matches!(err_no_ext, AudioError::UnsupportedFormat { .. }));
        assert!(err_no_ext.to_string().contains("missing file extension"));
    }

    #[test]
    fn rejects_flac_extension_with_non_flac_header() {
        let dir = TempDirGuard::new("bad_magic");
        let fake = dir.write_file("fake.flac", b"not actually flac audio");
        let short = dir.write_file("short.flac", b"fLa");

        let err_fake = validate_audio_file(&fake).unwrap_err();
        assert!(matches!(err_fake, AudioError::UnsupportedFormat { .. }));
        assert!(err_fake.to_string().contains("fLaC"));

        let err_short = validate_audio_file(&short).unwrap_err();
        assert!(matches!(err_short, AudioError::UnsupportedFormat { .. }));
    }

    #[test]
    fn maps_permission_denied_cleanly() {
        let err = map_io_error(
            Path::new("locked.flac"),
            "open",
            std::io::Error::from(ErrorKind::PermissionDenied),
        );
        assert!(matches!(err, AudioError::PermissionDenied { .. }));
        assert!(err.to_string().contains("permission denied"));
        assert!(err.to_string().contains("locked.flac"));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_exclusively_locked_file_on_windows() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDirGuard::new("locked_win");
        let path = dir.write_file("locked.flac", b"fLaC\x00\x00\x00\x22payload");

        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("open file with exclusive share_mode(0)");

        let err = validate_audio_file(&path).unwrap_err();
        assert!(matches!(err, AudioError::InvalidPath { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_unreadable_file_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDirGuard::new("chmod_unix");
        let path = dir.write_file("secret.flac", b"fLaC\x00\x00\x00\x22payload");
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&path, perms).unwrap();

        let result = validate_audio_file(&path);

        let mut restore = fs::metadata(&path).unwrap().permissions();
        restore.set_mode(0o644);
        let _ = fs::set_permissions(&path, restore);

        if let Err(err) = result {
            assert!(matches!(err, AudioError::PermissionDenied { .. }));
        }
    }

    #[test]
    fn audio_format_display_and_minimal_four_byte_flac_header() {
        assert_eq!(AudioFormat::Flac.to_string(), "FLAC");

        let dir = TempDirGuard::new("minimal_header");
        let exact_magic = dir.write_file("header_only.flac", b"fLaC");
        let validated =
            validate_audio_file(&exact_magic).expect("4-byte fLaC marker should validate");
        assert_eq!(
            validated,
            ValidatedAudioFile {
                path: exact_magic,
                format: AudioFormat::Flac,
                size_bytes: 4,
            }
        );
    }

    #[test]
    fn validate_audio_file_handles_dot_segments_and_mixed_case_extensions() {
        let dir = TempDirGuard::new("dot_segments");
        let nested = dir.path.join("sub");
        fs::create_dir_all(&nested).expect("create nested dir");
        let target = dir.write_file("Track02.fLaC", b"fLaC\x00\x00\x00\x22data");

        let dotted_path = nested.join("..").join("Track02.fLaC");
        let validated = validate_audio_file(&dotted_path).expect("dotted path should validate");
        assert_eq!(validated.format, AudioFormat::Flac);
        assert_eq!(validated.size_bytes, fs::metadata(&target).unwrap().len());
    }

    #[test]
    fn map_io_error_covers_invalid_input_not_a_dir_and_generic_kinds() {
        let path = Path::new("broken/track.flac");

        let not_found = map_io_error(path, "open", std::io::Error::from(ErrorKind::NotFound));
        assert!(matches!(not_found, AudioError::FileNotFound { .. }));

        let invalid_input =
            map_io_error(path, "open", std::io::Error::from(ErrorKind::InvalidInput));
        assert!(matches!(invalid_input, AudioError::InvalidPath { .. }));
        assert!(invalid_input.to_string().contains("cannot open path"));

        let not_dir = map_io_error(
            path,
            "access",
            std::io::Error::from(ErrorKind::NotADirectory),
        );
        assert!(matches!(not_dir, AudioError::InvalidPath { .. }));
        assert!(not_dir.to_string().contains("cannot access path"));

        let timed_out = map_io_error(path, "read", std::io::Error::from(ErrorKind::TimedOut));
        assert!(matches!(timed_out, AudioError::InvalidPath { .. }));
        assert!(timed_out.to_string().contains("failed to read file"));
    }

    #[test]
    fn validates_multi_codec_magic_signatures_and_rejects_spoofed_containers() {
        let dir = TempDirGuard::new("multi_codec_magic");

        let cases: &[(&str, AudioFormat, &[u8])] = &[
            ("sample.flac", AudioFormat::Flac, b"fLaC\x00\x00\x00\x22"),
            (
                "sample.wav",
                AudioFormat::Wav,
                b"RIFF\x24\x00\x00\x00WAVEfmt ",
            ),
            (
                "sample.aiff",
                AudioFormat::Aiff,
                b"FORM\x00\x00\x00\x10AIFF",
            ),
            (
                "sample.aifc",
                AudioFormat::Aiff,
                b"FORM\x00\x00\x00\x10AIFC",
            ),
            (
                "sample_id3.mp3",
                AudioFormat::Mp3,
                b"ID3\x03\x00\x00\x00\x00",
            ),
            ("sample_sync.mp3", AudioFormat::Mp3, b"\xFF\xFB\x90\x00"),
            ("sample.ogg", AudioFormat::OggVorbis, b"OggS\x00\x02"),
            (
                "sample.alac",
                AudioFormat::Alac,
                b"\x00\x00\x00\x18ftypM4A ",
            ),
            ("sample.m4a", AudioFormat::Aac, b"\x00\x00\x00\x18ftypM4A "),
            ("sample.aac", AudioFormat::Aac, b"\xFF\xF1\x50\x80"),
        ];

        for (name, expected_fmt, bytes) in cases {
            let path = dir.write_file(name, bytes);
            let validated = validate_audio_file(&path).expect("valid container header");
            assert_eq!(validated.format, *expected_fmt);
        }

        // Spoofed/disguised extensions must be rejected cleanly.
        let fake_wav = dir.write_file("disguised.wav", b"fLaC\x00\x00\x00\x22\x00\x00\x00\x00");
        assert!(matches!(
            validate_audio_file(&fake_wav),
            Err(AudioError::UnsupportedFormat { .. })
        ));

        let fake_mp3 = dir.write_file("disguised.mp3", b"NOT_AUDIO_BYTES");
        assert!(matches!(
            validate_audio_file(&fake_mp3),
            Err(AudioError::UnsupportedFormat { .. })
        ));

        let fake_ogg = dir.write_file("disguised.ogg", b"RIFF\x00\x00\x00\x00WAVE");
        assert!(matches!(
            validate_audio_file(&fake_ogg),
            Err(AudioError::UnsupportedFormat { .. })
        ));
    }
}
