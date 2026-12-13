//! Network-hosted music library discovery and remote metadata indexing.
//!
//! Supports:
//! - **WebDAV** (`http://`, `https://`, `webdav://`, `webdavs://`) via HTTP `PROPFIND`
//!   (`Depth: 1`) directory traversal with optional HTTP Basic Authentication.
//! - **SMB / NAS Shares** via Windows UNC paths (`\\server\share`), mounted CIFS/GVFS
//!   directories, and `smb://` URI translation.
//!
//! Unavailable network locations never abort local library scans or interrupt local
//! playback, and cached database entries belonging to offline network roots are
//! preserved until those network roots come back online.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use reqwest::Method;
use reqwest::blocking::Client;
use reqwest::header::HeaderValue;
use walkdir::WalkDir;

use crate::audio::{
    HttpClientConfig, HttpStreamSource, MIN_STREAM_BUFFER_BYTES, RecoveryPolicy,
    StreamBufferConfig, resolve_smb_uri,
};
use crate::metadata::{TrackMetadata, extract_metadata_or_default};

use super::LibraryError;
use super::db::{
    LibraryDatabase, NewTrackRecord, TrackRecord, delete_track_by_id_conn, list_tracks_conn,
    prune_orphaned_albums_and_artists_conn, upsert_album_conn, upsert_artist_conn,
    upsert_track_conn,
};
use super::indexer::{IndexOptions, IndexSummary};
use super::scanner::{ScanWarning, ScannedAudioFormat};

/// Default HTTP `PROPFIND` depth sent per directory query (`1` = immediate children).
const WEBDAV_PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:resourcetype/>
    <D:getcontentlength/>
    <D:getlastmodified/>
  </D:prop>
</D:propfind>"#;

/// Configured root location of a network-hosted music library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkLibraryRoot {
    /// WebDAV HTTP/HTTPS library root supporting `PROPFIND` traversal and optional Basic Auth.
    WebDav {
        /// Base WebDAV URL (e.g. `https://nas.local/remote.php/dav/files/user/Music/`).
        url: String,
        /// Optional Basic Auth username.
        username: Option<String>,
        /// Optional Basic Auth password.
        password: Option<String>,
    },
    /// NAS / SMB share via Windows UNC (`\\server\share`), mounted path (`/mnt/nas`), or `smb://`.
    SmbOrMount {
        /// Share UNC path, local mount point, or `smb://` URI.
        location: String,
    },
}

impl NetworkLibraryRoot {
    /// Creates an unauthenticated WebDAV library root.
    pub fn webdav(url: impl Into<String>) -> Self {
        Self::WebDav {
            url: url.into(),
            username: None,
            password: None,
        }
    }

    /// Creates a WebDAV library root with HTTP Basic authentication.
    pub fn webdav_with_auth(
        url: impl Into<String>,
        username: impl Into<String>,
        password: Option<String>,
    ) -> Self {
        Self::WebDav {
            url: url.into(),
            username: Some(username.into()),
            password,
        }
    }

    /// Creates an SMB / NAS mount library root.
    pub fn smb(location: impl Into<String>) -> Self {
        Self::SmbOrMount {
            location: location.into(),
        }
    }

    /// Returns a human-readable identifier for this network root.
    pub fn label(&self) -> &str {
        match self {
            Self::WebDav { url, .. } => url,
            Self::SmbOrMount { location } => location,
        }
    }
}

/// Options controlling network library discovery and remote metadata extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkScanOptions {
    /// Maximum recursive directory depth under each root (`0` = root directory only).
    pub max_depth: usize,
    /// Connection timeout applied to HTTP/WebDAV endpoints.
    pub connect_timeout: Duration,
    /// Request timeout applied to `PROPFIND` directory listings and header probes.
    pub request_timeout: Duration,
    /// Whether to progressively probe remote FLAC headers to extract tags/technical metadata.
    pub extract_remote_metadata: bool,
    /// Whether to include hidden dot-entries (`.*`).
    pub include_hidden: bool,
}

impl Default for NetworkScanOptions {
    fn default() -> Self {
        Self {
            max_depth: 8,
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(15),
            extract_remote_metadata: true,
            include_hidden: false,
        }
    }
}

/// Reachability status reported for a scanned network library root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkRootHealth {
    /// Root responded cleanly and yielded the recorded number of tracks.
    Available {
        /// Number of audio tracks discovered under this root.
        tracks_discovered: usize,
    },
    /// Root was offline, timed out, returned an HTTP error, or could not be accessed.
    Unavailable {
        /// Diagnostic description of why the network root could not be reached.
        reason: String,
    },
}

/// A discovered remote or NAS-hosted audio track with extracted metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTrackEntry {
    /// Canonical URI or mounted filesystem path used as `source_path` in SQLite.
    pub source_uri: String,
    /// Normalized root prefix used to reconcile tracks only under reachable roots.
    pub root_prefix: String,
    /// File size in bytes when reported by WebDAV `getcontentlength` or filesystem metadata.
    pub size_bytes: u64,
    /// Last modification timestamp (Unix seconds) when available.
    pub modified_unix: Option<i64>,
    /// Extracted track tags and technical stream properties.
    pub metadata: TrackMetadata,
}

/// Result of scanning one or more network library roots.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkScanSummary {
    /// Discovered remote FLAC tracks sorted deterministically by URI.
    pub tracks: Vec<RemoteTrackEntry>,
    /// Reachability status recorded per configured root.
    pub root_statuses: Vec<(String, NetworkRootHealth)>,
    /// List of root prefixes that responded cleanly (safe to reconcile against DB).
    pub available_root_prefixes: Vec<String>,
    /// List of root labels that were unreachable or failed cleanly.
    pub unavailable_roots: Vec<String>,
    /// Non-fatal warnings encountered during traversal or remote metadata probing.
    pub warnings: Vec<ScanWarning>,
}

/// Aggregated result of scanning and indexing network music libraries into SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkIndexSummary {
    /// Track insertions, updates, pruning, and orphan cleanup counts.
    pub index_summary: IndexSummary,
    /// Number of remote tracks whose FLAC metadata tags/stream properties were probed.
    pub remote_metadata_extracted: usize,
    /// Network roots that were unavailable and therefore skipped without data loss.
    pub unavailable_roots: Vec<String>,
    /// Non-fatal warnings recorded during scanning or metadata probing.
    pub warnings: Vec<String>,
}

/// Parsed entry from a WebDAV `PROPFIND` XML `<multistatus>` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavEntry {
    /// Normalized `<href>` string from the `PROPFIND` response.
    pub href: String,
    /// True if `<resourcetype>` contains `<collection/>`.
    pub is_collection: bool,
    /// Byte length from `<getcontentlength>`, if present.
    pub content_length: Option<u64>,
}

/// Parses an RFC 4918 WebDAV XML `<multistatus>` body into structured [`WebDavEntry`] items.
///
/// Handles arbitrary XML namespace prefixes (`D:`, `d:`, `dav:`, unprefixed, etc.) cleanly
/// without requiring external XML parser dependencies.
pub fn parse_webdav_propfind_response(xml: &str) -> Vec<WebDavEntry> {
    let mut entries = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let mut cursor = 0_usize;

    while let Some((resp_start, resp_end)) = find_xml_element_span(xml, &lower, cursor, "response")
    {
        let block = &xml[resp_start..resp_end];
        let block_lower = &lower[resp_start..resp_end];

        if let Some(href) = extract_xml_text(block, block_lower, "href") {
            let trimmed_href = href.trim().to_string();
            if !trimmed_href.is_empty() {
                let is_collection = contains_xml_tag(block_lower, "collection");
                let content_length = extract_xml_text(block, block_lower, "getcontentlength")
                    .and_then(|s| s.trim().parse::<u64>().ok());
                entries.push(WebDavEntry {
                    href: trimmed_href,
                    is_collection,
                    content_length,
                });
            }
        }

        cursor = resp_end;
    }

    entries
}

fn find_xml_element_span(
    _raw: &str,
    lower: &str,
    from: usize,
    local_name: &str,
) -> Option<(usize, usize)> {
    let mut pos = from;
    while let Some(rel_lt) = lower[pos..].find('<') {
        let tag_start = pos + rel_lt;
        let after_lt = &lower[tag_start + 1..];
        if after_lt.starts_with('/') || after_lt.starts_with('?') || after_lt.starts_with('!') {
            pos = tag_start + 1;
            continue;
        }
        let tag_end_rel = after_lt.find('>')?;
        let tag_header = &after_lt[..tag_end_rel];
        let elem_name = tag_header
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let elem_local = elem_name
            .rsplit_once(':')
            .map_or(elem_name, |(_, local)| local);

        if elem_local == local_name {
            let content_start = tag_start + 1 + tag_end_rel + 1;
            if tag_header.trim_end().ends_with('/') {
                return Some((content_start, content_start));
            }
            if let Some(close_pos) = find_closing_xml_tag(lower, content_start, local_name) {
                return Some((content_start, close_pos));
            }
            return None;
        }
        pos = tag_start + 1 + tag_end_rel + 1;
    }
    None
}

fn find_closing_xml_tag(lower: &str, from: usize, local_name: &str) -> Option<usize> {
    let mut pos = from;
    while let Some(rel) = lower[pos..].find("</") {
        let close_start = pos + rel;
        let rest = &lower[close_start + 2..];
        let gt_rel = rest.find('>')?;
        let name = rest[..gt_rel].trim();
        let name_local = name.rsplit_once(':').map_or(name, |(_, local)| local);
        if name_local == local_name {
            return Some(close_start);
        }
        pos = close_start + 2 + gt_rel + 1;
    }
    None
}

fn extract_xml_text(raw: &str, lower: &str, local_name: &str) -> Option<String> {
    let (start, end) = find_xml_element_span(raw, lower, 0, local_name)?;
    if start >= end {
        return None;
    }
    Some(decode_basic_xml_entities(&raw[start..end]))
}

fn contains_xml_tag(lower: &str, local_name: &str) -> bool {
    find_xml_element_span(lower, lower, 0, local_name).is_some()
}

fn decode_basic_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Scans configured [`NetworkLibraryRoot`]s for audio tracks while isolating failures.
///
/// Offline or unreachable network roots are recorded in `unavailable_roots` and `warnings`
/// without aborting discovery on other roots or affecting local libraries.
pub fn discover_network_library(
    roots: &[NetworkLibraryRoot],
    options: &NetworkScanOptions,
) -> NetworkScanSummary {
    let mut summary = NetworkScanSummary::default();

    for root in roots {
        match root {
            NetworkLibraryRoot::WebDav {
                url,
                username,
                password,
            } => scan_webdav_root(
                url,
                username.as_deref(),
                password.as_deref(),
                options,
                &mut summary,
            ),
            NetworkLibraryRoot::SmbOrMount { location } => {
                scan_smb_or_mount_root(location, options, &mut summary)
            }
        }
    }

    summary
        .tracks
        .sort_by(|a, b| a.source_uri.cmp(&b.source_uri));
    for unavailable in &summary.unavailable_roots {
        tracing::warn!(
            location = %crate::logging::redact_sensitive_text(unavailable),
            "network music library root unavailable; preserving cached and local tracks"
        );
    }
    tracing::info!(
        discovered_tracks = summary.tracks.len(),
        unavailable_roots = summary.unavailable_roots.len(),
        "completed network music library scan"
    );
    summary
}

/// Scans `roots` and reconciles discovered remote tracks & metadata into [`LibraryDatabase`].
///
/// Only reconciles/prunes tracks under currently **available** network roots; local tracks and
/// tracks under currently **unavailable** network roots are strictly preserved in SQLite.
pub fn index_network_library(
    db: &mut LibraryDatabase,
    roots: &[NetworkLibraryRoot],
    scan_options: &NetworkScanOptions,
    index_options: &IndexOptions,
) -> Result<NetworkIndexSummary, LibraryError> {
    let scan = discover_network_library(roots, scan_options);

    // Deduplicate discovered remote tracks by canonical source URI.
    let mut unique_tracks: Vec<&RemoteTrackEntry> = Vec::with_capacity(scan.tracks.len());
    let mut seen_uris: HashSet<String> = HashSet::with_capacity(scan.tracks.len());
    let mut duplicate_tracks_skipped = 0_usize;
    let mut remote_metadata_extracted = 0_usize;

    for entry in &scan.tracks {
        if seen_uris.insert(entry.source_uri.clone()) {
            if entry.metadata.title.is_some()
                || entry.metadata.artist.is_some()
                || entry.metadata.sample_rate.is_some()
            {
                remote_metadata_extracted += 1;
            }
            unique_tracks.push(entry);
        } else {
            duplicate_tracks_skipped += 1;
        }
    }

    let available_prefixes = &scan.available_root_prefixes;

    let index_summary = db.with_transaction(|tx| {
        let existing_tracks = list_tracks_conn(tx)?;
        let by_path: HashMap<String, TrackRecord> = existing_tracks
            .iter()
            .map(|t| (t.source_path.clone(), t.clone()))
            .collect();

        let mut added_tracks = 0_usize;
        let mut updated_tracks = 0_usize;
        let mut unchanged_tracks = 0_usize;
        let mut removed_tracks = 0_usize;

        for entry in &unique_tracks {
            if let Some(existing) = by_path.get(&entry.source_uri) {
                let unchanged = !index_options.force_reextract
                    && existing.file_size == entry.size_bytes
                    && existing.last_modified == entry.modified_unix;
                if unchanged {
                    unchanged_tracks += 1;
                    continue;
                }
                insert_or_update_remote_track(tx, entry)?;
                updated_tracks += 1;
            } else {
                insert_or_update_remote_track(tx, entry)?;
                added_tracks += 1;
            }
        }

        // Only prune missing tracks if their root prefix WAS scanned and reachable.
        if index_options.prune_missing && !available_prefixes.is_empty() {
            for existing in &existing_tracks {
                if !seen_uris.contains(&existing.source_path)
                    && available_prefixes
                        .iter()
                        .any(|prefix| existing.source_path.starts_with(prefix))
                    && delete_track_by_id_conn(tx, existing.id)?
                {
                    removed_tracks += 1;
                }
            }
        }

        let (pruned_albums, pruned_artists) =
            if added_tracks > 0 || updated_tracks > 0 || removed_tracks > 0 {
                prune_orphaned_albums_and_artists_conn(tx)?
            } else {
                (0, 0)
            };

        Ok(IndexSummary {
            added_tracks,
            updated_tracks,
            moved_tracks: 0,
            unchanged_tracks,
            duplicate_tracks_skipped,
            removed_tracks,
            pruned_albums,
            pruned_artists,
        })
    })?;

    Ok(NetworkIndexSummary {
        index_summary,
        remote_metadata_extracted,
        unavailable_roots: scan.unavailable_roots,
        warnings: scan.warnings.into_iter().map(|w| w.message).collect(),
    })
}

fn insert_or_update_remote_track(
    tx: &rusqlite::Connection,
    entry: &RemoteTrackEntry,
) -> Result<i64, LibraryError> {
    let track_artist_name = entry
        .metadata
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let album_artist_name = entry
        .metadata
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(track_artist_name);

    let artist_id = match track_artist_name {
        Some(name) => Some(upsert_artist_conn(tx, name)?.id),
        None => None,
    };

    let album_artist_id = match album_artist_name {
        Some(name) if Some(name) == track_artist_name => artist_id,
        Some(name) => Some(upsert_artist_conn(tx, name)?.id),
        None => None,
    };

    let album_id = match entry
        .metadata
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => {
            Some(upsert_album_conn(tx, name, album_artist_id, entry.metadata.year, None)?.id)
        }
        None => None,
    };

    let title = entry
        .metadata
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_title_from_uri(&entry.source_uri));

    let duration_ms = entry
        .metadata
        .duration
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let codec = ScannedAudioFormat::from_path(Path::new(&entry.source_uri))
        .map_or_else(|| "FLAC".to_string(), |fmt| fmt.to_string());

    let new_record = NewTrackRecord {
        source_path: entry.source_uri.clone(),
        title: Some(title),
        artist: entry.metadata.artist.clone(),
        album: entry.metadata.album.clone(),
        album_artist: entry.metadata.album_artist.clone(),
        artist_id,
        album_id,
        genre: entry.metadata.genre.clone(),
        duration_ms,
        codec,
        sample_rate: entry.metadata.sample_rate,
        bit_depth: entry.metadata.bits_per_sample,
        channels: entry.metadata.channels,
        file_size: entry.size_bytes,
        track_number: entry.metadata.track_number,
        disc_number: entry.metadata.disc_number,
        last_modified: entry.modified_unix,
        ..Default::default()
    };

    Ok(upsert_track_conn(tx, &new_record)?.id)
}

fn fallback_title_from_uri(uri: &str) -> String {
    let last_segment = uri
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(uri);
    last_segment
        .strip_suffix(".flac")
        .or_else(|| last_segment.strip_suffix(".FLAC"))
        .unwrap_or(last_segment)
        .to_string()
}

fn normalize_webdav_root_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    let normalized = if let Some(rest) = trimmed
        .strip_prefix("webdav://")
        .or_else(|| trimmed.strip_prefix("WEBDAV://"))
    {
        format!("http://{rest}")
    } else if let Some(rest) = trimmed
        .strip_prefix("webdavs://")
        .or_else(|| trimmed.strip_prefix("WEBDAVS://"))
    {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    };

    let mut parsed = reqwest::Url::parse(&normalized).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("unsupported WebDAV scheme '{}'", parsed.scheme()));
    }
    if !parsed.has_host() {
        return Err("WebDAV URL missing host".to_string());
    }
    if !parsed.path().ends_with('/') {
        let mut new_path = parsed.path().to_string();
        new_path.push('/');
        parsed.set_path(&new_path);
    }
    Ok(parsed)
}

fn scan_webdav_root(
    raw_url: &str,
    username: Option<&str>,
    password: Option<&str>,
    options: &NetworkScanOptions,
    summary: &mut NetworkScanSummary,
) {
    let root_url = match normalize_webdav_root_url(raw_url) {
        Ok(u) => u,
        Err(reason) => {
            summary.unavailable_roots.push(raw_url.to_string());
            summary.root_statuses.push((
                raw_url.to_string(),
                NetworkRootHealth::Unavailable {
                    reason: reason.clone(),
                },
            ));
            summary.warnings.push(ScanWarning {
                path: None,
                message: format!("unavailable WebDAV root '{raw_url}': {reason}"),
            });
            return;
        }
    };

    let client = match Client::builder()
        .connect_timeout(options.connect_timeout)
        .timeout(options.request_timeout)
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            let reason = format!("HTTP client setup failed: {err}");
            summary.unavailable_roots.push(raw_url.to_string());
            summary.root_statuses.push((
                raw_url.to_string(),
                NetworkRootHealth::Unavailable {
                    reason: reason.clone(),
                },
            ));
            summary.warnings.push(ScanWarning {
                path: None,
                message: format!("unavailable WebDAV root '{raw_url}': {reason}"),
            });
            return;
        }
    };

    let propfind_method = Method::from_bytes(b"PROPFIND").expect("valid PROPFIND HTTP method");
    let root_prefix = root_url.to_string();
    let mut visited_dirs: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(reqwest::Url, usize)> = VecDeque::new();
    queue.push_back((root_url.clone(), 0));

    let mut discovered_count = 0_usize;

    while let Some((dir_url, depth)) = queue.pop_front() {
        let dir_key = dir_url.as_str().trim_end_matches('/').to_string();
        if !visited_dirs.insert(dir_key.clone()) {
            continue;
        }

        let mut req = client
            .request(propfind_method.clone(), dir_url.clone())
            .header("Depth", HeaderValue::from_static("1"))
            .header(
                reqwest::header::CONTENT_TYPE,
                HeaderValue::from_static("application/xml; charset=utf-8"),
            )
            .body(WEBDAV_PROPFIND_BODY);

        if let Some(user) = username {
            req = req.basic_auth(user, password);
        }

        let response = match req.send() {
            Ok(resp) => resp,
            Err(err) => {
                let reason = err.to_string();
                if depth == 0 {
                    summary.unavailable_roots.push(raw_url.to_string());
                    summary.root_statuses.push((
                        raw_url.to_string(),
                        NetworkRootHealth::Unavailable {
                            reason: reason.clone(),
                        },
                    ));
                }
                summary.warnings.push(ScanWarning {
                    path: None,
                    message: format!("WebDAV request failed for '{}': {reason}", dir_url),
                });
                if depth == 0 {
                    return;
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let reason = format!("HTTP {}", status.as_u16());
            if depth == 0 {
                summary.unavailable_roots.push(raw_url.to_string());
                summary.root_statuses.push((
                    raw_url.to_string(),
                    NetworkRootHealth::Unavailable {
                        reason: reason.clone(),
                    },
                ));
            }
            summary.warnings.push(ScanWarning {
                path: None,
                message: format!("WebDAV PROPFIND failed for '{}': {reason}", dir_url),
            });
            if depth == 0 {
                return;
            }
            continue;
        }

        let xml_body = match response.text() {
            Ok(text) => text,
            Err(err) => {
                let reason = format!("failed reading PROPFIND XML: {err}");
                if depth == 0 {
                    summary.unavailable_roots.push(raw_url.to_string());
                    summary.root_statuses.push((
                        raw_url.to_string(),
                        NetworkRootHealth::Unavailable {
                            reason: reason.clone(),
                        },
                    ));
                }
                summary.warnings.push(ScanWarning {
                    path: None,
                    message: reason,
                });
                if depth == 0 {
                    return;
                }
                continue;
            }
        };

        for entry in parse_webdav_propfind_response(&xml_body) {
            let Ok(mut resolved) = dir_url.join(&entry.href) else {
                continue;
            };
            if entry.is_collection && !resolved.path().ends_with('/') {
                let mut p = resolved.path().to_string();
                p.push('/');
                resolved.set_path(&p);
            }

            let resolved_norm = resolved.as_str().trim_end_matches('/');
            if resolved_norm == dir_key {
                continue;
            }

            if !options.include_hidden
                && let Some(seg) = resolved_norm.rsplit('/').next()
                && seg.starts_with('.')
            {
                continue;
            }

            if entry.is_collection {
                if depth < options.max_depth {
                    queue.push_back((resolved, depth + 1));
                }
                continue;
            }

            let Some(format) = ScannedAudioFormat::from_path(Path::new(resolved.path())) else {
                continue;
            };

            let size_bytes = entry.content_length.unwrap_or(0);
            let metadata = if options.extract_remote_metadata {
                extract_remote_audio_metadata(resolved.as_str(), username, password, options)
            } else {
                TrackMetadata::default()
            };

            let _ = format;
            summary.tracks.push(RemoteTrackEntry {
                source_uri: resolved.to_string(),
                root_prefix: root_prefix.clone(),
                size_bytes,
                modified_unix: None,
                metadata,
            });
            discovered_count += 1;
        }
    }

    summary.available_root_prefixes.push(root_prefix);
    summary.root_statuses.push((
        raw_url.to_string(),
        NetworkRootHealth::Available {
            tracks_discovered: discovered_count,
        },
    ));
}

fn extract_remote_audio_metadata(
    url: &str,
    username: Option<&str>,
    password: Option<&str>,
    options: &NetworkScanOptions,
) -> TrackMetadata {
    let mut cfg = HttpClientConfig::default()
        .with_connect_timeout(options.connect_timeout)
        .with_request_timeout(Some(options.request_timeout))
        .with_recovery_policy(RecoveryPolicy::disabled())
        .with_buffer_config(StreamBufferConfig {
            capacity_bytes: MIN_STREAM_BUFFER_BYTES,
            prebuffer_bytes: 2048,
            read_chunk_size: 4096,
            underrun_timeout_ms: u64::try_from(options.request_timeout.as_millis())
                .unwrap_or(5_000)
                .max(100),
        });

    if let Some(user) = username {
        cfg = cfg.with_basic_auth(user, password.map(str::to_string));
    }

    let Ok(source) = HttpStreamSource::open_with_config(url, cfg) else {
        return TrackMetadata::default();
    };
    match source.into_decoder_and_metadata() {
        Ok((_decoder, metadata, _desc)) => metadata,
        Err(_) => TrackMetadata::default(),
    }
}

fn scan_smb_or_mount_root(
    location: &str,
    options: &NetworkScanOptions,
    summary: &mut NetworkScanSummary,
) {
    let trimmed = location.trim();
    let fs_path = if trimmed.to_ascii_lowercase().starts_with("smb://") {
        match resolve_smb_uri(trimmed) {
            Ok(p) => p,
            Err(err) => {
                let reason = err.to_string();
                summary.unavailable_roots.push(location.to_string());
                summary.root_statuses.push((
                    location.to_string(),
                    NetworkRootHealth::Unavailable {
                        reason: reason.clone(),
                    },
                ));
                summary.warnings.push(ScanWarning {
                    path: None,
                    message: reason,
                });
                return;
            }
        }
    } else {
        PathBuf::from(trimmed)
    };

    let meta = match fs::metadata(&fs_path) {
        Ok(m) => m,
        Err(err) => {
            let reason = format!("network share unreachable: {err}");
            summary.unavailable_roots.push(location.to_string());
            summary.root_statuses.push((
                location.to_string(),
                NetworkRootHealth::Unavailable {
                    reason: reason.clone(),
                },
            ));
            summary.warnings.push(ScanWarning {
                path: Some(fs_path),
                message: reason,
            });
            return;
        }
    };

    if !meta.is_dir() {
        let reason = format!("network path is not a directory: '{}'", fs_path.display());
        summary.unavailable_roots.push(location.to_string());
        summary.root_statuses.push((
            location.to_string(),
            NetworkRootHealth::Unavailable {
                reason: reason.clone(),
            },
        ));
        summary.warnings.push(ScanWarning {
            path: Some(fs_path),
            message: reason,
        });
        return;
    }

    let root_prefix = fs_path.to_string_lossy().to_string();
    let mut walker = WalkDir::new(&fs_path).max_depth(options.max_depth.saturating_add(1));
    if !options.include_hidden {
        walker = walker.follow_links(false);
    }

    let mut discovered_count = 0_usize;
    for entry_res in walker {
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                summary.warnings.push(ScanWarning {
                    path: err.path().map(Path::to_path_buf),
                    message: err.to_string(),
                });
                continue;
            }
        };

        if !options.include_hidden
            && entry.depth() > 0
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.path();
        if ScannedAudioFormat::from_path(path).is_none() {
            continue;
        }

        let Ok(file_meta) = entry.metadata() else {
            continue;
        };
        let size_bytes = file_meta.len();
        if size_bytes == 0 {
            continue;
        }

        let modified_unix = file_meta
            .modified()
            .ok()
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));

        let metadata = if options.extract_remote_metadata {
            extract_metadata_or_default(path)
        } else {
            TrackMetadata::default()
        };

        summary.tracks.push(RemoteTrackEntry {
            source_uri: path.to_string_lossy().to_string(),
            root_prefix: root_prefix.clone(),
            size_bytes,
            modified_unix,
            metadata,
        });
        discovered_count += 1;
    }

    summary.available_root_prefixes.push(root_prefix);
    summary.root_statuses.push((
        location.to_string(),
        NetworkRootHealth::Available {
            tracks_discovered: discovered_count,
        },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FlacDecoder;
    use crate::library::{index_directory, scan_directory};
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    #[test]
    fn parses_webdav_propfind_xml_across_namespaces() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <D:multistatus xmlns:D="DAV:">
          <D:response>
            <D:href>/music/</D:href>
            <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
          </D:response>
          <D:response>
            <d:href>/music/Sub%20Folder/</d:href>
            <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
          </D:response>
          <response>
            <href>/music/01%20Track.flac</href>
            <propstat><prop><resourcetype/><getcontentlength>4096</getcontentlength></prop></propstat>
          </response>
        </D:multistatus>"#;

        let parsed = parse_webdav_propfind_response(xml);
        assert_eq!(parsed.len(), 3);
        assert!(parsed[0].is_collection);
        assert_eq!(parsed[0].href, "/music/");
        assert!(parsed[1].is_collection);
        assert_eq!(parsed[1].href, "/music/Sub%20Folder/");
        assert!(!parsed[2].is_collection);
        assert_eq!(parsed[2].href, "/music/01%20Track.flac");
        assert_eq!(parsed[2].content_length, Some(4096));
    }

    #[test]
    fn handles_unavailable_network_roots_and_preserves_local_library_and_playback() {
        let mut db = LibraryDatabase::open_in_memory().expect("open memory library db");

        // Index a local directory first
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures");
        let local_summary = index_directory(
            &mut db,
            &fixtures_dir,
            &crate::library::ScanOptions::default(),
            &IndexOptions::default(),
        )
        .expect("index local fixtures");
        assert!(local_summary.added_tracks >= 1);
        let initial_local_count = db.list_tracks().unwrap().len();

        // Attempt to index unavailable UNC / WebDAV network locations
        let bad_roots = vec![
            NetworkLibraryRoot::smb(r"\\127.0.0.1\unavailable_nas_share_xyz\music"),
            NetworkLibraryRoot::webdav("http://127.0.0.1:9/offline-webdav/"),
        ];
        let net_res = index_network_library(
            &mut db,
            &bad_roots,
            &NetworkScanOptions {
                connect_timeout: Duration::from_millis(150),
                request_timeout: Duration::from_millis(250),
                ..Default::default()
            },
            &IndexOptions::default(),
        )
        .expect("unavailable network roots must not crash indexing");

        assert_eq!(net_res.unavailable_roots.len(), 2);
        assert!(!net_res.warnings.is_empty());
        // Local tracks are strictly preserved untouched.
        assert_eq!(db.list_tracks().unwrap().len(), initial_local_count);

        // Local scan & offline FLAC decoding still work cleanly.
        let local_scan = scan_directory(&fixtures_dir, &crate::library::ScanOptions::default())
            .expect("local scan still succeeds");
        assert!(!local_scan.tracks.is_empty());
        let dec = FlacDecoder::open(fixtures_dir.join("sine_16bit_44100_stereo.flac"))
            .expect("local FLAC playback remains completely functional");
        assert_eq!(dec.stream_info().sample_rate, 44_100);
    }

    #[test]
    fn discovers_and_indexes_webdav_library_with_remote_metadata_and_offline_preservation() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_48000_stereo.flac");
        let flac_bytes = fs::read(fixture).expect("read flac fixture");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind webdav mock server");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let server = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut req_buf = [0_u8; 4096];
                        let n = stream.read(&mut req_buf).unwrap_or(0);
                        if n == 0 {
                            continue;
                        }
                        let req = String::from_utf8_lossy(&req_buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        let has_auth = req
                            .lines()
                            .any(|l| l.to_ascii_lowercase().starts_with("authorization: basic "));

                        if !has_auth {
                            let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes());
                        } else if first_line.starts_with("PROPFIND /dav/ ") {
                            let xml = r#"<?xml version="1.0" encoding="utf-8"?>
                                <D:multistatus xmlns:D="DAV:">
                                  <D:response>
                                    <D:href>/dav/</D:href>
                                    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
                                  </D:response>
                                  <D:response>
                                    <D:href>/dav/sub/</D:href>
                                    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
                                  </D:response>
                                  <D:response>
                                    <D:href>/dav/notes.txt</D:href>
                                    <D:propstat><D:prop><D:resourcetype/><D:getcontentlength>12</D:getcontentlength></D:prop></D:propstat>
                                  </D:response>
                                </D:multistatus>"#.to_string();
                            let resp = format!(
                                "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{xml}",
                                xml.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if first_line.starts_with("PROPFIND /dav/sub/") {
                            let xml = format!(
                                r#"<?xml version="1.0" encoding="utf-8"?>
                                <D:multistatus xmlns:D="DAV:">
                                  <D:response>
                                    <D:href>/dav/sub/</D:href>
                                    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
                                  </D:response>
                                  <D:response>
                                    <D:href>/dav/sub/track_48k.flac</D:href>
                                    <D:propstat><D:prop><D:resourcetype/><D:getcontentlength>{}</D:getcontentlength></D:prop></D:propstat>
                                  </D:response>
                                </D:multistatus>"#,
                                flac_bytes.len()
                            );
                            let resp = format!(
                                "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{xml}",
                                xml.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if first_line.starts_with("GET /dav/sub/track_48k.flac") {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nContent-Type: audio/flac\r\nConnection: close\r\n\r\n",
                                flac_bytes.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&flac_bytes);
                        } else {
                            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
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

        let mut db = LibraryDatabase::open_in_memory().expect("open library db");
        let root_url = format!("webdav://{addr}/dav/");
        let roots = vec![NetworkLibraryRoot::webdav_with_auth(
            &root_url,
            "user",
            Some("pass".to_string()),
        )];

        let res = index_network_library(
            &mut db,
            &roots,
            &NetworkScanOptions::default(),
            &IndexOptions::default(),
        )
        .expect("index WebDAV library");

        assert_eq!(res.index_summary.added_tracks, 1);
        assert_eq!(res.remote_metadata_extracted, 1);
        assert!(res.unavailable_roots.is_empty());

        let tracks = db.list_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert!(tracks[0].source_path.ends_with("/dav/sub/track_48k.flac"));
        assert_eq!(tracks[0].sample_rate, Some(48_000));
        assert_eq!(tracks[0].bit_depth, Some(24));
        assert_eq!(tracks[0].channels, Some(2));

        // Now simulate WebDAV going offline: indexed remote track MUST be preserved!
        stop.store(true, Ordering::Release);
        server.join().unwrap();

        let offline_res = index_network_library(
            &mut db,
            &roots,
            &NetworkScanOptions {
                connect_timeout: Duration::from_millis(150),
                request_timeout: Duration::from_millis(250),
                ..Default::default()
            },
            &IndexOptions::default(),
        )
        .expect("offline network scan preserves cached library");
        assert_eq!(offline_res.unavailable_roots.len(), 1);
        assert_eq!(offline_res.index_summary.removed_tracks, 0);
        assert_eq!(db.list_tracks().unwrap().len(), 1);
    }
}
