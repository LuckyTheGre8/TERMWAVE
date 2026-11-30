//! Playback queue, track navigation, and playback history tracking.
//!
//! Manages ordered track lists, next/previous track resolution,
//! bounded visited history, and queue boundary validation.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use super::AudioError;

/// Maximum number of entries retained in navigation and playback history.
const MAX_HISTORY_ENTRIES: usize = 1024;

/// Ordered track queue with bounded navigation and playback history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackQueue {
    tracks: Vec<PathBuf>,
    current_index: Option<usize>,
    back_stack: VecDeque<usize>,
    played_history: VecDeque<usize>,
}

impl TrackQueue {
    /// Creates a new queue from an ordered collection of local track paths.
    ///
    /// Starts at index `0` if non-empty and records the initial track in playback history.
    pub fn new(tracks: impl IntoIterator<Item = PathBuf>) -> Self {
        let tracks: Vec<PathBuf> = tracks.into_iter().collect();
        let mut played_history = VecDeque::new();
        let current_index = if tracks.is_empty() {
            None
        } else {
            played_history.push_back(0);
            Some(0)
        };

        Self {
            tracks,
            current_index,
            back_stack: VecDeque::new(),
            played_history,
        }
    }

    /// Creates a new queue starting at `start_index`.
    ///
    /// Returns [`AudioError::InvalidState`] if the queue is empty or `start_index`
    /// is out of bounds.
    pub fn with_start_index(
        tracks: impl IntoIterator<Item = PathBuf>,
        start_index: usize,
    ) -> Result<Self, AudioError> {
        let tracks: Vec<PathBuf> = tracks.into_iter().collect();
        if tracks.is_empty() {
            return Err(AudioError::InvalidState(
                "cannot initialize playback queue with no tracks".to_string(),
            ));
        }
        if start_index >= tracks.len() {
            return Err(AudioError::InvalidState(format!(
                "starting track index {start_index} is out of bounds (queue length: {})",
                tracks.len()
            )));
        }

        let mut played_history = VecDeque::new();
        played_history.push_back(start_index);

        Ok(Self {
            tracks,
            current_index: Some(start_index),
            back_stack: VecDeque::new(),
            played_history,
        })
    }

    /// Returns the total number of tracks in the queue.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Returns `true` if the queue contains no tracks.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Returns all tracks in queue order.
    pub fn tracks(&self) -> &[PathBuf] {
        &self.tracks
    }

    /// Returns the 0-based index of the active track, if any.
    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    /// Returns the path of the active track, if any.
    pub fn current_track(&self) -> Option<&Path> {
        self.current_index
            .and_then(|idx| self.tracks.get(idx))
            .map(PathBuf::as_path)
    }

    /// Returns `true` if there is a track after the active track.
    pub fn has_next(&self) -> bool {
        self.current_index
            .is_some_and(|idx| idx + 1 < self.tracks.len())
    }

    /// Returns `true` if navigating to a previous track is possible.
    pub fn has_previous(&self) -> bool {
        !self.back_stack.is_empty() || self.current_index.is_some_and(|idx| idx > 0)
    }

    /// Returns the path of the next upcoming track without advancing the queue cursor.
    pub fn peek_next(&self) -> Option<&Path> {
        self.current_index
            .and_then(|idx| idx.checked_add(1))
            .and_then(|idx| self.tracks.get(idx))
            .map(PathBuf::as_path)
    }

    /// Returns the 0-based index of the next upcoming track, if any.
    pub fn peek_next_index(&self) -> Option<usize> {
        self.current_index
            .and_then(|idx| idx.checked_add(1))
            .filter(|&idx| idx < self.tracks.len())
    }

    /// Returns the path of the previous track in history without modifying the queue cursor.
    pub fn peek_previous(&self) -> Option<&Path> {
        if let Some(&prev) = self.back_stack.back() {
            self.tracks.get(prev).map(PathBuf::as_path)
        } else {
            self.current_index
                .and_then(|idx| idx.checked_sub(1))
                .and_then(|idx| self.tracks.get(idx))
                .map(PathBuf::as_path)
        }
    }

    /// Returns the remaining upcoming tracks after the active track.
    pub fn remaining_tracks(&self) -> &[PathBuf] {
        match self.current_index {
            Some(idx) if idx + 1 < self.tracks.len() => &self.tracks[idx + 1..],
            _ => &[],
        }
    }

    /// Returns `true` if indices `a` and `b` represent consecutive positions in the queue.
    pub fn is_consecutive(&self, a: usize, b: usize) -> bool {
        a.checked_add(1) == Some(b) && b < self.tracks.len()
    }

    /// Advances to the next track in the queue and records the current track
    /// in playback history.
    ///
    /// Returns [`AudioError::InvalidState`] if the queue is empty or already
    /// at the last track.
    pub fn advance_next(&mut self) -> Result<&Path, AudioError> {
        let Some(current) = self.current_index else {
            return Err(AudioError::InvalidState(
                "cannot advance to next track: queue is empty".to_string(),
            ));
        };

        let next = current + 1;
        if next >= self.tracks.len() {
            return Err(AudioError::InvalidState(format!(
                "already at the last track ({}/{})",
                current + 1,
                self.tracks.len()
            )));
        }

        push_bounded(&mut self.back_stack, current);
        push_bounded(&mut self.played_history, next);
        self.current_index = Some(next);
        Ok(self.tracks[next].as_path())
    }

    /// Moves back to the previous track using visited playback history (or the
    /// preceding queue position if started past index `0`).
    ///
    /// Returns [`AudioError::InvalidState`] if the queue is empty or already at
    /// the start boundary with no previous history.
    pub fn step_previous(&mut self) -> Result<&Path, AudioError> {
        let Some(current) = self.current_index else {
            return Err(AudioError::InvalidState(
                "cannot move to previous track: queue is empty".to_string(),
            ));
        };

        let prev = if let Some(from_history) = self.back_stack.pop_back() {
            from_history
        } else if let Some(preceding) = current.checked_sub(1) {
            preceding
        } else {
            return Err(AudioError::InvalidState(
                "already at the first track (no previous track in history)".to_string(),
            ));
        };

        push_bounded(&mut self.played_history, prev);
        self.current_index = Some(prev);
        Ok(self.tracks[prev].as_path())
    }

    /// Returns the indices currently held on the back-navigation stack.
    pub fn back_indices(&self) -> Vec<usize> {
        self.back_stack.iter().copied().collect()
    }

    /// Returns the paths currently held on the back-navigation stack.
    pub fn back_history(&self) -> Vec<PathBuf> {
        self.back_stack
            .iter()
            .filter_map(|&idx| self.tracks.get(idx).cloned())
            .collect()
    }

    /// Returns the chronological indices of tracks entered during this session.
    pub fn played_indices(&self) -> Vec<usize> {
        self.played_history.iter().copied().collect()
    }

    /// Returns the chronological paths of tracks entered during this session.
    pub fn played_history(&self) -> Vec<PathBuf> {
        self.played_history
            .iter()
            .filter_map(|&idx| self.tracks.get(idx).cloned())
            .collect()
    }

    /// Returns `true` if `path` is already present in the queue.
    pub fn contains(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        self.tracks.iter().any(|track| track == path)
    }

    /// Appends `path` to the end of the queue and returns its 0-based index.
    ///
    /// If the queue was empty, the appended track also becomes the active track.
    pub fn push_back(&mut self, path: impl Into<PathBuf>) -> usize {
        self.tracks.push(path.into());
        let index = self.tracks.len() - 1;

        if self.current_index.is_none() {
            self.current_index = Some(index);
            push_bounded(&mut self.played_history, index);
        }

        index
    }

    /// Inserts `path` at `index`, shifting later tracks down, and returns the
    /// position it was inserted at.
    ///
    /// `index` is clamped to the queue length, so inserting at or past the end
    /// appends. Inserting at or before the active track shifts the active index
    /// so the currently playing track is preserved.
    pub fn insert(&mut self, index: usize, path: impl Into<PathBuf>) -> usize {
        let index = index.min(self.tracks.len());
        self.tracks.insert(index, path.into());

        if let Some(current) = self.current_index.as_mut()
            && index <= *current
        {
            *current += 1;
        }
        shift_indices_from(&mut self.back_stack, index);
        shift_indices_from(&mut self.played_history, index);

        index
    }

    /// Removes and returns the track at `index`, or `None` if out of bounds.
    ///
    /// Removing a track before the active track shifts the active index down.
    /// Removing the active track keeps the index in place, so the following
    /// track (or the new last track) becomes active.
    pub fn remove(&mut self, index: usize) -> Option<PathBuf> {
        if index >= self.tracks.len() {
            return None;
        }

        let removed = self.tracks.remove(index);

        remove_index(&mut self.back_stack, index);
        remove_index(&mut self.played_history, index);

        if let Some(current) = self.current_index {
            if index < current {
                self.current_index = Some(current - 1);
            } else if index == current {
                self.current_index = if self.tracks.is_empty() {
                    None
                } else {
                    Some(index.min(self.tracks.len() - 1))
                };
            }
        }

        Some(removed)
    }

    /// Moves the track at `from` to position `to`, preserving the active track.
    ///
    /// Returns [`AudioError::InvalidState`] if either index is out of bounds.
    pub fn move_track(&mut self, from: usize, to: usize) -> Result<(), AudioError> {
        if from >= self.tracks.len() || to >= self.tracks.len() {
            return Err(AudioError::InvalidState(format!(
                "cannot reorder queue positions {from} -> {to} (queue length: {})",
                self.tracks.len()
            )));
        }
        if from == to {
            return Ok(());
        }

        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);

        let remap = |index: usize| remap_index(index, from, to);
        if let Some(current) = self.current_index {
            self.current_index = Some(remap(current));
        }
        for index in self.back_stack.iter_mut() {
            *index = remap(*index);
        }
        for index in self.played_history.iter_mut() {
            *index = remap(*index);
        }

        Ok(())
    }

    /// Removes every track, clearing the cursor and navigation histories.
    pub fn clear(&mut self) {
        self.tracks.clear();
        self.current_index = None;
        self.back_stack.clear();
        self.played_history.clear();
    }

    /// Points the active track at `index`, recording the previous track in the
    /// back-navigation stack.
    ///
    /// Returns [`AudioError::InvalidState`] if the queue is empty or `index` is
    /// out of bounds.
    pub fn set_current_index(&mut self, index: usize) -> Result<(), AudioError> {
        if index >= self.tracks.len() {
            return Err(AudioError::InvalidState(format!(
                "queue position {index} is out of bounds (queue length: {})",
                self.tracks.len()
            )));
        }

        if let Some(previous) = self.current_index
            && previous != index
        {
            push_bounded(&mut self.back_stack, previous);
        }
        self.current_index = Some(index);
        push_bounded(&mut self.played_history, index);

        Ok(())
    }
}

/// Shifts every stored index at or after `from` up by one position.
fn shift_indices_from(deque: &mut VecDeque<usize>, from: usize) {
    for index in deque.iter_mut() {
        if *index >= from {
            *index += 1;
        }
    }
}

/// Drops `removed` from a history deque and shifts later indices down.
fn remove_index(deque: &mut VecDeque<usize>, removed: usize) {
    deque.retain(|&index| index != removed);
    for index in deque.iter_mut() {
        if *index > removed {
            *index -= 1;
        }
    }
}

/// Maps a pre-reorder index onto its post-reorder position.
fn remap_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < to && index > from && index <= to {
        index - 1
    } else if to < from && index >= to && index < from {
        index + 1
    } else {
        index
    }
}

fn push_bounded(deque: &mut VecDeque<usize>, index: usize) {
    if deque.len() >= MAX_HISTORY_ENTRIES {
        deque.pop_front();
    }
    deque.push_back(index);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tracks() -> Vec<PathBuf> {
        vec![
            PathBuf::from("track1.flac"),
            PathBuf::from("track2.flac"),
            PathBuf::from("track3.flac"),
        ]
    }

    #[test]
    fn empty_queue_enforces_boundaries() {
        let mut queue = TrackQueue::new(Vec::new());
        assert!(queue.is_empty());
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.current_index(), None);
        assert_eq!(queue.current_track(), None);
        assert!(!queue.has_next());
        assert!(!queue.has_previous());
        assert!(matches!(
            queue.advance_next(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            queue.step_previous(),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn navigates_next_previous_and_respects_boundaries() {
        let mut queue = TrackQueue::new(sample_tracks());
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.current_track(), Some(Path::new("track1.flac")));
        assert!(!queue.has_previous());
        assert!(queue.has_next());

        // Cannot go before track 0
        assert!(matches!(
            queue.step_previous(),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(queue.current_index(), Some(0));

        // 0 -> 1 -> 2
        assert_eq!(queue.advance_next().unwrap(), Path::new("track2.flac"));
        assert!(queue.has_previous());
        assert!(queue.has_next());

        assert_eq!(queue.advance_next().unwrap(), Path::new("track3.flac"));
        assert!(queue.has_previous());
        assert!(!queue.has_next());

        // Cannot go past track 2
        assert!(matches!(
            queue.advance_next(),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(queue.current_index(), Some(2));
        assert_eq!(queue.back_indices(), vec![0, 1]);

        // 2 -> 1 -> 0
        assert_eq!(queue.step_previous().unwrap(), Path::new("track2.flac"));
        assert_eq!(queue.back_indices(), vec![0]);

        assert_eq!(queue.step_previous().unwrap(), Path::new("track1.flac"));
        assert!(queue.back_indices().is_empty());
        assert!(!queue.has_previous());

        // Start boundary reached again
        assert!(matches!(
            queue.step_previous(),
            Err(AudioError::InvalidState(_))
        ));

        assert_eq!(queue.played_indices(), vec![0, 1, 2, 1, 0]);
        assert_eq!(
            queue.played_history(),
            vec![
                PathBuf::from("track1.flac"),
                PathBuf::from("track2.flac"),
                PathBuf::from("track3.flac"),
                PathBuf::from("track2.flac"),
                PathBuf::from("track1.flac"),
            ]
        );
    }

    #[test]
    fn with_start_index_supports_preceding_fallback_and_validates_bounds() {
        assert!(matches!(
            TrackQueue::with_start_index(Vec::new(), 0),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            TrackQueue::with_start_index(sample_tracks(), 3),
            Err(AudioError::InvalidState(_))
        ));

        let mut queue = TrackQueue::with_start_index(sample_tracks(), 2).unwrap();
        assert_eq!(queue.current_index(), Some(2));
        assert!(queue.has_previous());
        assert!(!queue.has_next());

        assert_eq!(queue.step_previous().unwrap(), Path::new("track2.flac"));
        assert_eq!(queue.step_previous().unwrap(), Path::new("track1.flac"));
        assert!(matches!(
            queue.step_previous(),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn inspects_consecutive_lookahead_and_remaining_tracks() {
        let mut queue = TrackQueue::new(sample_tracks());
        assert_eq!(queue.peek_next(), Some(Path::new("track2.flac")));
        assert_eq!(queue.peek_next_index(), Some(1));
        assert_eq!(queue.peek_previous(), None);
        assert_eq!(
            queue.remaining_tracks(),
            &[PathBuf::from("track2.flac"), PathBuf::from("track3.flac")]
        );
        assert!(queue.is_consecutive(0, 1));
        assert!(queue.is_consecutive(1, 2));
        assert!(!queue.is_consecutive(0, 2));
        assert!(!queue.is_consecutive(2, 3));

        queue.advance_next().unwrap();
        assert_eq!(queue.peek_next(), Some(Path::new("track3.flac")));
        assert_eq!(queue.peek_next_index(), Some(2));
        assert_eq!(queue.peek_previous(), Some(Path::new("track1.flac")));
        assert_eq!(queue.remaining_tracks(), &[PathBuf::from("track3.flac")]);

        queue.advance_next().unwrap();
        assert_eq!(queue.peek_next(), None);
        assert_eq!(queue.peek_next_index(), None);
        assert_eq!(queue.peek_previous(), Some(Path::new("track2.flac")));
        assert!(queue.remaining_tracks().is_empty());
    }

    #[test]
    fn appends_and_inserts_tracks_while_preserving_the_active_track() {
        let mut queue = TrackQueue::new(Vec::new());
        assert_eq!(queue.push_back(PathBuf::from("a.flac")), 0);
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.push_back(PathBuf::from("b.flac")), 1);
        assert_eq!(queue.current_index(), Some(0));
        assert!(queue.contains("a.flac"));
        assert!(!queue.contains("missing.flac"));

        // Inserting before the active track shifts the cursor so "a" stays active.
        assert_eq!(queue.insert(0, PathBuf::from("intro.flac")), 0);
        assert_eq!(
            queue.tracks(),
            [
                PathBuf::from("intro.flac"),
                PathBuf::from("a.flac"),
                PathBuf::from("b.flac")
            ]
        );
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current_track(), Some(Path::new("a.flac")));

        // Inserting past the end clamps and appends.
        assert_eq!(queue.insert(99, PathBuf::from("outro.flac")), 3);
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.current_index(), Some(1));
    }

    #[test]
    fn removes_tracks_and_adjusts_active_index_and_history() {
        let mut queue = TrackQueue::new(sample_tracks());
        queue.advance_next().unwrap();
        queue.advance_next().unwrap();
        assert_eq!(queue.current_index(), Some(2));

        // Removing a track before the active one shifts the cursor down.
        assert_eq!(queue.remove(0), Some(PathBuf::from("track1.flac")));
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current_track(), Some(Path::new("track3.flac")));
        assert_eq!(
            queue.tracks(),
            [PathBuf::from("track2.flac"), PathBuf::from("track3.flac")]
        );

        // Out-of-bounds removal is a no-op.
        assert_eq!(queue.remove(9), None);
        assert_eq!(queue.len(), 2);

        // Removing the active track keeps the index and activates the follower.
        assert_eq!(queue.remove(1), Some(PathBuf::from("track3.flac")));
        assert_eq!(queue.current_index(), Some(0));
        assert_eq!(queue.current_track(), Some(Path::new("track2.flac")));

        // Removing the final track empties the cursor.
        assert_eq!(queue.remove(0), Some(PathBuf::from("track2.flac")));
        assert!(queue.is_empty());
        assert_eq!(queue.current_index(), None);
        assert_eq!(queue.current_track(), None);
        assert_eq!(queue.back_indices(), Vec::<usize>::new());
    }

    #[test]
    fn reorders_tracks_and_keeps_active_track_and_history_consistent() {
        let mut queue = TrackQueue::new(sample_tracks());
        assert_eq!(queue.current_index(), Some(0));

        // Move the active track to the end: cursor follows it.
        queue.move_track(0, 2).unwrap();
        assert_eq!(
            queue.tracks(),
            [
                PathBuf::from("track2.flac"),
                PathBuf::from("track3.flac"),
                PathBuf::from("track1.flac")
            ]
        );
        assert_eq!(queue.current_index(), Some(2));
        assert_eq!(queue.current_track(), Some(Path::new("track1.flac")));

        // Move a different track in front of the active one: cursor shifts up.
        queue.move_track(0, 2).unwrap();
        assert_eq!(
            queue.tracks(),
            [
                PathBuf::from("track3.flac"),
                PathBuf::from("track1.flac"),
                PathBuf::from("track2.flac")
            ]
        );
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current_track(), Some(Path::new("track1.flac")));

        // No-op moves and out-of-bounds moves.
        queue.move_track(1, 1).unwrap();
        assert!(matches!(
            queue.move_track(0, 7),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(queue.current_track(), Some(Path::new("track1.flac")));
    }

    #[test]
    fn clears_queue_and_jumps_to_explicit_positions() {
        let mut queue = TrackQueue::new(sample_tracks());

        queue.set_current_index(2).unwrap();
        assert_eq!(queue.current_index(), Some(2));
        assert_eq!(queue.back_indices(), vec![0]);
        assert!(matches!(
            queue.set_current_index(5),
            Err(AudioError::InvalidState(_))
        ));

        // Jumping back records the track we left.
        queue.set_current_index(1).unwrap();
        assert_eq!(queue.back_indices(), vec![0, 2]);
        assert_eq!(queue.current_track(), Some(Path::new("track2.flac")));

        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.current_index(), None);
        assert!(queue.remaining_tracks().is_empty());
        assert!(matches!(
            queue.set_current_index(0),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn queue_mutations_keep_remaining_tracks_aligned_with_the_cursor() {
        let mut queue = TrackQueue::new([
            PathBuf::from("a.flac"),
            PathBuf::from("b.flac"),
            PathBuf::from("c.flac"),
            PathBuf::from("d.flac"),
        ]);
        queue.advance_next().unwrap();
        assert_eq!(queue.current_track(), Some(Path::new("b.flac")));
        assert_eq!(
            queue.remaining_tracks(),
            &[PathBuf::from("c.flac"), PathBuf::from("d.flac")]
        );

        // Reordering upcoming tracks keeps the active track and lookahead coherent.
        queue.move_track(3, 2).unwrap();
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current_track(), Some(Path::new("b.flac")));
        assert_eq!(
            queue.remaining_tracks(),
            &[PathBuf::from("d.flac"), PathBuf::from("c.flac")]
        );
        assert_eq!(queue.peek_next(), Some(Path::new("d.flac")));

        // Dropping an upcoming track updates the lookahead immediately.
        assert_eq!(queue.remove(2), Some(PathBuf::from("d.flac")));
        assert_eq!(queue.remaining_tracks(), &[PathBuf::from("c.flac")]);
        assert_eq!(queue.current_track(), Some(Path::new("b.flac")));
    }

    #[test]
    fn history_survives_inserts_removals_and_cross_cursor_reordering() {
        let mut queue = TrackQueue::new([
            PathBuf::from("a.flac"),
            PathBuf::from("b.flac"),
            PathBuf::from("c.flac"),
            PathBuf::from("d.flac"),
        ]);
        assert_eq!(queue.advance_next().unwrap(), Path::new("b.flac"));
        assert_eq!(queue.advance_next().unwrap(), Path::new("c.flac"));
        assert_eq!(queue.back_indices(), vec![0, 1]);

        // Inserting before the active and visited tracks shifts back_indices cleanly.
        queue.insert(0, PathBuf::from("zero.flac"));
        assert_eq!(queue.current_index(), Some(3));
        assert_eq!(queue.current_track(), Some(Path::new("c.flac")));
        assert_eq!(queue.back_indices(), vec![1, 2]);
        assert_eq!(
            queue.back_history(),
            vec![PathBuf::from("a.flac"), PathBuf::from("b.flac")]
        );

        // Removing a visited track ("a.flac" at index 1) prunes its history entry and shifts higher ones.
        assert_eq!(queue.remove(1), Some(PathBuf::from("a.flac")));
        assert_eq!(queue.current_index(), Some(2));
        assert_eq!(queue.back_indices(), vec![1]);
        assert_eq!(queue.back_history(), vec![PathBuf::from("b.flac")]);

        // Moving "b.flac" from before the active track (1) to after it (3) remaps both cursor and back_stack.
        queue.move_track(1, 3).unwrap();
        assert_eq!(queue.current_index(), Some(1));
        assert_eq!(queue.current_track(), Some(Path::new("c.flac")));
        assert_eq!(queue.back_indices(), vec![3]);
        assert_eq!(queue.peek_previous(), Some(Path::new("b.flac")));
        assert_eq!(queue.step_previous().unwrap(), Path::new("b.flac"));
        assert_eq!(queue.current_index(), Some(3));
    }

    #[test]
    fn bounded_history_and_same_index_jumps_preserve_invariants() {
        let mut queue = TrackQueue::new([PathBuf::from("a.flac"), PathBuf::from("b.flac")]);

        // Jumping to the already-active index does not push a duplicate back-history entry.
        queue.set_current_index(0).unwrap();
        assert!(queue.back_indices().is_empty());
        assert_eq!(queue.played_indices(), vec![0, 0]);

        for i in 0..(MAX_HISTORY_ENTRIES + 40) {
            let next = (i + 1) % 2;
            queue.set_current_index(next).unwrap();
        }
        assert_eq!(queue.back_indices().len(), MAX_HISTORY_ENTRIES);
        assert_eq!(queue.played_indices().len(), MAX_HISTORY_ENTRIES);
    }
}
