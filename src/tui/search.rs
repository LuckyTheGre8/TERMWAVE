//! Interactive library search state, result flattening, and navigation.

use std::path::Path;

use crate::library::{
    AlbumRecord, ArtistRecord, LibraryDatabase, LibraryError, SearchOptions, SearchResults,
    TrackRecord,
};

use super::browser::{LibraryBrowser, ListCursor};

/// A single navigable item in the interactive search results list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchResultItem {
    /// Matching track record.
    Track(Box<TrackRecord>),
    /// Matching artist record.
    Artist(ArtistRecord),
    /// Matching album record.
    Album(AlbumRecord),
}

impl SearchResultItem {
    /// Returns the category badge displayed next to the result.
    pub const fn category_label(&self) -> &'static str {
        match self {
            Self::Track(_) => "Track",
            Self::Artist(_) => "Artist",
            Self::Album(_) => "Album",
        }
    }

    /// Returns the underlying [`TrackRecord`] if this item is a track.
    pub fn as_track(&self) -> Option<&TrackRecord> {
        match self {
            Self::Track(track) => Some(track),
            Self::Artist(_) | Self::Album(_) => None,
        }
    }

    /// Formats a primary display label for the item.
    pub fn display_title(&self) -> String {
        match self {
            Self::Track(t) => t
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    Path::new(&t.source_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| t.source_path.clone())
                }),
            Self::Artist(a) => a.name.clone(),
            Self::Album(al) => al.name.clone(),
        }
    }
}

/// Interactive search query, flattened results, and selection cursor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchViewState {
    /// Current search query string.
    pub query: String,
    /// Structured results returned from the library search.
    pub results: SearchResults,
    /// Flattened navigable result items (`Track` -> `Artist` -> `Album`).
    pub items: Vec<SearchResultItem>,
    cursor: ListCursor,
}

impl SearchViewState {
    /// Appends a character to the search query.
    pub fn push_char(&mut self, ch: char) {
        self.query.push(ch);
    }

    /// Removes the last character from the search query, returning `true` if changed.
    pub fn pop_char(&mut self) -> bool {
        self.query.pop().is_some()
    }

    /// Clears the search query and all results.
    pub fn clear(&mut self) {
        self.query.clear();
        self.results = SearchResults::default();
        self.items.clear();
        self.cursor.first();
    }

    /// Executes an indexed search against `db` using `self.query`.
    pub fn execute_database_search(&mut self, db: &LibraryDatabase) -> Result<(), LibraryError> {
        let results = db.search_library(&self.query, SearchOptions::default())?;
        self.apply_results(results);
        Ok(())
    }

    /// Filters already-loaded [`LibraryBrowser`] records when no live database
    /// connection is attached.
    pub fn execute_in_memory_search(&mut self, browser: &LibraryBrowser) {
        let needle = self.query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            self.apply_results(SearchResults::default());
            return;
        }

        let tracks = browser
            .tracks
            .iter()
            .filter(|t| {
                contains_ci(t.title.as_deref(), &needle)
                    || contains_ci(t.artist.as_deref(), &needle)
                    || contains_ci(t.album.as_deref(), &needle)
                    || contains_ci(t.genre.as_deref(), &needle)
            })
            .cloned()
            .collect();

        let artists = browser
            .artists
            .iter()
            .filter(|a| a.name.to_ascii_lowercase().contains(&needle))
            .cloned()
            .collect();

        let albums = browser
            .albums
            .iter()
            .filter(|al| al.name.to_ascii_lowercase().contains(&needle))
            .cloned()
            .collect();

        self.apply_results(SearchResults {
            tracks,
            artists,
            albums,
        });
    }

    fn apply_results(&mut self, results: SearchResults) {
        let mut items = Vec::with_capacity(results.total_count());
        for track in &results.tracks {
            items.push(SearchResultItem::Track(Box::new(track.clone())));
        }
        for artist in &results.artists {
            items.push(SearchResultItem::Artist(artist.clone()));
        }
        for album in &results.albums {
            items.push(SearchResultItem::Album(album.clone()));
        }
        self.results = results;
        self.items = items;
        self.cursor.clamp(self.items.len());
    }

    /// Returns the total number of flattened search results.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns `true` if there are no search results.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the currently selected result index, if any.
    pub fn selected_index(&self) -> Option<usize> {
        if self.items.is_empty() {
            None
        } else {
            Some(self.cursor.index(self.items.len()))
        }
    }

    /// Returns the currently selected search result item, if any.
    pub fn selected_item(&self) -> Option<&SearchResultItem> {
        self.selected_index().and_then(|i| self.items.get(i))
    }

    /// Returns the selected track if the currently highlighted result is a track.
    pub fn selected_track(&self) -> Option<&TrackRecord> {
        self.selected_item().and_then(SearchResultItem::as_track)
    }

    /// Moves selection down by one result.
    pub fn select_next(&mut self) {
        self.cursor.next(self.items.len());
    }

    /// Moves selection up by one result.
    pub fn select_previous(&mut self) {
        self.cursor.previous(self.items.len());
    }

    /// Moves selection down by `step` results.
    pub fn page_down(&mut self, step: usize) {
        self.cursor.page_down(self.items.len(), step);
    }

    /// Moves selection up by `step` results.
    pub fn page_up(&mut self, step: usize) {
        self.cursor.page_up(self.items.len(), step);
    }

    /// Jumps to the first search result.
    pub fn select_first(&mut self) {
        self.cursor.first();
    }

    /// Jumps to the last search result.
    pub fn select_last(&mut self) {
        self.cursor.last(self.items.len());
    }

    /// Selects a specific search result index.
    pub fn select_index(&mut self, index: usize) {
        self.cursor.select(index, self.items.len());
    }
}

fn contains_ci(haystack: Option<&str>, needle_lower: &str) -> bool {
    haystack.is_some_and(|s| s.to_ascii_lowercase().contains(needle_lower))
}

#[cfg(test)]
mod tests {
    use crate::library::NewTrackRecord;

    use super::*;

    fn seed_search_db() -> LibraryDatabase {
        let db = LibraryDatabase::open_in_memory().unwrap();
        let mj = db.upsert_artist("Michael Jackson").unwrap();
        let thriller = db
            .upsert_album("Thriller", Some(mj.id), Some(1982), None)
            .unwrap();
        db.upsert_track(&NewTrackRecord {
            source_path: "/music/billie_jean.flac".to_string(),
            title: Some("Billie Jean".to_string()),
            artist: Some("Michael Jackson".to_string()),
            album: Some("Thriller".to_string()),
            album_artist: None,
            artist_id: Some(mj.id),
            album_id: Some(thriller.id),
            genre: Some("Pop".to_string()),
            duration_ms: Some(294_000),
            codec: "FLAC".to_string(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            file_size: 35_000_000,
            track_number: Some(6),
            disc_number: Some(1),
            last_modified: Some(100),
            ..Default::default()
        })
        .unwrap();
        db
    }

    #[test]
    fn executes_database_search_and_navigates_results() {
        let db = seed_search_db();
        let mut search = SearchViewState::default();
        search.push_char('j');
        search.push_char('a');
        search.push_char('c');
        search.push_char('k');
        search.execute_database_search(&db).unwrap();

        // Matches 1 track + 1 artist + 1 album ("Thriller" via artist join)
        assert_eq!(search.len(), 3);
        assert_eq!(search.selected_index(), Some(0));
        assert!(search.selected_track().is_some());

        search.select_next();
        assert_eq!(search.selected_index(), Some(1));
        assert_eq!(search.selected_item().unwrap().category_label(), "Artist");

        search.select_last();
        assert_eq!(search.selected_index(), Some(2));
        assert_eq!(search.selected_item().unwrap().category_label(), "Album");

        search.clear();
        assert!(search.is_empty());
        assert_eq!(search.selected_index(), None);
    }
}
