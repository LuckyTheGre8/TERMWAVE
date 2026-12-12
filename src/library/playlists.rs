//! Transactional playlist track ordering and playback queue bridge.

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, Transaction, params};

use crate::audio::TrackQueue;

use super::LibraryError;
use super::db::{LibraryDatabase, PlaylistRecord, unix_timestamp_secs};

/// Result of resolving a persisted playlist for playback in [`TrackQueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPlaylistQueue {
    /// Metadata for the loaded playlist.
    pub playlist: PlaylistRecord,
    /// Playable local file paths found on disk, in playlist order.
    pub paths: Vec<PathBuf>,
    /// Referenced track paths that are currently missing or unreadable as files.
    pub missing_paths: Vec<PathBuf>,
}

impl LoadedPlaylistQueue {
    /// Converts the available track paths into a [`TrackQueue`].
    ///
    /// Returns [`LibraryError::Unavailable`] if no playable files remain.
    pub fn into_track_queue(self) -> Result<TrackQueue, LibraryError> {
        if self.paths.is_empty() {
            return Err(LibraryError::Unavailable(format!(
                "playlist '{}' has no playable tracks on disk",
                self.playlist.name
            )));
        }
        Ok(TrackQueue::new(self.paths))
    }
}

impl LibraryDatabase {
    /// Appends `track_id` to the end of `playlist_id` and returns its 0-based position.
    pub fn add_track_to_playlist(
        &mut self,
        playlist_id: i64,
        track_id: i64,
    ) -> Result<usize, LibraryError> {
        let now = unix_timestamp_secs();
        self.with_transaction(|tx| {
            ensure_playlist_exists(tx, playlist_id)?;
            ensure_track_exists(tx, track_id)?;
            let next_pos: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
                params![playlist_id],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                params![playlist_id, track_id, next_pos],
            )?;
            touch_playlist_updated_at(tx, playlist_id, now)?;
            Ok(next_pos.max(0) as usize)
        })
    }

    /// Removes the track at `position` from `playlist_id` and compacts subsequent positions.
    ///
    /// Returns `Ok(false)` if `position` is out of range for the playlist.
    pub fn remove_track_from_playlist(
        &mut self,
        playlist_id: i64,
        position: usize,
    ) -> Result<bool, LibraryError> {
        let now = unix_timestamp_secs();
        let pos_i64 = position as i64;
        self.with_transaction(|tx| {
            ensure_playlist_exists(tx, playlist_id)?;
            let affected = tx.execute(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
                params![playlist_id, pos_i64],
            )?;
            if affected == 0 {
                return Ok(false);
            }
            // Shift subsequent positions down in two passes so `(playlist_id, position)` never collides.
            tx.execute(
                "UPDATE playlist_tracks SET position = -position WHERE playlist_id = ?1 AND position > ?2",
                params![playlist_id, pos_i64],
            )?;
            tx.execute(
                "UPDATE playlist_tracks SET position = (-position) - 1 WHERE playlist_id = ?1 AND position < 0",
                params![playlist_id],
            )?;
            touch_playlist_updated_at(tx, playlist_id, now)?;
            Ok(true)
        })
    }

    /// Moves the track at `from_pos` to `to_pos` inside `playlist_id`, preserving contiguous positions.
    pub fn reorder_playlist_track(
        &mut self,
        playlist_id: i64,
        from_pos: usize,
        to_pos: usize,
    ) -> Result<(), LibraryError> {
        let now = unix_timestamp_secs();
        self.with_transaction(|tx| {
            ensure_playlist_exists(tx, playlist_id)?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM playlist_tracks WHERE playlist_id = ?1",
                params![playlist_id],
                |row| row.get(0),
            )?;
            let len = count.max(0) as usize;
            if from_pos >= len || to_pos >= len {
                return Err(LibraryError::Unavailable(format!(
                    "playlist reorder indices ({from_pos} -> {to_pos}) out of bounds for length {len}"
                )));
            }
            if from_pos == to_pos {
                return Ok(());
            }

            let from_i64 = from_pos as i64;
            let to_i64 = to_pos as i64;

            // Park the moving row at sentinel `-1` before shifting the intermediate range.
            tx.execute(
                "UPDATE playlist_tracks SET position = -1 WHERE playlist_id = ?1 AND position = ?2",
                params![playlist_id, from_i64],
            )?;

            if from_pos < to_pos {
                tx.execute(
                    "UPDATE playlist_tracks SET position = -position - 10
                     WHERE playlist_id = ?1 AND position > ?2 AND position <= ?3",
                    params![playlist_id, from_i64, to_i64],
                )?;
                tx.execute(
                    "UPDATE playlist_tracks SET position = (-position - 10) - 1
                     WHERE playlist_id = ?1 AND position <= -10",
                    params![playlist_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE playlist_tracks SET position = -position - 10
                     WHERE playlist_id = ?1 AND position >= ?2 AND position < ?3",
                    params![playlist_id, to_i64, from_i64],
                )?;
                tx.execute(
                    "UPDATE playlist_tracks SET position = (-position - 10) + 1
                     WHERE playlist_id = ?1 AND position <= -10",
                    params![playlist_id],
                )?;
            }

            tx.execute(
                "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND position = -1",
                params![to_i64, playlist_id],
            )?;
            touch_playlist_updated_at(tx, playlist_id, now)?;
            Ok(())
        })
    }

    /// Removes all tracks from `playlist_id`, returning the number of removed rows.
    pub fn clear_playlist(&mut self, playlist_id: i64) -> Result<usize, LibraryError> {
        let now = unix_timestamp_secs();
        self.with_transaction(|tx| {
            ensure_playlist_exists(tx, playlist_id)?;
            let removed = tx.execute(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
                params![playlist_id],
            )?;
            touch_playlist_updated_at(tx, playlist_id, now)?;
            Ok(removed)
        })
    }

    /// Atomically replaces all tracks in `playlist_id` with `track_ids` in the given order.
    pub fn replace_playlist_tracks(
        &mut self,
        playlist_id: i64,
        track_ids: &[i64],
    ) -> Result<(), LibraryError> {
        let now = unix_timestamp_secs();
        self.with_transaction(|tx| {
            ensure_playlist_exists(tx, playlist_id)?;
            tx.execute(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
                params![playlist_id],
            )?;
            for (position, &track_id) in track_ids.iter().enumerate() {
                ensure_track_exists(tx, track_id)?;
                tx.execute(
                    "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                    params![playlist_id, track_id, position as i64],
                )?;
            }
            touch_playlist_updated_at(tx, playlist_id, now)?;
            Ok(())
        })
    }

    /// Creates a new persisted playlist from the ordered tracks in `queue`.
    ///
    /// Every track in `queue` must exist in the library database; otherwise the
    /// transaction rolls back and returns [`LibraryError::PathNotFound`].
    pub fn save_queue_as_playlist(
        &mut self,
        name: &str,
        queue: &TrackQueue,
    ) -> Result<PlaylistRecord, LibraryError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(LibraryError::Unavailable(
                "playlist name cannot be empty".to_string(),
            ));
        }
        if queue.is_empty() {
            return Err(LibraryError::Unavailable(
                "cannot save an empty playback queue as a playlist".to_string(),
            ));
        }

        let now = unix_timestamp_secs();
        let playlist_id = self.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO playlists (name, created_at, updated_at) VALUES (?1, ?2, ?3)",
                params![trimmed, now, now],
            )?;
            let playlist_id = tx.last_insert_rowid();

            for (position, path) in queue.tracks().iter().enumerate() {
                let path_str = path.to_string_lossy();
                let track_id: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM tracks WHERE source_path = ?1",
                        params![path_str.as_ref()],
                        |row| row.get(0),
                    )
                    .optional()?;
                let track_id = track_id.ok_or_else(|| LibraryError::PathNotFound {
                    path: path.clone(),
                })?;
                tx.execute(
                    "INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
                    params![playlist_id, track_id, position as i64],
                )?;
            }
            Ok(playlist_id)
        })?;

        self.get_playlist(playlist_id)?
            .ok_or_else(|| LibraryError::Unavailable("saved queue playlist missing".to_string()))
    }

    /// Loads a persisted playlist and checks which referenced files exist on disk.
    pub fn load_playlist_tracks_for_queue(
        &self,
        playlist_id: i64,
    ) -> Result<LoadedPlaylistQueue, LibraryError> {
        let playlist = self.get_playlist(playlist_id)?.ok_or_else(|| {
            LibraryError::Unavailable(format!("playlist not found: id {playlist_id}"))
        })?;
        let entries = self.get_playlist_tracks(playlist_id)?;
        let mut paths = Vec::with_capacity(entries.len());
        let mut missing_paths = Vec::new();
        for entry in entries {
            let path = PathBuf::from(&entry.track.source_path);
            if Path::new(&path).is_file() {
                paths.push(path);
            } else {
                missing_paths.push(path);
            }
        }

        Ok(LoadedPlaylistQueue {
            playlist,
            paths,
            missing_paths,
        })
    }
}

fn ensure_playlist_exists(tx: &Transaction<'_>, playlist_id: i64) -> Result<(), LibraryError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT id FROM playlists WHERE id = ?1",
            params![playlist_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(LibraryError::Unavailable(format!(
            "playlist not found: id {playlist_id}"
        )));
    }
    Ok(())
}

fn ensure_track_exists(tx: &Transaction<'_>, track_id: i64) -> Result<(), LibraryError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT id FROM tracks WHERE id = ?1",
            params![track_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(LibraryError::TrackNotFound { track_id });
    }
    Ok(())
}

fn touch_playlist_updated_at(
    tx: &Transaction<'_>,
    playlist_id: i64,
    now: i64,
) -> Result<(), LibraryError> {
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, playlist_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::library::NewTrackRecord;

    fn insert_test_track(db: &LibraryDatabase, path: &str, title: &str) -> i64 {
        db.upsert_track(&NewTrackRecord {
            source_path: path.to_string(),
            title: Some(title.to_string()),
            artist: Some("Artist".to_string()),
            album: Some("Album".to_string()),
            album_artist: None,
            artist_id: None,
            album_id: None,
            genre: None,
            duration_ms: Some(120_000),
            codec: "FLAC".to_string(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            file_size: 2048,
            track_number: None,
            disc_number: None,
            last_modified: Some(100),
            ..Default::default()
        })
        .unwrap()
        .id
    }

    #[test]
    fn add_remove_reorder_and_clear_maintain_contiguous_positions() {
        let mut db = LibraryDatabase::open_in_memory().unwrap();
        let playlist = db.create_playlist("Road Trip").unwrap();
        let t1 = insert_test_track(&db, "/music/1.flac", "One");
        let t2 = insert_test_track(&db, "/music/2.flac", "Two");
        let t3 = insert_test_track(&db, "/music/3.flac", "Three");
        let t4 = insert_test_track(&db, "/music/4.flac", "Four");

        assert_eq!(db.add_track_to_playlist(playlist.id, t1).unwrap(), 0);
        assert_eq!(db.add_track_to_playlist(playlist.id, t2).unwrap(), 1);
        assert_eq!(db.add_track_to_playlist(playlist.id, t3).unwrap(), 2);
        assert_eq!(db.add_track_to_playlist(playlist.id, t4).unwrap(), 3);

        // Move index 0 -> 2: [t2, t3, t1, t4]
        db.reorder_playlist_track(playlist.id, 0, 2).unwrap();
        let ids: Vec<i64> = db
            .get_playlist_tracks(playlist.id)
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(idx, row)| {
                assert_eq!(row.position, idx);
                row.track.id
            })
            .collect();
        assert_eq!(ids, vec![t2, t3, t1, t4]);

        // Move index 3 -> 1: [t2, t4, t3, t1]
        db.reorder_playlist_track(playlist.id, 3, 1).unwrap();
        let ids: Vec<i64> = db
            .get_playlist_tracks(playlist.id)
            .unwrap()
            .into_iter()
            .map(|row| row.track.id)
            .collect();
        assert_eq!(ids, vec![t2, t4, t3, t1]);

        // Out-of-bounds reorder fails cleanly without mutating state.
        assert!(db.reorder_playlist_track(playlist.id, 0, 99).is_err());

        // Remove middle position 1 -> [t2, t3, t1] with contiguous 0..3.
        assert!(db.remove_track_from_playlist(playlist.id, 1).unwrap());
        assert!(!db.remove_track_from_playlist(playlist.id, 99).unwrap());
        let after_remove = db.get_playlist_tracks(playlist.id).unwrap();
        assert_eq!(
            after_remove
                .iter()
                .map(|r| (r.position, r.track.id))
                .collect::<Vec<_>>(),
            vec![(0, t2), (1, t3), (2, t1)]
        );

        assert_eq!(db.clear_playlist(playlist.id).unwrap(), 3);
        assert!(db.get_playlist_tracks(playlist.id).unwrap().is_empty());
    }

    #[test]
    fn replace_playlist_tracks_rolls_back_on_missing_track() {
        let mut db = LibraryDatabase::open_in_memory().unwrap();
        let playlist = db.create_playlist("Rollback Test").unwrap();
        let t1 = insert_test_track(&db, "/music/a.flac", "A");
        let t2 = insert_test_track(&db, "/music/b.flac", "B");
        db.add_track_to_playlist(playlist.id, t1).unwrap();

        let err = db
            .replace_playlist_tracks(playlist.id, &[t2, 999_999])
            .unwrap_err();
        assert!(matches!(
            err,
            LibraryError::TrackNotFound { track_id: 999_999 }
        ));

        // Original playlist contents must remain intact after rollback.
        let rows = db.get_playlist_tracks(playlist.id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].track.id, t1);
    }

    #[test]
    fn save_queue_as_playlist_and_load_with_missing_file_detection() {
        let temp_dir = std::env::temp_dir().join("termwave_phase70_queue_bridge_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let existing_file = temp_dir.join("present.flac");
        let missing_file = temp_dir.join("missing.flac");
        fs::write(&existing_file, b"fLaC").unwrap();

        let mut db = LibraryDatabase::open_in_memory().unwrap();
        insert_test_track(&db, &existing_file.to_string_lossy(), "Present");
        insert_test_track(&db, &missing_file.to_string_lossy(), "Missing");

        let unindexed_queue = TrackQueue::new([temp_dir.join("unindexed.flac")]);
        assert!(matches!(
            db.save_queue_as_playlist("Should Rollback", &unindexed_queue),
            Err(LibraryError::PathNotFound { .. })
        ));
        assert!(db.list_playlists().unwrap().is_empty());

        let queue = TrackQueue::new([existing_file.clone(), missing_file.clone()]);
        let saved = db.save_queue_as_playlist("Saved Queue", &queue).unwrap();
        assert_eq!(saved.track_count, 2);

        let loaded = db.load_playlist_tracks_for_queue(saved.id).unwrap();
        assert_eq!(loaded.paths, vec![existing_file.clone()]);
        assert_eq!(loaded.missing_paths, vec![missing_file]);

        let rebuilt = loaded.into_track_queue().unwrap();
        assert_eq!(rebuilt.tracks(), &[existing_file]);

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
