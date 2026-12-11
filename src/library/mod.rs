//! Persistent music library boundary.
//!
//! Responsible for directory scanning, SQLite indexing, library search,
//! favorites, and playback history. Single-file playback must never depend
//! on this subsystem.

pub mod db;
pub mod favorites;
pub mod history;
pub mod indexer;
pub mod m3u;
pub mod network;
pub mod playlists;
pub mod scanner;
pub mod search;

use std::path::PathBuf;

use thiserror::Error;

pub use db::{
    AlbumRecord, ArtistRecord, LibraryDatabase, NewTrackRecord, PlaylistRecord,
    PlaylistTrackRecord, TrackRecord,
};
pub use favorites::FavoriteTrack;
pub use history::{
    DEFAULT_HISTORY_BATCH_SIZE, DEFAULT_MIN_HISTORY_DURATION, HistoryPolicy, HistoryRecorder,
    PendingHistoryEntry, PlaybackHistoryEntry,
};
pub use indexer::{
    IndexOptions, IndexSummary, index_directory, index_scan_summary, rescan_library,
};
pub use m3u::{
    M3uEntry, M3uWarning, MAX_M3U_FILE_BYTES, MAX_M3U_LINES, ParsedM3uPlaylist,
    entries_from_playlist_tracks, parse_m3u_file, parse_m3u_str, parse_m3u_str_with_options,
    serialize_m3u8, write_m3u8_file,
};
pub use network::{
    NetworkIndexSummary, NetworkLibraryRoot, NetworkRootHealth, NetworkScanOptions,
    NetworkScanSummary, RemoteTrackEntry, WebDavEntry, discover_network_library,
    index_network_library, parse_webdav_propfind_response,
};
pub use playlists::LoadedPlaylistQueue;
pub use scanner::{
    BackgroundScanHandle, ScanOptions, ScanProgress, ScanSummary, ScanWarning, ScannedAudioFormat,
    ScannedTrack, scan_directories, scan_directory, spawn_directory_scan,
};
pub use search::{DEFAULT_SEARCH_LIMIT, SearchOptions, SearchResults};

/// Errors produced by music library scanning, indexing, or queries.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LibraryError {
    /// Library storage is unavailable or uninitialized.
    #[error("library unavailable: {0}")]
    Unavailable(String),

    /// Target scan root does not exist.
    #[error("scan path not found: {path}")]
    PathNotFound { path: PathBuf },

    /// Target scan root is not a directory.
    #[error("scan path is not a directory: {path}")]
    NotADirectory { path: PathBuf },

    /// Permission denied accessing a scan root directory.
    #[error("permission denied accessing directory: {path}")]
    PermissionDenied { path: PathBuf },

    /// Referenced track record does not exist in the library database.
    #[error("track not found in library database: id {track_id}")]
    TrackNotFound { track_id: i64 },

    /// Database migration failed.
    #[error("library migration failed at version {version}: {message}")]
    MigrationFailed { version: u32, message: String },

    /// Network-hosted music library location is unreachable or unavailable.
    #[error("network library unavailable '{location}': {reason}")]
    NetworkUnavailable {
        /// Remote URL, WebDAV root, or SMB/UNC location.
        location: String,
        /// Explanation of failure.
        reason: String,
    },

    /// SQLite database operation failed.
    #[error("library database error: {0}")]
    Database(#[from] rusqlite::Error),

    /// Underlying I/O error during library operations.
    #[error("library I/O error: {0}")]
    Io(#[from] std::io::Error),
}
