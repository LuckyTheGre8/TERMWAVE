//! Pure, bounded CUE sheet metadata parser.
//!
//! Supports UTF-8 BOM, `FILE`, `TRACK`, `INDEX 00` / `INDEX 01` (`mm:ss:ff` at
//! 75 CD frames/sec), `TITLE`, `PERFORMER`, `REM DATE`, and `REM GENRE`.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::MetadataError;

/// Maximum CUE sheet file size accepted (1 MiB).
pub const MAX_CUE_FILE_BYTES: u64 = 1024 * 1024;

/// Maximum number of lines parsed from a single CUE sheet.
pub const MAX_CUE_LINES: usize = 10_000;

/// CD-DA frame rate used by CUE `mm:ss:ff` timestamps.
pub const CD_FRAMES_PER_SECOND: u64 = 75;

/// Parsed track entry from a CUE sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueTrack {
    /// 1-based track number from `TRACK <nn> AUDIO`.
    pub number: u32,
    /// Track title (`TITLE` inside `TRACK`).
    pub title: Option<String>,
    /// Track performer (`PERFORMER` inside `TRACK`, falling back to album performer).
    pub performer: Option<String>,
    /// Resolved audio file backing this CUE track.
    pub file_path: PathBuf,
    /// Optional pre-gap timestamp (`INDEX 00`) relative to `file_path`.
    pub pregap_offset: Option<Duration>,
    /// Track audio start timestamp (`INDEX 01`) relative to `file_path`.
    pub start_offset: Duration,
    /// Derived end timestamp relative to `file_path`, or `None` for the final track in a file.
    pub end_offset: Option<Duration>,
}

/// Parsed CUE sheet metadata and virtual track table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CueSheet {
    /// Album title (`TITLE` at disc scope).
    pub album_title: Option<String>,
    /// Album performer (`PERFORMER` at disc scope).
    pub album_performer: Option<String>,
    /// Optional release date (`REM DATE`).
    pub date: Option<String>,
    /// Optional genre (`REM GENRE`).
    pub genre: Option<String>,
    /// Referenced audio files in declaration order.
    pub files: Vec<PathBuf>,
    /// Parsed tracks in declaration order.
    pub tracks: Vec<CueTrack>,
}

/// Reads and parses a `.cue` file from disk, validating that referenced `FILE` targets exist.
pub fn parse_cue_file(path: impl AsRef<Path>) -> Result<CueSheet, MetadataError> {
    let path = path.as_ref();
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(MetadataError::FileNotFound {
                path: path.to_path_buf(),
            });
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(MetadataError::PermissionDenied {
                path: path.to_path_buf(),
            });
        }
        Err(err) => return Err(MetadataError::Io(err)),
    };

    if meta.len() > MAX_CUE_FILE_BYTES {
        return Err(MetadataError::ReadFailed(format!(
            "CUE sheet '{}' exceeds {} byte limit",
            path.display(),
            MAX_CUE_FILE_BYTES
        )));
    }

    let content = fs::read_to_string(path)?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    parse_cue_str_with_options(&content, base_dir, true)
}

/// Parses CUE sheet text using `base_dir` for relative `FILE` paths without disk existence checks.
pub fn parse_cue_str(content: &str, base_dir: &Path) -> Result<CueSheet, MetadataError> {
    parse_cue_str_with_options(content, base_dir, false)
}

/// Parses CUE sheet text with optional target-file existence validation.
pub fn parse_cue_str_with_options(
    content: &str,
    base_dir: &Path,
    verify_files_exist: bool,
) -> Result<CueSheet, MetadataError> {
    #[derive(Debug)]
    struct PendingTrack {
        number: u32,
        title: Option<String>,
        performer: Option<String>,
        file_path: PathBuf,
        pregap_offset: Option<Duration>,
        start_offset: Option<Duration>,
    }

    let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut sheet = CueSheet::default();
    let mut current_file: Option<PathBuf> = None;
    let mut current_track: Option<PendingTrack> = None;
    let mut last_start_in_file: Option<(PathBuf, Duration)> = None;

    let finalize_track = |pending: PendingTrack,
                          last_start: &mut Option<(PathBuf, Duration)>,
                          tracks: &mut Vec<CueTrack>,
                          album_performer: &Option<String>,
                          line_hint: usize|
     -> Result<(), MetadataError> {
        let start_offset = pending.start_offset.ok_or_else(|| {
            MetadataError::ReadFailed(format!(
                "line {line_hint}: TRACK {:02} missing INDEX 01",
                pending.number
            ))
        })?;
        if let Some(pregap) = pending.pregap_offset
            && start_offset < pregap
        {
            return Err(MetadataError::ReadFailed(format!(
                "line {line_hint}: TRACK {:02} INDEX 01 precedes INDEX 00",
                pending.number
            )));
        }
        if let Some((prev_file, prev_start)) = last_start.as_ref()
            && prev_file == &pending.file_path
            && start_offset <= *prev_start
        {
            return Err(MetadataError::ReadFailed(format!(
                "line {line_hint}: non-monotonic INDEX timestamp on TRACK {:02}",
                pending.number
            )));
        }
        *last_start = Some((pending.file_path.clone(), start_offset));

        if let Some(prev) = tracks.last_mut()
            && prev.file_path == pending.file_path
        {
            let boundary = pending
                .pregap_offset
                .filter(|&p| p >= prev.start_offset)
                .unwrap_or(start_offset);
            prev.end_offset = Some(boundary);
        }

        tracks.push(CueTrack {
            number: pending.number,
            title: pending.title,
            performer: pending.performer.or_else(|| album_performer.clone()),
            file_path: pending.file_path,
            pregap_offset: pending.pregap_offset,
            start_offset,
            end_offset: None,
        });
        Ok(())
    };

    for (idx, raw_line) in stripped.lines().enumerate() {
        if idx >= MAX_CUE_LINES {
            return Err(MetadataError::ReadFailed(format!(
                "CUE sheet exceeds maximum line limit ({MAX_CUE_LINES})"
            )));
        }
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let tokens = tokenize_cue_line(trimmed, line_num)?;
        if tokens.is_empty() {
            continue;
        }

        let cmd = tokens[0].to_ascii_uppercase();
        match cmd.as_str() {
            "REM" => {
                if tokens.len() >= 3 {
                    let key = tokens[1].to_ascii_uppercase();
                    let val = tokens[2..].join(" ");
                    match key.as_str() {
                        "DATE" => sheet.date = Some(val),
                        "GENRE" => sheet.genre = Some(val),
                        _ => {}
                    }
                }
            }
            "TITLE" => {
                let value = tokens.get(1).ok_or_else(|| {
                    MetadataError::ReadFailed(format!("line {line_num}: TITLE missing argument"))
                })?;
                if let Some(track) = current_track.as_mut() {
                    track.title = Some(value.clone());
                } else {
                    sheet.album_title = Some(value.clone());
                }
            }
            "PERFORMER" => {
                let value = tokens.get(1).ok_or_else(|| {
                    MetadataError::ReadFailed(format!(
                        "line {line_num}: PERFORMER missing argument"
                    ))
                })?;
                if let Some(track) = current_track.as_mut() {
                    track.performer = Some(value.clone());
                } else {
                    sheet.album_performer = Some(value.clone());
                }
            }
            "FILE" => {
                if let Some(pending) = current_track.take() {
                    finalize_track(
                        pending,
                        &mut last_start_in_file,
                        &mut sheet.tracks,
                        &sheet.album_performer,
                        line_num,
                    )?;
                }
                let raw_target = tokens.get(1).ok_or_else(|| {
                    MetadataError::ReadFailed(format!("line {line_num}: FILE missing target path"))
                })?;
                let resolved = resolve_cue_file_path(base_dir, raw_target, line_num)?;
                if verify_files_exist && !resolved.is_file() {
                    return Err(MetadataError::FileNotFound { path: resolved });
                }
                if !sheet.files.contains(&resolved) {
                    sheet.files.push(resolved.clone());
                }
                current_file = Some(resolved);
            }
            "TRACK" => {
                if let Some(pending) = current_track.take() {
                    finalize_track(
                        pending,
                        &mut last_start_in_file,
                        &mut sheet.tracks,
                        &sheet.album_performer,
                        line_num,
                    )?;
                }
                let file_path = current_file.clone().ok_or_else(|| {
                    MetadataError::ReadFailed(format!(
                        "line {line_num}: TRACK declared before any FILE directive"
                    ))
                })?;
                let num_str = tokens.get(1).ok_or_else(|| {
                    MetadataError::ReadFailed(format!("line {line_num}: TRACK missing number"))
                })?;
                let number: u32 = num_str.parse().map_err(|_| {
                    MetadataError::ReadFailed(format!(
                        "line {line_num}: invalid TRACK number '{num_str}'"
                    ))
                })?;
                current_track = Some(PendingTrack {
                    number,
                    title: None,
                    performer: None,
                    file_path,
                    pregap_offset: None,
                    start_offset: None,
                });
            }
            "INDEX" => {
                let track = current_track.as_mut().ok_or_else(|| {
                    MetadataError::ReadFailed(format!(
                        "line {line_num}: INDEX declared outside of a TRACK block"
                    ))
                })?;
                let idx_num_str = tokens.get(1).ok_or_else(|| {
                    MetadataError::ReadFailed(format!("line {line_num}: INDEX missing index code"))
                })?;
                let idx_num: u32 = idx_num_str.parse().map_err(|_| {
                    MetadataError::ReadFailed(format!(
                        "line {line_num}: invalid INDEX code '{idx_num_str}'"
                    ))
                })?;
                let ts_str = tokens.get(2).ok_or_else(|| {
                    MetadataError::ReadFailed(format!("line {line_num}: INDEX missing timestamp"))
                })?;
                let offset = parse_cue_timestamp(ts_str, line_num)?;
                match idx_num {
                    0 => track.pregap_offset = Some(offset),
                    1 => track.start_offset = Some(offset),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if let Some(pending) = current_track.take() {
        finalize_track(
            pending,
            &mut last_start_in_file,
            &mut sheet.tracks,
            &sheet.album_performer,
            stripped.lines().count().max(1),
        )?;
    }

    if sheet.files.is_empty() || sheet.tracks.is_empty() {
        return Err(MetadataError::ReadFailed(
            "CUE sheet must contain at least one FILE and one TRACK".to_string(),
        ));
    }

    Ok(sheet)
}

/// Parses a CUE `mm:ss:ff` timestamp (75 CD frames/second) into a [`Duration`].
pub fn parse_cue_timestamp(raw: &str, line_num: usize) -> Result<Duration, MetadataError> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 3 {
        return Err(MetadataError::ReadFailed(format!(
            "line {line_num}: malformed CUE timestamp '{raw}' (expected mm:ss:ff)"
        )));
    }
    let minutes: u64 = parts[0].parse().map_err(|_| {
        MetadataError::ReadFailed(format!("line {line_num}: invalid minutes in '{raw}'"))
    })?;
    let seconds: u64 = parts[1].parse().map_err(|_| {
        MetadataError::ReadFailed(format!("line {line_num}: invalid seconds in '{raw}'"))
    })?;
    let frames: u64 = parts[2].parse().map_err(|_| {
        MetadataError::ReadFailed(format!("line {line_num}: invalid frames in '{raw}'"))
    })?;

    if seconds >= 60 || frames >= CD_FRAMES_PER_SECOND {
        return Err(MetadataError::ReadFailed(format!(
            "line {line_num}: out-of-range CUE timestamp '{raw}'"
        )));
    }

    let whole_secs = minutes.saturating_mul(60).saturating_add(seconds);
    let subsec_nanos = (frames * 1_000_000_000) / CD_FRAMES_PER_SECOND;
    Ok(Duration::from_secs(whole_secs) + Duration::from_nanos(subsec_nanos))
}

fn tokenize_cue_line(line: &str, line_num: usize) -> Result<Vec<String>, MetadataError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\'
                && let Some(&next) = chars.peek()
                && (next == '"' || next == '\\')
            {
                current.push(next);
                chars.next();
                continue;
            }
            if ch == '"' {
                in_quotes = false;
                tokens.push(std::mem::take(&mut current));
            } else {
                current.push(ch);
            }
        } else if ch == '"' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            in_quotes = true;
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }

    if in_quotes {
        return Err(MetadataError::ReadFailed(format!(
            "line {line_num}: unterminated quoted string"
        )));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

fn resolve_cue_file_path(
    base_dir: &Path,
    raw: &str,
    line_num: usize,
) -> Result<PathBuf, MetadataError> {
    if raw.contains('\0') {
        return Err(MetadataError::ReadFailed(format!(
            "line {line_num}: FILE target contains invalid NUL byte"
        )));
    }
    let normalized = if std::path::MAIN_SEPARATOR == '/' {
        raw.replace('\\', "/")
    } else {
        raw.replace('/', "\\")
    };
    let candidate = PathBuf::from(&normalized);
    if candidate.is_absolute() {
        Ok(candidate)
    } else {
        let candidate_norm = normalize_cue_lexical_path(&candidate);
        if candidate.has_root()
            || candidate_norm
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(MetadataError::ReadFailed(format!(
                "line {line_num}: FILE target '{raw}' escapes CUE base directory"
            )));
        }
        Ok(normalize_cue_lexical_path(&base_dir.join(candidate)))
    }
}

fn normalize_cue_lexical_path(path: &Path) -> PathBuf {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multitrack_cue_sheet_with_bom_pregap_and_quoted_titles() {
        let cue = "\u{FEFF}REM GENRE Jazz\n\
                   REM DATE 1959\n\
                   PERFORMER \"Miles Davis\"\n\
                   TITLE \"Kind of Blue\"\n\
                   FILE \"Kind of Blue.flac\" WAVE\n\
                     TRACK 01 AUDIO\n\
                       TITLE \"So \\\"What\\\"\"\n\
                       INDEX 01 00:00:00\n\
                     TRACK 02 AUDIO\n\
                       TITLE \"Freddie Freeloader\"\n\
                       PERFORMER \"Miles Davis Quintet\"\n\
                       INDEX 00 09:20:00\n\
                       INDEX 01 09:22:37\n\
                     TRACK 03 AUDIO\n\
                       TITLE \"Blue in Green\"\n\
                       INDEX 01 19:08:74\n";

        let base = Path::new("/music/Miles Davis");
        let parsed = parse_cue_str(cue, base).unwrap();

        assert_eq!(parsed.album_title.as_deref(), Some("Kind of Blue"));
        assert_eq!(parsed.album_performer.as_deref(), Some("Miles Davis"));
        assert_eq!(parsed.date.as_deref(), Some("1959"));
        assert_eq!(parsed.genre.as_deref(), Some("Jazz"));
        assert_eq!(parsed.files, vec![base.join("Kind of Blue.flac")]);
        assert_eq!(parsed.tracks.len(), 3);

        assert_eq!(parsed.tracks[0].number, 1);
        assert_eq!(parsed.tracks[0].title.as_deref(), Some("So \"What\""));
        assert_eq!(parsed.tracks[0].performer.as_deref(), Some("Miles Davis"));
        assert_eq!(parsed.tracks[0].start_offset, Duration::ZERO);
        assert_eq!(
            parsed.tracks[0].end_offset,
            Some(Duration::from_secs(9 * 60 + 20))
        );

        assert_eq!(parsed.tracks[1].number, 2);
        assert_eq!(
            parsed.tracks[1].performer.as_deref(),
            Some("Miles Davis Quintet")
        );
        assert_eq!(
            parsed.tracks[1].pregap_offset,
            Some(Duration::from_secs(9 * 60 + 20))
        );
        let expected_t2 =
            Duration::from_secs(9 * 60 + 22) + Duration::from_nanos((37 * 1_000_000_000) / 75);
        assert_eq!(parsed.tracks[1].start_offset, expected_t2);

        assert_eq!(parsed.tracks[2].end_offset, None);
    }

    #[test]
    fn rejects_non_monotonic_timestamps_malformed_syntax_and_missing_file_targets() {
        let base = Path::new("/music");

        let non_monotonic = "FILE \"disc.flac\" WAVE\n\
                             TRACK 01 AUDIO\n\
                               INDEX 01 03:00:00\n\
                             TRACK 02 AUDIO\n\
                               INDEX 01 02:59:00\n";
        assert!(matches!(
            parse_cue_str(non_monotonic, base),
            Err(MetadataError::ReadFailed(_))
        ));

        let unterminated =
            "TITLE \"Unclosed\nFILE \"disc.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
        assert!(matches!(
            parse_cue_str(unterminated, base),
            Err(MetadataError::ReadFailed(_))
        ));

        let bad_frames = "FILE \"disc.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:10:75\n";
        assert!(matches!(
            parse_cue_str(bad_frames, base),
            Err(MetadataError::ReadFailed(_))
        ));

        let temp_dir = std::env::temp_dir().join("termwave_phase74_missing_target_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let cue_path = temp_dir.join("album.cue");
        fs::write(
            &cue_path,
            "FILE \"missing_audio.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        )
        .unwrap();

        assert!(matches!(
            parse_cue_file(&cue_path),
            Err(MetadataError::FileNotFound { .. })
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn rejects_pathological_cue_inputs_and_relative_file_traversal() {
        let base = Path::new("/library/album");

        let traversal = "FILE \"../../etc/passwd\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
        assert!(matches!(
            parse_cue_str(traversal, base),
            Err(MetadataError::ReadFailed(msg)) if msg.contains("escapes CUE base directory")
        ));

        let nested_traversal =
            "FILE \"disc1/../../secret.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
        assert!(matches!(
            parse_cue_str(nested_traversal, base),
            Err(MetadataError::ReadFailed(msg)) if msg.contains("escapes CUE base directory")
        ));

        let nul_target = "FILE \"evil\0.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
        assert!(matches!(
            parse_cue_str(nul_target, base),
            Err(MetadataError::ReadFailed(msg)) if msg.contains("NUL")
        ));

        let track_before_file = "TRACK 01 AUDIO\nINDEX 01 00:00:00\n";
        assert!(matches!(
            parse_cue_str(track_before_file, base),
            Err(MetadataError::ReadFailed(_))
        ));

        let mut huge_cue =
            String::from("FILE \"album.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n");
        for i in 0..=MAX_CUE_LINES {
            huge_cue.push_str(&format!("REM LINE {i}\n"));
        }
        assert!(matches!(
            parse_cue_str(&huge_cue, base),
            Err(MetadataError::ReadFailed(msg)) if msg.contains("maximum line limit")
        ));
    }
}
