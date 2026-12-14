//! Offline M3U and M3U8 playlist parser and serializer.

use std::fs;
use std::path::{Component, Path, PathBuf};

use super::LibraryError;
use super::db::PlaylistTrackRecord;

/// Maximum M3U/M3U8 file size accepted to prevent unbounded allocations (4 MiB).
pub const MAX_M3U_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum number of lines processed from a single M3U/M3U8 playlist.
pub const MAX_M3U_LINES: usize = 50_000;

/// Parsed entry from an `.m3u` or `.m3u8` playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uEntry {
    /// Resolved track file path.
    pub path: PathBuf,
    /// Optional duration hint from `#EXTINF` in whole seconds.
    pub duration_secs: Option<u64>,
    /// Optional track title hint from `#EXTINF`.
    pub title: Option<String>,
    /// Optional artist hint from `#EXTINF` (`Artist - Title`).
    pub artist: Option<String>,
}

/// Non-fatal diagnostic emitted while parsing an `.m3u` / `.m3u8` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum M3uWarning {
    /// A `#EXTINF` or directive line could not be parsed cleanly.
    MalformedDirective {
        /// 1-based line number.
        line: usize,
        /// Raw line content.
        content: String,
    },
    /// A referenced track path does not exist or is not a readable regular file.
    MissingTarget {
        /// 1-based line number.
        line: usize,
        /// Resolved target path.
        path: PathBuf,
    },
    /// The playlist exceeded [`MAX_M3U_LINES`] and was truncated cleanly.
    TruncatedByLimit {
        /// Configured line cap.
        max_lines: usize,
    },
    /// A relative playlist entry attempted to escape the base directory or contained invalid path syntax.
    PathTraversal {
        /// 1-based line number.
        line: usize,
        /// Raw entry path from the playlist.
        target: String,
    },
}

/// Result of parsing an `.m3u` or `.m3u8` playlist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedM3uPlaylist {
    /// `true` if the playlist included an `#EXTM3U` header.
    pub is_extended: bool,
    /// Validated track entries in playlist order.
    pub entries: Vec<M3uEntry>,
    /// Non-fatal warnings encountered during parsing/validation.
    pub warnings: Vec<M3uWarning>,
}

/// Reads and parses an `.m3u` or `.m3u8` file from disk, resolving relative paths
/// against the playlist's parent directory and validating that targets exist.
pub fn parse_m3u_file(path: impl AsRef<Path>) -> Result<ParsedM3uPlaylist, LibraryError> {
    let path = path.as_ref();
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_M3U_FILE_BYTES {
        return Err(LibraryError::Unavailable(format!(
            "playlist file '{}' exceeds {} byte limit",
            path.display(),
            MAX_M3U_FILE_BYTES
        )));
    }
    let content = fs::read_to_string(path)?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    Ok(parse_m3u_str_with_options(&content, base_dir, true))
}

/// Parses M3U/M3U8 content using `base_dir` for relative paths without checking disk existence.
pub fn parse_m3u_str(content: &str, base_dir: &Path) -> ParsedM3uPlaylist {
    parse_m3u_str_with_options(content, base_dir, false)
}

/// Parses M3U/M3U8 content with optional filesystem target validation.
pub fn parse_m3u_str_with_options(
    content: &str,
    base_dir: &Path,
    verify_files_exist: bool,
) -> ParsedM3uPlaylist {
    let mut parsed = ParsedM3uPlaylist::default();
    let mut pending_extinf: Option<(Option<u64>, Option<String>, Option<String>)> = None;

    let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for (idx, raw_line) in stripped.lines().enumerate() {
        if idx >= MAX_M3U_LINES {
            parsed.warnings.push(M3uWarning::TruncatedByLimit {
                max_lines: MAX_M3U_LINES,
            });
            break;
        }

        let line_num = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if line == "#EXTM3U" {
            parsed.is_extended = true;
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            match parse_extinf_directive(rest) {
                Some(info) => pending_extinf = Some(info),
                None => {
                    pending_extinf = None;
                    parsed.warnings.push(M3uWarning::MalformedDirective {
                        line: line_num,
                        content: line.to_string(),
                    });
                }
            }
            continue;
        }

        if line.starts_with('#') {
            continue;
        }

        let (duration_secs, title, artist) = pending_extinf.take().unwrap_or((None, None, None));
        let resolved = match resolve_m3u_entry_path(base_dir, line) {
            Ok(path) => path,
            Err(M3uPathRejection::NullByte) => {
                parsed.warnings.push(M3uWarning::MalformedDirective {
                    line: line_num,
                    content: line.to_string(),
                });
                continue;
            }
            Err(M3uPathRejection::Traversal) => {
                parsed.warnings.push(M3uWarning::PathTraversal {
                    line: line_num,
                    target: line.to_string(),
                });
                continue;
            }
        };

        if verify_files_exist && !resolved.is_file() {
            parsed.warnings.push(M3uWarning::MissingTarget {
                line: line_num,
                path: resolved,
            });
            continue;
        }

        parsed.entries.push(M3uEntry {
            path: resolved,
            duration_secs,
            title,
            artist,
        });
    }

    parsed
}

/// Serializes `entries` into `#EXTM3U` UTF-8 (`M3U8`) playlist text.
pub fn serialize_m3u8(entries: &[M3uEntry], base_dir: Option<&Path>) -> String {
    let mut out = String::from("#EXTM3U\n");
    for entry in entries {
        let secs = entry
            .duration_secs
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-1".to_string());
        let display = match (&entry.artist, &entry.title) {
            (Some(artist), Some(title)) => format!("{artist} - {title}"),
            (None, Some(title)) => title.clone(),
            (Some(artist), None) => artist.clone(),
            (None, None) => entry
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Track".to_string()),
        };
        out.push_str(&format!("#EXTINF:{secs},{display}\n"));

        let path_to_write = base_dir
            .and_then(|dir| make_relative_path(dir, &entry.path))
            .unwrap_or_else(|| entry.path.clone());
        out.push_str(&path_to_write.to_string_lossy());
        out.push('\n');
    }
    out
}

/// Converts [`PlaylistTrackRecord`] rows into [`M3uEntry`] values for export.
pub fn entries_from_playlist_tracks(tracks: &[PlaylistTrackRecord]) -> Vec<M3uEntry> {
    tracks
        .iter()
        .map(|row| M3uEntry {
            path: PathBuf::from(&row.track.source_path),
            duration_secs: row.track.duration_ms.map(|ms| ms / 1000),
            title: row.track.title.clone(),
            artist: row.track.artist.clone(),
        })
        .collect()
}

/// Writes `entries` to an `.m3u8` / `.m3u` file at `path`.
pub fn write_m3u8_file(
    path: impl AsRef<Path>,
    entries: &[M3uEntry],
    use_relative_paths: bool,
) -> Result<(), LibraryError> {
    let path = path.as_ref();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let base_dir = if use_relative_paths {
        path.parent()
    } else {
        None
    };
    let text = serialize_m3u8(entries, base_dir);
    fs::write(path, text)?;
    Ok(())
}

fn parse_extinf_directive(rest: &str) -> Option<(Option<u64>, Option<String>, Option<String>)> {
    let (dur_raw, label_raw) = rest.split_once(',')?;
    let dur_trimmed = dur_raw.trim();
    let duration_secs = if let Ok(signed) = dur_trimmed.parse::<i64>() {
        if signed >= 0 {
            Some(signed as u64)
        } else {
            None
        }
    } else if let Ok(float_secs) = dur_trimmed.parse::<f64>() {
        if float_secs.is_finite() && float_secs >= 0.0 {
            Some(float_secs.round() as u64)
        } else {
            None
        }
    } else {
        return None;
    };

    let label = label_raw.trim();
    if label.is_empty() {
        return Some((duration_secs, None, None));
    }

    if let Some((artist, title)) = label.split_once(" - ") {
        let artist = artist.trim();
        let title = title.trim();
        Some((
            duration_secs,
            (!title.is_empty()).then(|| title.to_string()),
            (!artist.is_empty()).then(|| artist.to_string()),
        ))
    } else {
        Some((duration_secs, Some(label.to_string()), None))
    }
}

enum M3uPathRejection {
    NullByte,
    Traversal,
}

fn resolve_m3u_entry_path(base_dir: &Path, raw: &str) -> Result<PathBuf, M3uPathRejection> {
    if raw.contains('\0') {
        return Err(M3uPathRejection::NullByte);
    }
    // Normalize Windows backslashes on POSIX hosts while keeping Windows drive prefixes intact.
    let normalized_str = if std::path::MAIN_SEPARATOR == '/' {
        raw.replace('\\', "/")
    } else {
        raw.replace('/', "\\")
    };
    let candidate = PathBuf::from(&normalized_str);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        let candidate_norm = normalize_lexical_path(&candidate);
        if candidate.has_root()
            || candidate_norm
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(M3uPathRejection::Traversal);
        }
        base_dir.join(candidate)
    };
    Ok(normalize_lexical_path(&joined))
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => {
                    stack.push(component);
                }
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for component in stack {
        out.push(component.as_os_str());
    }
    out
}

fn make_relative_path(base_dir: &Path, target: &Path) -> Option<PathBuf> {
    let base_norm = normalize_lexical_path(base_dir);
    let target_norm = normalize_lexical_path(target);
    target_norm
        .strip_prefix(&base_norm)
        .ok()
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extm3u_utf8_paths_and_extinf_hints() {
        let content = "\u{FEFF}#EXTM3U\n\
                       #EXTINF:245,Miles Davis - So What\n\
                       jazz/01 - So What.flac\n\
                       #EXTINF:-1,Café del Mar\n\
                       ambient\\track_02.flac\n";

        let base = Path::new("/library/playlists");
        let parsed = parse_m3u_str(content, base);

        assert!(parsed.is_extended);
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.entries.len(), 2);

        assert_eq!(parsed.entries[0].duration_secs, Some(245));
        assert_eq!(parsed.entries[0].artist.as_deref(), Some("Miles Davis"));
        assert_eq!(parsed.entries[0].title.as_deref(), Some("So What"));
        assert_eq!(
            parsed.entries[0].path,
            normalize_lexical_path(&base.join("jazz").join("01 - So What.flac"))
        );

        assert_eq!(parsed.entries[1].duration_secs, None);
        assert_eq!(parsed.entries[1].title.as_deref(), Some("Café del Mar"));
    }

    #[test]
    fn emits_non_fatal_warnings_for_malformed_lines_and_missing_files() {
        let temp_dir = std::env::temp_dir().join("termwave_phase72_m3u_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let existing = temp_dir.join("valid.flac");
        fs::write(&existing, b"fLaC").unwrap();

        let m3u_path = temp_dir.join("mix.m3u8");
        let m3u_body = "#EXTM3U\n\
                        #EXTINF:not_a_number,Bad\n\
                        valid.flac\n\
                        #EXTINF:120,Missing Song\n\
                        missing.flac\n";
        fs::write(&m3u_path, m3u_body).unwrap();

        let parsed = parse_m3u_file(&m3u_path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].path, normalize_lexical_path(&existing));
        assert_eq!(parsed.warnings.len(), 2);
        assert!(matches!(
            parsed.warnings[0],
            M3uWarning::MalformedDirective { line: 2, .. }
        ));
        assert!(matches!(
            parsed.warnings[1],
            M3uWarning::MissingTarget { line: 5, .. }
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn round_trips_m3u8_serialization_with_relative_paths() {
        let temp_dir = std::env::temp_dir().join("termwave_phase72_m3u_roundtrip");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(temp_dir.join("albums")).unwrap();

        let track = temp_dir.join("albums").join("track.flac");
        fs::write(&track, b"fLaC").unwrap();

        let playlist_file = temp_dir.join("favorites.m3u8");
        let entries = vec![M3uEntry {
            path: track.clone(),
            duration_secs: Some(300),
            title: Some("Blue in Green".to_string()),
            artist: Some("Miles Davis".to_string()),
        }];

        write_m3u8_file(&playlist_file, &entries, true).unwrap();
        let written = fs::read_to_string(&playlist_file).unwrap();
        assert!(written.starts_with("#EXTM3U\n"));
        assert!(written.contains("#EXTINF:300,Miles Davis - Blue in Green\n"));

        let reparsed = parse_m3u_file(&playlist_file).unwrap();
        assert_eq!(reparsed.entries.len(), 1);
        assert_eq!(reparsed.entries[0].path, normalize_lexical_path(&track));
        assert_eq!(reparsed.entries[0].title.as_deref(), Some("Blue in Green"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn rejects_relative_path_traversal_and_nul_bytes_safely() {
        let base = Path::new("/music/playlists");
        let content = "#EXTM3U\n\
                       #EXTINF:120,Escape Unix\n\
                       ../../etc/passwd\n\
                       #EXTINF:130,Escape Nested\n\
                       sub\\..\\..\\outside.flac\n\
                       #EXTINF:140,Nul Byte\n\
                       bad\0track.flac\n\
                       #EXTINF:150,Allowed In-Tree Normalization\n\
                       albums/../albums/safe.flac\n";

        let parsed = parse_m3u_str(content, base);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].path,
            normalize_lexical_path(&base.join("albums").join("safe.flac"))
        );
        assert!(parsed.warnings.iter().any(|w| matches!(
            w,
            M3uWarning::PathTraversal { target, .. } if target == "../../etc/passwd"
        )));
        assert!(parsed.warnings.iter().any(|w| matches!(
            w,
            M3uWarning::PathTraversal { target, .. } if target.contains("outside.flac")
        )));
        assert!(parsed.warnings.iter().any(|w| matches!(
            w,
            M3uWarning::MalformedDirective { content, .. } if content.contains('\0')
        )));
    }

    #[test]
    fn caps_pathological_m3u_line_count_without_unbounded_allocation() {
        let mut content = String::from("#EXTM3U\n");
        for i in 0..(MAX_M3U_LINES + 250) {
            content.push_str(&format!("track_{i}.flac\n"));
        }

        let parsed = parse_m3u_str(&content, Path::new("/music"));
        assert!(parsed.entries.len() < MAX_M3U_LINES);
        assert!(parsed.warnings.iter().any(|w| matches!(
            w,
            M3uWarning::TruncatedByLimit {
                max_lines
            } if *max_lines == MAX_M3U_LINES
        )));
    }
}
