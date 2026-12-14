//! SQLite persistence layer, schema migrations, and database access API.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::LibraryError;

/// A single versioned SQLite schema migration.
struct Migration {
    version: u32,
    name: &'static str,
    sql: &'static str,
}

/// Ordered list of schema migrations applied to the library database.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "create_core_library_tables",
        sql: "
        CREATE TABLE IF NOT EXISTS artists (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE
        );

        CREATE TABLE IF NOT EXISTS albums (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            artist_id INTEGER REFERENCES artists(id) ON DELETE SET NULL,
            release_year INTEGER,
            artwork_ref TEXT,
            UNIQUE(name, artist_id)
        );

        CREATE TABLE IF NOT EXISTS tracks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_path TEXT NOT NULL UNIQUE,
            title TEXT,
            artist TEXT,
            album TEXT,
            album_artist TEXT,
            artist_id INTEGER REFERENCES artists(id) ON DELETE SET NULL,
            album_id INTEGER REFERENCES albums(id) ON DELETE SET NULL,
            genre TEXT,
            duration_ms INTEGER,
            codec TEXT NOT NULL,
            sample_rate INTEGER,
            bit_depth INTEGER,
            channels INTEGER,
            file_size INTEGER NOT NULL,
            track_number INTEGER,
            disc_number INTEGER,
            date_added INTEGER NOT NULL,
            last_modified INTEGER
        );

        CREATE INDEX IF NOT EXISTS idx_tracks_artist_id ON tracks(artist_id);
        CREATE INDEX IF NOT EXISTS idx_tracks_album_id ON tracks(album_id);
        CREATE INDEX IF NOT EXISTS idx_tracks_title ON tracks(title);
        CREATE INDEX IF NOT EXISTS idx_tracks_artist ON tracks(artist);
        CREATE INDEX IF NOT EXISTS idx_tracks_album ON tracks(album);
        CREATE INDEX IF NOT EXISTS idx_albums_artist_id ON albums(artist_id);
    ",
    },
    Migration {
        version: 2,
        name: "add_library_search_indexes_and_fts",
        sql: "
        CREATE INDEX IF NOT EXISTS idx_artists_name_nocase ON artists(name COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_albums_name_nocase ON albums(name COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_tracks_title_nocase ON tracks(title COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_tracks_artist_nocase ON tracks(artist COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_tracks_album_nocase ON tracks(album COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_tracks_genre_nocase ON tracks(genre COLLATE NOCASE);

        CREATE VIRTUAL TABLE IF NOT EXISTS tracks_fts USING fts5(
            title,
            artist,
            album,
            album_artist,
            genre,
            content='tracks',
            content_rowid='id',
            tokenize='unicode61'
        );

        CREATE TRIGGER IF NOT EXISTS tracks_fts_ai AFTER INSERT ON tracks BEGIN
            INSERT INTO tracks_fts(rowid, title, artist, album, album_artist, genre)
            VALUES (new.id, new.title, new.artist, new.album, new.album_artist, new.genre);
        END;

        CREATE TRIGGER IF NOT EXISTS tracks_fts_ad AFTER DELETE ON tracks BEGIN
            INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album, album_artist, genre)
            VALUES ('delete', old.id, old.title, old.artist, old.album, old.album_artist, old.genre);
        END;

        CREATE TRIGGER IF NOT EXISTS tracks_fts_au AFTER UPDATE ON tracks BEGIN
            INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album, album_artist, genre)
            VALUES ('delete', old.id, old.title, old.artist, old.album, old.album_artist, old.genre);
            INSERT INTO tracks_fts(rowid, title, artist, album, album_artist, genre)
            VALUES (new.id, new.title, new.artist, new.album, new.album_artist, new.genre);
        END;

        INSERT INTO tracks_fts(tracks_fts) VALUES('rebuild');
    ",
    },
    Migration {
        version: 3,
        name: "create_favorites_table",
        sql: "
        CREATE TABLE IF NOT EXISTS favorites (
            track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
            date_added INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_favorites_date_added ON favorites(date_added DESC);
    ",
    },
    Migration {
        version: 4,
        name: "create_playback_history_table",
        sql: "
        CREATE TABLE IF NOT EXISTS playback_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
            played_at INTEGER NOT NULL,
            playback_duration_ms INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_playback_history_played_at
            ON playback_history(played_at DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_playback_history_track_id
            ON playback_history(track_id);
    ",
    },
    Migration {
        version: 5,
        name: "create_playlists_tables",
        sql: "
        CREATE TABLE IF NOT EXISTS playlists (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS playlist_tracks (
            playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
            track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            PRIMARY KEY (playlist_id, position)
        );

        CREATE INDEX IF NOT EXISTS idx_playlist_tracks_track_id
            ON playlist_tracks(track_id);
    ",
    },
    Migration {
        version: 6,
        name: "add_cue_virtual_track_columns",
        sql: "
        ALTER TABLE tracks ADD COLUMN source_file_path TEXT;
        ALTER TABLE tracks ADD COLUMN track_start_ms INTEGER;
        ALTER TABLE tracks ADD COLUMN track_end_ms INTEGER;

        CREATE INDEX IF NOT EXISTS idx_tracks_source_file_path
            ON tracks(source_file_path);
    ",
    },
    Migration {
        version: 7,
        name: "tune_playlist_and_cue_indexes",
        sql: "
        CREATE INDEX IF NOT EXISTS idx_tracks_source_file_span
            ON tracks(source_file_path, track_start_ms, track_end_ms);
        CREATE INDEX IF NOT EXISTS idx_playlist_tracks_playlist_track
            ON playlist_tracks(playlist_id, position, track_id);
    ",
    },
];

/// Stored artist row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRecord {
    /// Database primary key.
    pub id: i64,
    /// Artist display name.
    pub name: String,
}

/// Stored album row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRecord {
    /// Database primary key.
    pub id: i64,
    /// Album title.
    pub name: String,
    /// Optional foreign key referencing [`ArtistRecord`].
    pub artist_id: Option<i64>,
    /// Optional release year.
    pub release_year: Option<u32>,
    /// Optional artwork reference or content hash.
    pub artwork_ref: Option<String>,
}

/// Input parameters for inserting or updating a track row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewTrackRecord {
    /// Unique local file path or source identifier (e.g. `file_path#cue=01` for CUE tracks).
    pub source_path: String,
    /// Track title.
    pub title: Option<String>,
    /// Track artist name.
    pub artist: Option<String>,
    /// Album title.
    pub album: Option<String>,
    /// Album artist name.
    pub album_artist: Option<String>,
    /// Optional foreign key to `artists`.
    pub artist_id: Option<i64>,
    /// Optional foreign key to `albums`.
    pub album_id: Option<i64>,
    /// Genre tag.
    pub genre: Option<String>,
    /// Track duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Audio codec name (e.g. `"FLAC"`).
    pub codec: String,
    /// Source sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Source bit depth.
    pub bit_depth: Option<u32>,
    /// Audio channel count.
    pub channels: Option<u16>,
    /// File size in bytes.
    pub file_size: u64,
    /// Track number within album/disc.
    pub track_number: Option<u32>,
    /// Disc number.
    pub disc_number: Option<u32>,
    /// Last modified Unix timestamp in seconds.
    pub last_modified: Option<i64>,
    /// Backing audio file path when `source_path` is a CUE virtual track identifier.
    pub source_file_path: Option<String>,
    /// Optional CUE virtual track start offset in milliseconds.
    pub track_start_ms: Option<u64>,
    /// Optional CUE virtual track end offset in milliseconds.
    pub track_end_ms: Option<u64>,
}

/// Stored track row from the `tracks` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRecord {
    /// Database primary key.
    pub id: i64,
    /// Unique local file path or source identifier (e.g. `file_path#cue=01` for CUE tracks).
    pub source_path: String,
    /// Track title.
    pub title: Option<String>,
    /// Track artist name.
    pub artist: Option<String>,
    /// Album title.
    pub album: Option<String>,
    /// Album artist name.
    pub album_artist: Option<String>,
    /// Foreign key to `artists`.
    pub artist_id: Option<i64>,
    /// Foreign key to `albums`.
    pub album_id: Option<i64>,
    /// Genre tag.
    pub genre: Option<String>,
    /// Track duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Audio codec name.
    pub codec: String,
    /// Source sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Source bit depth.
    pub bit_depth: Option<u32>,
    /// Audio channel count.
    pub channels: Option<u16>,
    /// File size in bytes.
    pub file_size: u64,
    /// Track number.
    pub track_number: Option<u32>,
    /// Disc number.
    pub disc_number: Option<u32>,
    /// Unix timestamp (seconds) when first added to the library.
    pub date_added: i64,
    /// Last modified Unix timestamp (seconds).
    pub last_modified: Option<i64>,
    /// Backing audio file path when `source_path` is a CUE virtual track identifier.
    pub source_file_path: Option<String>,
    /// Optional CUE virtual track start offset in milliseconds.
    pub track_start_ms: Option<u64>,
    /// Optional CUE virtual track end offset in milliseconds.
    pub track_end_ms: Option<u64>,
}

impl TrackRecord {
    /// Returns the real audio file path on disk (resolving CUE virtual tracks to their backing file).
    pub fn playback_file_path(&self) -> &str {
        self.source_file_path
            .as_deref()
            .unwrap_or(&self.source_path)
    }

    /// Returns the bounded [`crate::audio::PlaybackSpan`] for this track.
    pub fn playback_span(&self) -> crate::audio::PlaybackSpan {
        crate::audio::PlaybackSpan::bounded(
            Duration::from_millis(self.track_start_ms.unwrap_or(0)),
            self.track_end_ms.map(Duration::from_millis),
        )
    }
}

/// Formats a canonical virtual track identifier for a CUE track (`"<file>#cue=NN"`).
pub fn format_cue_virtual_path(audio_file_path: &str, track_number: u32) -> String {
    format!("{audio_file_path}#cue={track_number:02}")
}

/// Parses a canonical CUE virtual track identifier (`"<file>#cue=NN"`) into `(file_path, track_number)`.
pub fn parse_cue_virtual_path(source_path: &str) -> Option<(&str, u32)> {
    let (file_part, cue_part) = source_path.rsplit_once("#cue=")?;
    let track_num = cue_part.parse::<u32>().ok()?;
    Some((file_part, track_num))
}

/// Stored playlist row from the `playlists` table with its track count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRecord {
    /// Database primary key.
    pub id: i64,
    /// Unique playlist name (case-insensitive).
    pub name: String,
    /// Unix timestamp (seconds) when the playlist was created.
    pub created_at: i64,
    /// Unix timestamp (seconds) when the playlist was last updated.
    pub updated_at: i64,
    /// Number of tracks currently in this playlist.
    pub track_count: usize,
}

/// Ordered track entry belonging to a persisted playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistTrackRecord {
    /// Parent playlist ID.
    pub playlist_id: i64,
    /// Zero-based position of the track within the playlist.
    pub position: usize,
    /// Associated track metadata record.
    pub track: TrackRecord,
}

/// SQLite database access layer for the persistent music library.
pub struct LibraryDatabase {
    conn: Connection,
}

impl LibraryDatabase {
    /// Returns the default persistent SQLite library path alongside the user configuration.
    pub fn default_path() -> std::path::PathBuf {
        crate::config::AppConfig::default_config_path().with_file_name("library.db")
    }

    /// Opens or creates a persistent SQLite library database at `path`,
    /// configures connection pragmas, and runs any pending migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LibraryError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(path)?;
        let mut db = Self { conn };
        db.configure_connection(true)?;
        db.run_migrations()?;
        Ok(db)
    }

    /// Opens an ephemeral in-memory SQLite library database and runs migrations.
    pub fn open_in_memory() -> Result<Self, LibraryError> {
        let conn = Connection::open_in_memory()?;
        let mut db = Self { conn };
        db.configure_connection(false)?;
        db.run_migrations()?;
        Ok(db)
    }

    fn configure_connection(&self, enable_wal: bool) -> Result<(), LibraryError> {
        self.conn.busy_timeout(Duration::from_secs(5))?;
        self.conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16384;",
        )?;
        if enable_wal {
            self.conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;",
            )?;
        }
        Ok(())
    }

    /// Applies any unapplied schema migrations inside transactions.
    fn run_migrations(&mut self) -> Result<(), LibraryError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                applied_at INTEGER NOT NULL
            );",
        )?;

        let current = self.schema_version()?;
        let now = unix_timestamp_secs();

        for migration in MIGRATIONS {
            if migration.version <= current {
                continue;
            }
            let tx = self.conn.transaction()?;
            if let Err(err) = tx.execute_batch(migration.sql) {
                return Err(LibraryError::MigrationFailed {
                    version: migration.version,
                    message: err.to_string(),
                });
            }
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![migration.version, migration.name, now],
            )?;
            tx.commit()?;
        }

        Ok(())
    }

    /// Returns the highest applied schema migration version (`0` if none).
    pub fn schema_version(&self) -> Result<u32, LibraryError> {
        let version: Option<u32> =
            self.conn
                .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                    row.get(0)
                })?;
        Ok(version.unwrap_or(0))
    }

    /// Executes a closure within an explicit SQLite transaction.
    pub fn with_transaction<F, T>(&mut self, f: F) -> Result<T, LibraryError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, LibraryError>,
    {
        let tx = self.conn.transaction()?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    /// Inserts or retrieves an artist by exact name.
    pub fn upsert_artist(&self, name: &str) -> Result<ArtistRecord, LibraryError> {
        upsert_artist_conn(&self.conn, name)
    }

    /// Retrieves an artist by primary key.
    pub fn get_artist_by_id(&self, id: i64) -> Result<Option<ArtistRecord>, LibraryError> {
        self.conn
            .query_row(
                "SELECT id, name FROM artists WHERE id = ?1",
                params![id],
                |row| {
                    Ok(ArtistRecord {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(LibraryError::from)
    }

    /// Lists all artists ordered alphabetically by name.
    pub fn list_artists(&self) -> Result<Vec<ArtistRecord>, LibraryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM artists ORDER BY name ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(ArtistRecord {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    /// Inserts or updates an album keyed by `(name, artist_id)`.
    pub fn upsert_album(
        &self,
        name: &str,
        artist_id: Option<i64>,
        release_year: Option<u32>,
        artwork_ref: Option<&str>,
    ) -> Result<AlbumRecord, LibraryError> {
        upsert_album_conn(&self.conn, name, artist_id, release_year, artwork_ref)
    }

    /// Retrieves an album by primary key.
    pub fn get_album_by_id(&self, id: i64) -> Result<Option<AlbumRecord>, LibraryError> {
        get_album_by_id_conn(&self.conn, id)
    }

    /// Lists all albums ordered by name.
    pub fn list_albums(&self) -> Result<Vec<AlbumRecord>, LibraryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, artist_id, release_year, artwork_ref FROM albums ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AlbumRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                artist_id: row.get(2)?,
                release_year: row.get(3)?,
                artwork_ref: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    /// Inserts a new track or updates an existing track matching `source_path`.
    pub fn upsert_track(&self, track: &NewTrackRecord) -> Result<TrackRecord, LibraryError> {
        upsert_track_conn(&self.conn, track)
    }

    /// Retrieves a track by primary key.
    pub fn get_track_by_id(&self, id: i64) -> Result<Option<TrackRecord>, LibraryError> {
        self.conn
            .query_row(
                "SELECT id, source_path, title, artist, album, album_artist,
                        artist_id, album_id, genre, duration_ms, codec,
                        sample_rate, bit_depth, channels, file_size,
                        track_number, disc_number, date_added, last_modified,
                        source_file_path, track_start_ms, track_end_ms
                 FROM tracks WHERE id = ?1",
                params![id],
                row_to_track_record,
            )
            .optional()
            .map_err(LibraryError::from)
    }

    /// Retrieves a track by unique `source_path`.
    pub fn get_track_by_path(
        &self,
        source_path: &str,
    ) -> Result<Option<TrackRecord>, LibraryError> {
        get_track_by_path_conn(&self.conn, source_path)
    }

    /// Lists all tracks ordered by album, disc, track number, and title/path.
    pub fn list_tracks(&self) -> Result<Vec<TrackRecord>, LibraryError> {
        list_tracks_conn(&self.conn)
    }

    /// Deletes a track matching `source_path`, returning `true` if a row was removed.
    pub fn delete_track_by_path(&self, source_path: &str) -> Result<bool, LibraryError> {
        let affected = self.conn.execute(
            "DELETE FROM tracks WHERE source_path = ?1",
            params![source_path],
        )?;
        Ok(affected > 0)
    }

    /// Returns the total number of tracks stored in the database.
    pub fn count_tracks(&self) -> Result<usize, LibraryError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    /// Returns the total number of albums stored in the database.
    pub fn count_albums(&self) -> Result<usize, LibraryError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM albums", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    /// Returns the total number of artists stored in the database.
    pub fn count_artists(&self) -> Result<usize, LibraryError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM artists", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    /// Creates a new named playlist, rejecting empty or case-insensitively duplicate names.
    pub fn create_playlist(&self, name: &str) -> Result<PlaylistRecord, LibraryError> {
        let trimmed = normalize_playlist_name(name)?;
        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO playlists (name, created_at, updated_at) VALUES (?1, ?2, ?3)",
            params![trimmed, now, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.get_playlist(id)?
            .ok_or_else(|| LibraryError::Unavailable("inserted playlist missing".to_string()))
    }

    /// Renames an existing playlist, returning `Ok(None)` if `playlist_id` does not exist.
    pub fn rename_playlist(
        &self,
        playlist_id: i64,
        new_name: &str,
    ) -> Result<Option<PlaylistRecord>, LibraryError> {
        let trimmed = normalize_playlist_name(new_name)?;
        let now = unix_timestamp_secs();
        let affected = self.conn.execute(
            "UPDATE playlists SET name = ?1, updated_at = ?2 WHERE id = ?3",
            params![trimmed, now, playlist_id],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_playlist(playlist_id)
    }

    /// Deletes a playlist by ID, returning `true` if a row was removed.
    pub fn delete_playlist(&self, playlist_id: i64) -> Result<bool, LibraryError> {
        let affected = self
            .conn
            .execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        Ok(affected > 0)
    }

    /// Fetches a playlist by ID along with its current track count.
    pub fn get_playlist(&self, playlist_id: i64) -> Result<Option<PlaylistRecord>, LibraryError> {
        self.conn
            .query_row(
                "SELECT p.id, p.name, p.created_at, p.updated_at, COUNT(pt.track_id) AS track_count
                 FROM playlists p
                 LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
                 WHERE p.id = ?1
                 GROUP BY p.id",
                params![playlist_id],
                row_to_playlist_record,
            )
            .optional()
            .map_err(LibraryError::from)
    }

    /// Fetches a playlist by name (case-insensitive) along with its current track count.
    pub fn get_playlist_by_name(&self, name: &str) -> Result<Option<PlaylistRecord>, LibraryError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT p.id, p.name, p.created_at, p.updated_at, COUNT(pt.track_id) AS track_count
                 FROM playlists p
                 LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
                 WHERE p.name = ?1 COLLATE NOCASE
                 GROUP BY p.id",
                params![trimmed],
                row_to_playlist_record,
            )
            .optional()
            .map_err(LibraryError::from)
    }

    /// Lists all persisted playlists ordered alphabetically (case-insensitive).
    pub fn list_playlists(&self) -> Result<Vec<PlaylistRecord>, LibraryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT p.id, p.name, p.created_at, p.updated_at, COUNT(pt.track_id) AS track_count
             FROM playlists p
             LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
             GROUP BY p.id
             ORDER BY p.name COLLATE NOCASE ASC, p.id ASC",
        )?;
        let rows = stmt.query_map([], row_to_playlist_record)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    /// Returns all tracks belonging to `playlist_id` ordered by ascending `position`.
    pub fn get_playlist_tracks(
        &self,
        playlist_id: i64,
    ) -> Result<Vec<PlaylistTrackRecord>, LibraryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id, t.source_path, t.title, t.artist, t.album, t.album_artist,
                    t.artist_id, t.album_id, t.genre, t.duration_ms, t.codec,
                    t.sample_rate, t.bit_depth, t.channels, t.file_size,
                    t.track_number, t.disc_number, t.date_added, t.last_modified,
                    t.source_file_path, t.track_start_ms, t.track_end_ms,
                    pt.position
             FROM playlist_tracks pt
             INNER JOIN tracks t ON t.id = pt.track_id
             WHERE pt.playlist_id = ?1
             ORDER BY pt.position ASC",
        )?;
        let rows = stmt.query_map(params![playlist_id], |row| {
            let track = row_to_track_record(row)?;
            let position: i64 = row.get(22)?;
            Ok(PlaylistTrackRecord {
                playlist_id,
                position: position.max(0) as usize,
                track,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    /// Returns a bounded viewport slice of tracks belonging to `playlist_id` ordered by `position`.
    pub fn get_playlist_tracks_window(
        &self,
        playlist_id: i64,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<PlaylistTrackRecord>, LibraryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id, t.source_path, t.title, t.artist, t.album, t.album_artist,
                    t.artist_id, t.album_id, t.genre, t.duration_ms, t.codec,
                    t.sample_rate, t.bit_depth, t.channels, t.file_size,
                    t.track_number, t.disc_number, t.date_added, t.last_modified,
                    t.source_file_path, t.track_start_ms, t.track_end_ms,
                    pt.position
             FROM playlist_tracks pt
             INNER JOIN tracks t ON t.id = pt.track_id
             WHERE pt.playlist_id = ?1
             ORDER BY pt.position ASC
             LIMIT ?2 OFFSET ?3",
        )?;
        let rows = stmt.query_map(params![playlist_id, limit as i64, offset as i64], |row| {
            let track = row_to_track_record(row)?;
            let position: i64 = row.get(22)?;
            Ok(PlaylistTrackRecord {
                playlist_id,
                position: position.max(0) as usize,
                track,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    /// Lists CUE virtual tracks backed by `source_file_path` in ascending timeline order.
    pub fn list_cue_tracks_for_source(
        &self,
        source_file_path: &str,
    ) -> Result<Vec<TrackRecord>, LibraryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, source_path, title, artist, album, album_artist,
                    artist_id, album_id, genre, duration_ms, codec,
                    sample_rate, bit_depth, channels, file_size,
                    track_number, disc_number, date_added, last_modified,
                    source_file_path, track_start_ms, track_end_ms
             FROM tracks
             WHERE source_file_path = ?1
             ORDER BY track_start_ms ASC, track_end_ms ASC",
        )?;
        let rows = stmt.query_map(params![source_file_path], row_to_track_record)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(LibraryError::from)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

fn normalize_playlist_name(name: &str) -> Result<&str, LibraryError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(LibraryError::Unavailable(
            "playlist name cannot be empty".to_string(),
        ));
    }
    Ok(trimmed)
}

fn row_to_playlist_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlaylistRecord> {
    let track_count: i64 = row.get(4)?;
    Ok(PlaylistRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
        updated_at: row.get(3)?,
        track_count: track_count.max(0) as usize,
    })
}

pub(crate) fn upsert_artist_conn(
    conn: &Connection,
    name: &str,
) -> Result<ArtistRecord, LibraryError> {
    conn.execute(
        "INSERT OR IGNORE INTO artists (name) VALUES (?1)",
        params![name],
    )?;
    conn.query_row(
        "SELECT id, name FROM artists WHERE name = ?1",
        params![name],
        |row| {
            Ok(ArtistRecord {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        },
    )
    .map_err(LibraryError::from)
}

pub(crate) fn get_album_by_id_conn(
    conn: &Connection,
    id: i64,
) -> Result<Option<AlbumRecord>, LibraryError> {
    conn.query_row(
        "SELECT id, name, artist_id, release_year, artwork_ref FROM albums WHERE id = ?1",
        params![id],
        |row| {
            Ok(AlbumRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                artist_id: row.get(2)?,
                release_year: row.get(3)?,
                artwork_ref: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(LibraryError::from)
}

pub(crate) fn upsert_album_conn(
    conn: &Connection,
    name: &str,
    artist_id: Option<i64>,
    release_year: Option<u32>,
    artwork_ref: Option<&str>,
) -> Result<AlbumRecord, LibraryError> {
    let existing_id: Option<i64> = match artist_id {
        Some(aid) => conn
            .query_row(
                "SELECT id FROM albums WHERE name = ?1 AND artist_id = ?2",
                params![name, aid],
                |row| row.get(0),
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT id FROM albums WHERE name = ?1 AND artist_id IS NULL",
                params![name],
                |row| row.get(0),
            )
            .optional()?,
    };

    let album_id = if let Some(id) = existing_id {
        conn.execute(
            "UPDATE albums
             SET release_year = COALESCE(?1, release_year),
                 artwork_ref = COALESCE(?2, artwork_ref)
             WHERE id = ?3",
            params![release_year, artwork_ref, id],
        )?;
        id
    } else {
        conn.execute(
            "INSERT INTO albums (name, artist_id, release_year, artwork_ref)
             VALUES (?1, ?2, ?3, ?4)",
            params![name, artist_id, release_year, artwork_ref],
        )?;
        conn.last_insert_rowid()
    };

    get_album_by_id_conn(conn, album_id)?
        .ok_or_else(|| LibraryError::Unavailable("inserted album missing".to_string()))
}

pub(crate) fn upsert_track_conn(
    conn: &Connection,
    track: &NewTrackRecord,
) -> Result<TrackRecord, LibraryError> {
    let now = unix_timestamp_secs();
    let duration_ms = track.duration_ms.map(|d| d as i64);
    let file_size = track.file_size as i64;
    let track_start_ms = track.track_start_ms.map(|d| d as i64);
    let track_end_ms = track.track_end_ms.map(|d| d as i64);

    conn.execute(
        "INSERT INTO tracks (
            source_path, title, artist, album, album_artist,
            artist_id, album_id, genre, duration_ms, codec,
            sample_rate, bit_depth, channels, file_size,
            track_number, disc_number, date_added, last_modified,
            source_file_path, track_start_ms, track_end_ms
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18,
            ?19, ?20, ?21
        )
        ON CONFLICT(source_path) DO UPDATE SET
            title = excluded.title,
            artist = excluded.artist,
            album = excluded.album,
            album_artist = excluded.album_artist,
            artist_id = excluded.artist_id,
            album_id = excluded.album_id,
            genre = excluded.genre,
            duration_ms = excluded.duration_ms,
            codec = excluded.codec,
            sample_rate = excluded.sample_rate,
            bit_depth = excluded.bit_depth,
            channels = excluded.channels,
            file_size = excluded.file_size,
            track_number = excluded.track_number,
            disc_number = excluded.disc_number,
            last_modified = excluded.last_modified,
            source_file_path = excluded.source_file_path,
            track_start_ms = excluded.track_start_ms,
            track_end_ms = excluded.track_end_ms",
        params![
            track.source_path,
            track.title,
            track.artist,
            track.album,
            track.album_artist,
            track.artist_id,
            track.album_id,
            track.genre,
            duration_ms,
            track.codec,
            track.sample_rate,
            track.bit_depth,
            track.channels,
            file_size,
            track.track_number,
            track.disc_number,
            now,
            track.last_modified,
            track.source_file_path,
            track_start_ms,
            track_end_ms,
        ],
    )?;

    get_track_by_path_conn(conn, &track.source_path)?
        .ok_or_else(|| LibraryError::Unavailable("upserted track missing".to_string()))
}

pub(crate) fn get_track_by_path_conn(
    conn: &Connection,
    source_path: &str,
) -> Result<Option<TrackRecord>, LibraryError> {
    conn.query_row(
        "SELECT id, source_path, title, artist, album, album_artist,
                artist_id, album_id, genre, duration_ms, codec,
                sample_rate, bit_depth, channels, file_size,
                track_number, disc_number, date_added, last_modified,
                source_file_path, track_start_ms, track_end_ms
         FROM tracks WHERE source_path = ?1",
        params![source_path],
        row_to_track_record,
    )
    .optional()
    .map_err(LibraryError::from)
}

pub(crate) fn list_tracks_conn(conn: &Connection) -> Result<Vec<TrackRecord>, LibraryError> {
    let mut stmt = conn.prepare(
        "SELECT id, source_path, title, artist, album, album_artist,
                artist_id, album_id, genre, duration_ms, codec,
                sample_rate, bit_depth, channels, file_size,
                track_number, disc_number, date_added, last_modified,
                source_file_path, track_start_ms, track_end_ms
         FROM tracks
         ORDER BY COALESCE(album, ''), COALESCE(disc_number, 0),
                  COALESCE(track_number, 0), COALESCE(title, source_path)",
    )?;
    let rows = stmt.query_map([], row_to_track_record)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(LibraryError::from)
}

pub(crate) fn update_track_source_path_conn(
    conn: &Connection,
    id: i64,
    new_source_path: &str,
) -> Result<(), LibraryError> {
    conn.execute(
        "UPDATE tracks SET source_path = ?1 WHERE id = ?2",
        params![new_source_path, id],
    )?;
    Ok(())
}

pub(crate) fn delete_track_by_id_conn(conn: &Connection, id: i64) -> Result<bool, LibraryError> {
    let affected = conn.execute("DELETE FROM tracks WHERE id = ?1", params![id])?;
    Ok(affected > 0)
}

pub(crate) fn prune_orphaned_albums_and_artists_conn(
    conn: &Connection,
) -> Result<(usize, usize), LibraryError> {
    let pruned_albums = conn.execute(
        "DELETE FROM albums WHERE id NOT IN (
            SELECT DISTINCT album_id FROM tracks WHERE album_id IS NOT NULL
        )",
        [],
    )?;
    let pruned_artists = conn.execute(
        "DELETE FROM artists WHERE id NOT IN (
            SELECT DISTINCT artist_id FROM tracks WHERE artist_id IS NOT NULL
            UNION
            SELECT DISTINCT artist_id FROM albums WHERE artist_id IS NOT NULL
        )",
        [],
    )?;
    Ok((pruned_albums, pruned_artists))
}

pub(crate) fn row_to_track_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRecord> {
    let duration_ms: Option<i64> = row.get(9)?;
    let file_size: i64 = row.get(14)?;
    let track_start_ms: Option<i64> = row.get(20)?;
    let track_end_ms: Option<i64> = row.get(21)?;
    Ok(TrackRecord {
        id: row.get(0)?,
        source_path: row.get(1)?,
        title: row.get(2)?,
        artist: row.get(3)?,
        album: row.get(4)?,
        album_artist: row.get(5)?,
        artist_id: row.get(6)?,
        album_id: row.get(7)?,
        genre: row.get(8)?,
        duration_ms: duration_ms.map(|d| d.max(0) as u64),
        codec: row.get(10)?,
        sample_rate: row.get(11)?,
        bit_depth: row.get(12)?,
        channels: row.get(13)?,
        file_size: file_size.max(0) as u64,
        track_number: row.get(15)?,
        disc_number: row.get(16)?,
        date_added: row.get(17)?,
        last_modified: row.get(18)?,
        source_file_path: row.get(19)?,
        track_start_ms: track_start_ms.map(|d| d.max(0) as u64),
        track_end_ms: track_end_ms.map(|d| d.max(0) as u64),
    })
}

pub(crate) fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_in_memory_and_runs_idempotent_migrations() {
        let mut db = LibraryDatabase::open_in_memory().expect("open in-memory db");
        assert_eq!(db.schema_version().unwrap(), 7);

        // Re-running migrations should be a safe no-op
        db.run_migrations().expect("idempotent migrations");
        assert_eq!(db.schema_version().unwrap(), 7);
    }

    #[test]
    fn persists_to_disk_and_reopens_cleanly() {
        let temp_dir = std::env::temp_dir().join("termwave_phase19_db_test");
        let _ = fs::remove_dir_all(&temp_dir);
        let db_path = temp_dir.join("nested").join("library.sqlite");

        {
            let db = LibraryDatabase::open(&db_path).expect("create persistent db");
            assert_eq!(db.schema_version().unwrap(), 7);
            let artist = db.upsert_artist("Miles Davis").unwrap();
            let album = db
                .upsert_album("Kind of Blue", Some(artist.id), Some(1959), Some("cover_1"))
                .unwrap();
            let track = db
                .upsert_track(&NewTrackRecord {
                    source_path: "/music/so_what.flac".to_string(),
                    title: Some("So What".to_string()),
                    artist: Some("Miles Davis".to_string()),
                    album: Some("Kind of Blue".to_string()),
                    album_artist: Some("Miles Davis".to_string()),
                    artist_id: Some(artist.id),
                    album_id: Some(album.id),
                    genre: Some("Jazz".to_string()),
                    duration_ms: Some(562_000),
                    codec: "FLAC".to_string(),
                    sample_rate: Some(96_000),
                    bit_depth: Some(24),
                    channels: Some(2),
                    file_size: 120_000_000,
                    track_number: Some(1),
                    disc_number: Some(1),
                    last_modified: Some(1_700_000_000),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(track.title.as_deref(), Some("So What"));
        }

        // Re-open existing database file and verify persisted state
        let reopened = LibraryDatabase::open(&db_path).expect("reopen persistent db");
        assert_eq!(reopened.count_artists().unwrap(), 1);
        assert_eq!(reopened.count_albums().unwrap(), 1);
        assert_eq!(reopened.count_tracks().unwrap(), 1);

        let stored = reopened
            .get_track_by_path("/music/so_what.flac")
            .unwrap()
            .expect("track should persist");
        assert_eq!(stored.sample_rate, Some(96_000));
        assert_eq!(stored.bit_depth, Some(24));

        drop(reopened);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn upserts_avoid_duplicates_and_support_queries_and_deletes() {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let a1 = db.upsert_artist("Daft Punk").unwrap();
        let a2 = db.upsert_artist("Daft Punk").unwrap();
        assert_eq!(a1.id, a2.id);
        assert_eq!(db.count_artists().unwrap(), 1);

        let alb1 = db
            .upsert_album("Discovery", Some(a1.id), Some(2001), None)
            .unwrap();
        let alb2 = db
            .upsert_album("Discovery", Some(a1.id), Some(2001), Some("art_hash"))
            .unwrap();
        assert_eq!(alb1.id, alb2.id);
        assert_eq!(alb2.artwork_ref.as_deref(), Some("art_hash"));
        assert_eq!(db.count_albums().unwrap(), 1);

        let mut track = NewTrackRecord {
            source_path: "/music/one_more_time.flac".to_string(),
            title: Some("One More Time".to_string()),
            artist: Some("Daft Punk".to_string()),
            album: Some("Discovery".to_string()),
            album_artist: Some("Daft Punk".to_string()),
            artist_id: Some(a1.id),
            album_id: Some(alb1.id),
            genre: Some("Electronic".to_string()),
            duration_ms: Some(320_000),
            codec: "FLAC".to_string(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            file_size: 40_000_000,
            track_number: Some(1),
            disc_number: Some(1),
            last_modified: Some(100),
            ..Default::default()
        };
        let inserted = db.upsert_track(&track).unwrap();
        track.title = Some("One More Time (Remastered)".to_string());
        track.last_modified = Some(200);
        let updated = db.upsert_track(&track).unwrap();

        assert_eq!(inserted.id, updated.id);
        assert_eq!(updated.title.as_deref(), Some("One More Time (Remastered)"));
        assert_eq!(db.count_tracks().unwrap(), 1);
        assert_eq!(db.list_tracks().unwrap().len(), 1);
        assert_eq!(db.list_albums().unwrap().len(), 1);
        assert_eq!(db.list_artists().unwrap().len(), 1);

        assert!(
            db.delete_track_by_path("/music/one_more_time.flac")
                .unwrap()
        );
        assert!(
            !db.delete_track_by_path("/music/one_more_time.flac")
                .unwrap()
        );
        assert_eq!(db.count_tracks().unwrap(), 0);
    }

    #[test]
    fn enforces_foreign_key_constraints() {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let err = db
            .upsert_album("Orphan", Some(999_999), None, None)
            .unwrap_err();
        assert!(matches!(err, LibraryError::Database(_)));
    }

    #[test]
    fn playlist_crud_and_case_insensitive_uniqueness() {
        let db = LibraryDatabase::open_in_memory().unwrap();

        assert!(matches!(
            db.create_playlist("   "),
            Err(LibraryError::Unavailable(_))
        ));

        let created = db.create_playlist("  Late Night Jazz  ").unwrap();
        assert_eq!(created.name, "Late Night Jazz");
        assert_eq!(created.track_count, 0);

        let dup_err = db.create_playlist("late night jazz").unwrap_err();
        assert!(matches!(dup_err, LibraryError::Database(_)));

        let second = db.create_playlist("Ambient Focus").unwrap();
        let listed = db.list_playlists().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "Ambient Focus");
        assert_eq!(listed[1].name, "Late Night Jazz");

        let found = db
            .get_playlist_by_name("LATE NIGHT JAZZ")
            .unwrap()
            .expect("lookup by name");
        assert_eq!(found.id, created.id);

        let renamed = db
            .rename_playlist(created.id, "Midnight Vinyl")
            .unwrap()
            .expect("renamed playlist");
        assert_eq!(renamed.name, "Midnight Vinyl");
        assert!(db.rename_playlist(999_999, "Ghost").unwrap().is_none());

        assert!(db.delete_playlist(second.id).unwrap());
        assert!(!db.delete_playlist(second.id).unwrap());
        assert_eq!(db.list_playlists().unwrap().len(), 1);
    }

    #[test]
    fn playlist_tracks_query_returns_ordered_records_and_cascades_on_delete() {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let playlist = db.create_playlist("Mix").unwrap();

        let track_a = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/a.flac".to_string(),
                title: Some("Track A".to_string()),
                artist: None,
                album: None,
                album_artist: None,
                artist_id: None,
                album_id: None,
                genre: None,
                duration_ms: Some(120_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 1024,
                track_number: Some(1),
                disc_number: Some(1),
                last_modified: Some(100),
                ..Default::default()
            })
            .unwrap();
        let track_b = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/b.flac".to_string(),
                title: Some("Track B".to_string()),
                artist: None,
                album: None,
                album_artist: None,
                artist_id: None,
                album_id: None,
                genre: None,
                duration_ms: Some(180_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(48_000),
                bit_depth: Some(24),
                channels: Some(2),
                file_size: 2048,
                track_number: Some(2),
                disc_number: Some(1),
                last_modified: Some(100),
                ..Default::default()
            })
            .unwrap();

        db.conn()
            .execute(
                "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                params![playlist.id, track_b.id, 1_i64],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                params![playlist.id, track_a.id, 0_i64],
            )
            .unwrap();

        let refreshed = db.get_playlist(playlist.id).unwrap().unwrap();
        assert_eq!(refreshed.track_count, 2);

        let tracks = db.get_playlist_tracks(playlist.id).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].position, 0);
        assert_eq!(tracks[0].track.id, track_a.id);
        assert_eq!(tracks[1].position, 1);
        assert_eq!(tracks[1].track.id, track_b.id);

        // Deleting a track cascades out of playlist_tracks.
        assert!(db.delete_track_by_path("/music/a.flac").unwrap());
        let after_track_delete = db.get_playlist_tracks(playlist.id).unwrap();
        assert_eq!(after_track_delete.len(), 1);
        assert_eq!(after_track_delete[0].track.id, track_b.id);

        // Deleting the playlist cascades remaining playlist_tracks rows.
        assert!(db.delete_playlist(playlist.id).unwrap());
        let remaining_rows: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM playlist_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_rows, 0);
    }

    #[test]
    fn migrates_v4_database_to_v5_without_data_loss() {
        let temp_dir = std::env::temp_dir().join("termwave_phase69_v4_upgrade_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let db_path = temp_dir.join("library.sqlite");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at INTEGER NOT NULL
                );",
            )
            .unwrap();
            for migration in MIGRATIONS.iter().filter(|m| m.version <= 4) {
                conn.execute_batch(migration.sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                    params![migration.version, migration.name, 100_i64],
                )
                .unwrap();
            }

            conn.execute(
                "INSERT INTO tracks (
                    source_path, title, codec, file_size, date_added
                ) VALUES ('/music/legacy.flac', 'Legacy Track', 'FLAC', 4096, 100)",
                [],
            )
            .unwrap();
            let track_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO favorites (track_id, date_added) VALUES (?1, 101)",
                params![track_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO playback_history (track_id, played_at, playback_duration_ms)
                 VALUES (?1, 102, 5000)",
                params![track_id],
            )
            .unwrap();
        }

        {
            let db = LibraryDatabase::open(&db_path).expect("upgrade v4 db to v7");
            assert_eq!(db.schema_version().unwrap(), 7);
            assert_eq!(db.count_tracks().unwrap(), 1);
            let tracks = db.list_tracks().unwrap();
            assert_eq!(tracks[0].title.as_deref(), Some("Legacy Track"));

            let fav_count: i64 = db
                .conn()
                .query_row("SELECT COUNT(*) FROM favorites", [], |r| r.get(0))
                .unwrap();
            let history_count: i64 = db
                .conn()
                .query_row("SELECT COUNT(*) FROM playback_history", [], |r| r.get(0))
                .unwrap();
            assert_eq!(fav_count, 1);
            assert_eq!(history_count, 1);

            let playlist = db.create_playlist("Upgraded Playlist").unwrap();
            assert_eq!(playlist.name, "Upgraded Playlist");
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn playlist_and_cue_queries_use_covering_indexes_without_temp_btree() {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let explain_playlist: Vec<String> = db
            .conn()
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT t.id, pt.position
                 FROM playlist_tracks pt
                 INNER JOIN tracks t ON t.id = pt.track_id
                 WHERE pt.playlist_id = 1
                 ORDER BY pt.position ASC
                 LIMIT 50 OFFSET 0",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let joined_playlist = explain_playlist.join(" | ");
        assert!(
            !joined_playlist.contains("USE TEMP B-TREE FOR ORDER BY"),
            "playlist query should not sort via temp B-tree: {joined_playlist}"
        );

        let explain_cue: Vec<String> = db
            .conn()
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT id FROM tracks
                 WHERE source_file_path = '/music/album.flac'
                 ORDER BY track_start_ms ASC, track_end_ms ASC",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let joined_cue = explain_cue.join(" | ");
        assert!(
            joined_cue.contains("idx_tracks_source_file_span")
                && !joined_cue.contains("USE TEMP B-TREE FOR ORDER BY"),
            "CUE span query should use covering index without temp sort: {joined_cue}"
        );

        let started = std::time::Instant::now();
        let artist = db.upsert_artist("Bench Artist").unwrap();
        let album = db
            .upsert_album("Bench Album", Some(artist.id), Some(2025), None)
            .unwrap();
        let pl = db.create_playlist("Large Mix").unwrap();
        let mut ids = Vec::with_capacity(500);
        for i in 0..500_u64 {
            let track = db
                .upsert_track(&NewTrackRecord {
                    source_path: format!("/bench/album.flac#cue:{i}"),
                    title: Some(format!("Track {i:03}")),
                    artist: Some("Bench Artist".to_string()),
                    album: Some("Bench Album".to_string()),
                    album_artist: None,
                    artist_id: Some(artist.id),
                    album_id: Some(album.id),
                    genre: None,
                    duration_ms: Some(180_000),
                    codec: "FLAC".to_string(),
                    sample_rate: Some(96_000),
                    bit_depth: Some(24),
                    channels: Some(2),
                    file_size: 1024,
                    track_number: Some((i + 1) as u32),
                    disc_number: Some(1),
                    last_modified: Some(100),
                    source_file_path: Some("/bench/album.flac".to_string()),
                    track_start_ms: Some(i * 1000),
                    track_end_ms: Some((i + 1) * 1000),
                })
                .unwrap();
            ids.push(track.id);
        }
        for (pos, tid) in ids.iter().enumerate() {
            db.conn()
                .execute(
                    "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                    params![pl.id, tid, pos as i64],
                )
                .unwrap();
        }
        let query_started = std::time::Instant::now();
        let window = db.get_playlist_tracks_window(pl.id, 200, 50).unwrap();
        let cue_rows = db.list_cue_tracks_for_source("/bench/album.flac").unwrap();
        let query_elapsed = query_started.elapsed();
        assert_eq!(window.len(), 50);
        assert_eq!(window[0].position, 200);
        assert_eq!(cue_rows.len(), 500);
        eprintln!(
            "[PERF] sqlite_setup_500_cue={:?} sqlite_window50_and_cue500={:?}",
            started.elapsed(),
            query_elapsed
        );
    }
}
