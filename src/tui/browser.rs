//! Interactive music library browser state and database query integration.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::library::{
    AlbumRecord, ArtistRecord, FavoriteTrack, LibraryDatabase, LibraryError, PlaybackHistoryEntry,
    PlaylistRecord, PlaylistTrackRecord, TrackRecord,
};

use super::layout::NavSection;

/// Bounded cursor for navigable list views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListCursor {
    selected: usize,
}

impl ListCursor {
    /// Creates a cursor positioned at `index`.
    pub const fn at(index: usize) -> Self {
        Self { selected: index }
    }

    /// Returns the currently selected index (clamped to `0` when `len == 0`).
    pub const fn index(self, len: usize) -> usize {
        if len == 0 {
            0
        } else if self.selected >= len {
            len - 1
        } else {
            self.selected
        }
    }

    /// Clamps the stored cursor index after list contents change.
    pub fn clamp(&mut self, len: usize) {
        self.selected = self.index(len);
    }

    /// Moves selection directly to `index` (clamped to `len`).
    pub fn select(&mut self, index: usize, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = index.min(len - 1);
        }
    }

    /// Moves selection down by one item (clamped at the end).
    pub fn next(&mut self, len: usize) {
        if len > 0 {
            let current = self.index(len);
            if current + 1 < len {
                self.selected = current + 1;
            }
        }
    }

    /// Moves selection up by one item (clamped at `0`).
    pub fn previous(&mut self, len: usize) {
        if len > 0 {
            let current = self.index(len);
            self.selected = current.saturating_sub(1);
        }
    }

    /// Moves selection down by `step` items.
    pub fn page_down(&mut self, len: usize, step: usize) {
        if len > 0 {
            let current = self.index(len);
            self.selected = current.saturating_add(step).min(len - 1);
        }
    }

    /// Moves selection up by `step` items.
    pub fn page_up(&mut self, len: usize, step: usize) {
        if len > 0 {
            let current = self.index(len);
            self.selected = current.saturating_sub(step);
        }
    }

    /// Jumps to the first item.
    pub fn first(&mut self) {
        self.selected = 0;
    }

    /// Jumps to the last item.
    pub fn last(&mut self, len: usize) {
        self.selected = len.saturating_sub(1);
    }
}

/// Active sub-pane inside the split Playlists view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistFocusPane {
    /// Left pane listing saved playlists.
    #[default]
    Playlists,
    /// Right pane listing tracks inside the selected playlist.
    Tracks,
}

/// Holds library records and per-section selection state for the TUI browser.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryBrowser {
    /// Indexed tracks loaded from SQLite.
    pub tracks: Vec<TrackRecord>,
    /// Indexed albums loaded from SQLite.
    pub albums: Vec<AlbumRecord>,
    /// Indexed artists loaded from SQLite.
    pub artists: Vec<ArtistRecord>,
    /// Favorited tracks loaded from SQLite.
    pub favorites: Vec<FavoriteTrack>,
    /// Recently played history entries loaded from SQLite.
    pub recently_played: Vec<PlaybackHistoryEntry>,
    /// Persisted user playlists loaded from SQLite.
    pub playlists: Vec<PlaylistRecord>,
    /// Tracks belonging to the currently selected playlist.
    pub playlist_tracks: Vec<PlaylistTrackRecord>,
    /// Active pane inside [`NavSection::Playlists`].
    pub playlist_pane: PlaylistFocusPane,
    tracks_cursor: ListCursor,
    albums_cursor: ListCursor,
    artists_cursor: ListCursor,
    favorites_cursor: ListCursor,
    recent_cursor: ListCursor,
    playlists_cursor: ListCursor,
    playlist_tracks_cursor: ListCursor,
    album_track_counts: HashMap<i64, usize>,
    artist_track_counts: HashMap<i64, usize>,
}

impl LibraryBrowser {
    /// Queries tracks, albums, artists, favorites, recent history, and playlists from `db`.
    pub fn load_from_database(&mut self, db: &LibraryDatabase) -> Result<(), LibraryError> {
        self.tracks = db.list_tracks()?;
        self.albums = db.list_albums()?;
        self.artists = db.list_artists()?;
        self.favorites = db.list_favorites()?;
        self.recently_played = db.recently_played_unique_tracks(50)?;
        self.playlists = db.list_playlists()?;

        self.album_track_counts.clear();
        self.artist_track_counts.clear();
        for track in &self.tracks {
            if let Some(album_id) = track.album_id {
                *self.album_track_counts.entry(album_id).or_insert(0) += 1;
            }
            if let Some(artist_id) = track.artist_id {
                *self.artist_track_counts.entry(artist_id).or_insert(0) += 1;
            }
        }

        self.tracks_cursor.clamp(self.tracks.len());
        self.albums_cursor.clamp(self.albums.len());
        self.artists_cursor.clamp(self.artists.len());
        self.favorites_cursor.clamp(self.favorites.len());
        self.recent_cursor.clamp(self.recently_played.len());
        self.playlists_cursor.clamp(self.playlists.len());
        self.reload_selected_playlist_tracks(db)?;

        Ok(())
    }

    /// Refreshes [`Self::playlist_tracks`] for the currently selected playlist.
    pub fn reload_selected_playlist_tracks(
        &mut self,
        db: &LibraryDatabase,
    ) -> Result<(), LibraryError> {
        if let Some(playlist) = self.selected_playlist() {
            self.playlist_tracks = db.get_playlist_tracks(playlist.id)?;
        } else {
            self.playlist_tracks.clear();
        }
        self.playlist_tracks_cursor
            .clamp(self.playlist_tracks.len());
        Ok(())
    }

    /// Toggles focus between the playlist list and playlist tracks panes.
    pub fn switch_playlist_pane(&mut self) {
        self.playlist_pane = match self.playlist_pane {
            PlaylistFocusPane::Playlists => PlaylistFocusPane::Tracks,
            PlaylistFocusPane::Tracks => PlaylistFocusPane::Playlists,
        };
    }

    /// Returns the currently selected playlist, if any.
    pub fn selected_playlist(&self) -> Option<&PlaylistRecord> {
        if self.playlists.is_empty() {
            return None;
        }
        self.playlists
            .get(self.playlists_cursor.index(self.playlists.len()))
    }

    /// Returns the selected playlist index, if any.
    pub fn selected_playlist_index(&self) -> Option<usize> {
        if self.playlists.is_empty() {
            None
        } else {
            Some(self.playlists_cursor.index(self.playlists.len()))
        }
    }

    /// Returns the currently selected playlist track entry, if any.
    pub fn selected_playlist_track(&self) -> Option<&PlaylistTrackRecord> {
        if self.playlist_tracks.is_empty() {
            return None;
        }
        self.playlist_tracks.get(
            self.playlist_tracks_cursor
                .index(self.playlist_tracks.len()),
        )
    }

    /// Returns the selected track index inside the active playlist, if any.
    pub fn selected_playlist_track_index(&self) -> Option<usize> {
        if self.playlist_tracks.is_empty() {
            None
        } else {
            Some(
                self.playlist_tracks_cursor
                    .index(self.playlist_tracks.len()),
            )
        }
    }

    /// Returns the number of items in `section`.
    pub fn section_len(&self, section: NavSection) -> usize {
        match section {
            NavSection::Library => self.tracks.len(),
            NavSection::Albums => self.albums.len(),
            NavSection::Artists => self.artists.len(),
            NavSection::Favorites => self.favorites.len(),
            NavSection::RecentlyPlayed => self.recently_played.len(),
            NavSection::Playlists => match self.playlist_pane {
                PlaylistFocusPane::Playlists => self.playlists.len(),
                PlaylistFocusPane::Tracks => self.playlist_tracks.len(),
            },
            _ => 0,
        }
    }

    /// Returns the selected index for `section` (or `None` if the section is empty or non-list).
    pub fn selected_index(&self, section: NavSection) -> Option<usize> {
        let len = self.section_len(section);
        if len == 0 {
            return None;
        }
        let idx = match section {
            NavSection::Library => self.tracks_cursor.index(len),
            NavSection::Albums => self.albums_cursor.index(len),
            NavSection::Artists => self.artists_cursor.index(len),
            NavSection::Favorites => self.favorites_cursor.index(len),
            NavSection::RecentlyPlayed => self.recent_cursor.index(len),
            NavSection::Playlists => match self.playlist_pane {
                PlaylistFocusPane::Playlists => self.playlists_cursor.index(len),
                PlaylistFocusPane::Tracks => self.playlist_tracks_cursor.index(len),
            },
            _ => return None,
        };
        Some(idx)
    }

    /// Moves selection down in `section`.
    pub fn select_next(&mut self, section: NavSection) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.next(len);
        }
    }

    /// Moves selection up in `section`.
    pub fn select_previous(&mut self, section: NavSection) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.previous(len);
        }
    }

    /// Selects a specific row `index` in `section`.
    pub fn select_index(&mut self, section: NavSection, index: usize) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.select(index, len);
        }
    }

    /// Moves selection down by `step` items in `section`.
    pub fn page_down(&mut self, section: NavSection, step: usize) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.page_down(len, step);
        }
    }

    /// Moves selection up by `step` items in `section`.
    pub fn page_up(&mut self, section: NavSection, step: usize) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.page_up(len, step);
        }
    }

    /// Jumps to the first item in `section`.
    pub fn select_first(&mut self, section: NavSection) {
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.first();
        }
    }

    /// Jumps to the last item in `section`.
    pub fn select_last(&mut self, section: NavSection) {
        let len = self.section_len(section);
        if let Some(cursor) = self.cursor_mut(section) {
            cursor.last(len);
        }
    }

    /// Returns the currently selected track when viewing `Library`.
    pub fn selected_track(&self) -> Option<&TrackRecord> {
        self.selected_index(NavSection::Library)
            .and_then(|i| self.tracks.get(i))
    }

    /// Returns the currently selected album when viewing `Albums`.
    pub fn selected_album(&self) -> Option<&AlbumRecord> {
        self.selected_index(NavSection::Albums)
            .and_then(|i| self.albums.get(i))
    }

    /// Returns the currently selected artist when viewing `Artists`.
    pub fn selected_artist(&self) -> Option<&ArtistRecord> {
        self.selected_index(NavSection::Artists)
            .and_then(|i| self.artists.get(i))
    }

    /// Counts how many indexed tracks belong to `album_id` in O(1) after DB load.
    pub fn track_count_for_album(&self, album_id: i64) -> usize {
        if !self.album_track_counts.is_empty() {
            return self.album_track_counts.get(&album_id).copied().unwrap_or(0);
        }
        self.tracks
            .iter()
            .filter(|t| t.album_id == Some(album_id))
            .count()
    }

    /// Counts how many indexed tracks belong to `artist_id` in O(1) after DB load.
    pub fn track_count_for_artist(&self, artist_id: i64) -> usize {
        if !self.artist_track_counts.is_empty() {
            return self
                .artist_track_counts
                .get(&artist_id)
                .copied()
                .unwrap_or(0);
        }
        self.tracks
            .iter()
            .filter(|t| t.artist_id == Some(artist_id))
            .count()
    }

    /// Returns the track path selected in `section`, if that section lists
    /// individual tracks.
    pub fn selected_track_path(&self, section: NavSection) -> Option<PathBuf> {
        let index = self.selected_index(section)?;
        let path = match section {
            NavSection::Library => self.tracks.get(index).map(|t| &t.source_path),
            NavSection::Favorites => self.favorites.get(index).map(|f| &f.track.source_path),
            NavSection::RecentlyPlayed => self
                .recently_played
                .get(index)
                .map(|entry| &entry.track.source_path),
            NavSection::Playlists if self.playlist_pane == PlaylistFocusPane::Tracks => self
                .playlist_tracks
                .get(index)
                .map(|entry| &entry.track.source_path),
            _ => None,
        }?;
        Some(PathBuf::from(path))
    }

    /// Returns the SQLite track ID selected in `section`, if any.
    pub fn selected_track_id(&self, section: NavSection) -> Option<i64> {
        let index = self.selected_index(section)?;
        match section {
            NavSection::Library => self.tracks.get(index).map(|t| t.id),
            NavSection::Favorites => self.favorites.get(index).map(|f| f.track.id),
            NavSection::RecentlyPlayed => self.recently_played.get(index).map(|e| e.track.id),
            NavSection::Playlists if self.playlist_pane == PlaylistFocusPane::Tracks => {
                self.playlist_tracks.get(index).map(|pt| pt.track.id)
            }
            _ => None,
        }
    }

    fn cursor_mut(&mut self, section: NavSection) -> Option<&mut ListCursor> {
        match section {
            NavSection::Library => Some(&mut self.tracks_cursor),
            NavSection::Albums => Some(&mut self.albums_cursor),
            NavSection::Artists => Some(&mut self.artists_cursor),
            NavSection::Favorites => Some(&mut self.favorites_cursor),
            NavSection::RecentlyPlayed => Some(&mut self.recent_cursor),
            NavSection::Playlists => match self.playlist_pane {
                PlaylistFocusPane::Playlists => Some(&mut self.playlists_cursor),
                PlaylistFocusPane::Tracks => Some(&mut self.playlist_tracks_cursor),
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::library::NewTrackRecord;

    use super::*;

    fn seed_db() -> LibraryDatabase {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let a1 = db.upsert_artist("Miles Davis").unwrap();
        let a2 = db.upsert_artist("Daft Punk").unwrap();
        let alb1 = db
            .upsert_album("Kind of Blue", Some(a1.id), Some(1959), None)
            .unwrap();
        let alb2 = db
            .upsert_album("Discovery", Some(a2.id), Some(2001), None)
            .unwrap();

        let t1 = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/so_what.flac".to_string(),
                title: Some("So What".to_string()),
                artist: Some("Miles Davis".to_string()),
                album: Some("Kind of Blue".to_string()),
                album_artist: None,
                artist_id: Some(a1.id),
                album_id: Some(alb1.id),
                genre: Some("Jazz".to_string()),
                duration_ms: Some(562_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(96_000),
                bit_depth: Some(24),
                channels: Some(2),
                file_size: 100_000,
                track_number: Some(1),
                disc_number: Some(1),
                last_modified: Some(100),
                ..Default::default()
            })
            .unwrap();

        let _t2 = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/one_more_time.flac".to_string(),
                title: Some("One More Time".to_string()),
                artist: Some("Daft Punk".to_string()),
                album: Some("Discovery".to_string()),
                album_artist: None,
                artist_id: Some(a2.id),
                album_id: Some(alb2.id),
                genre: Some("Electronic".to_string()),
                duration_ms: Some(320_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 40_000,
                track_number: Some(1),
                disc_number: Some(1),
                last_modified: Some(101),
                ..Default::default()
            })
            .unwrap();

        db.add_favorite(t1.id).unwrap();
        db.record_playback_at(t1.id, 1_000, Duration::from_secs(120))
            .unwrap();
        db
    }

    #[test]
    fn loads_library_queries_and_navigates_cursors() {
        let db = seed_db();
        let mut browser = LibraryBrowser::default();
        browser.load_from_database(&db).unwrap();

        assert_eq!(browser.section_len(NavSection::Library), 2);
        assert_eq!(browser.section_len(NavSection::Albums), 2);
        assert_eq!(browser.section_len(NavSection::Artists), 2);
        assert_eq!(browser.section_len(NavSection::Favorites), 1);
        assert_eq!(browser.section_len(NavSection::RecentlyPlayed), 1);

        assert_eq!(
            browser.selected_track().and_then(|t| t.title.as_deref()),
            Some("One More Time")
        );
        browser.select_next(NavSection::Library);
        assert_eq!(
            browser.selected_track().and_then(|t| t.title.as_deref()),
            Some("So What")
        );
        browser.select_previous(NavSection::Library);
        assert_eq!(
            browser.selected_track().and_then(|t| t.title.as_deref()),
            Some("One More Time")
        );

        browser.select_last(NavSection::Albums);
        assert_eq!(browser.selected_index(NavSection::Albums), Some(1));
        browser.select_first(NavSection::Albums);
        assert_eq!(browser.selected_index(NavSection::Albums), Some(0));
    }

    #[test]
    fn resolves_selected_track_paths_only_for_track_backed_sections() {
        let db = seed_db();
        let mut browser = LibraryBrowser::default();
        browser.load_from_database(&db).unwrap();

        // Library resolves the selected track's file path.
        assert_eq!(
            browser.selected_track_path(NavSection::Library),
            Some(PathBuf::from("/music/one_more_time.flac"))
        );
        browser.select_next(NavSection::Library);
        assert_eq!(
            browser.selected_track_path(NavSection::Library),
            Some(PathBuf::from("/music/so_what.flac"))
        );

        // Favorites and Recently Played resolve through their track records.
        assert_eq!(
            browser.selected_track_path(NavSection::Favorites),
            Some(PathBuf::from("/music/so_what.flac"))
        );
        assert!(
            browser
                .selected_track_path(NavSection::RecentlyPlayed)
                .is_some()
        );

        // Album and artist rows are not individual tracks.
        assert_eq!(browser.selected_track_path(NavSection::Albums), None);
        assert_eq!(browser.selected_track_path(NavSection::Artists), None);
        assert_eq!(browser.selected_track_path(NavSection::Queue), None);

        // Empty sections never yield a path.
        let empty = LibraryBrowser::default();
        assert_eq!(empty.selected_track_path(NavSection::Library), None);
        assert_eq!(empty.selected_track_path(NavSection::Favorites), None);
    }
}
