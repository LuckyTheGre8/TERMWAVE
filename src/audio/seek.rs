//! Generation-tagged seek coordination between the playback controller and decoder worker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Optional bounded playback span within an audio stream (e.g. a CUE track).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlaybackSpan {
    /// Start offset relative to the beginning of the backing audio stream.
    pub start_offset: Duration,
    /// Optional exclusive end offset relative to the beginning of the backing stream.
    pub end_offset: Option<Duration>,
}

impl PlaybackSpan {
    /// Creates a bounded [`PlaybackSpan`] from `start_offset` and optional `end_offset`.
    pub fn bounded(start_offset: Duration, end_offset: Option<Duration>) -> Self {
        let clamped_end = end_offset.map(|end| end.max(start_offset));
        Self {
            start_offset,
            end_offset: clamped_end,
        }
    }

    /// Returns `true` if the span covers the entire backing stream from `0`.
    pub const fn is_unbounded(&self) -> bool {
        self.start_offset.is_zero() && self.end_offset.is_none()
    }

    /// Computes the effective track duration for this span given the backing stream duration.
    pub fn virtual_duration(&self, total_stream_duration: Option<Duration>) -> Option<Duration> {
        match self.end_offset {
            Some(end) => Some(end.saturating_sub(self.start_offset)),
            None => total_stream_duration.map(|total| total.saturating_sub(self.start_offset)),
        }
    }

    /// Maps a track-relative timestamp to an absolute position in the backing stream.
    pub fn map_relative_to_absolute(&self, relative: Duration) -> Duration {
        let absolute = self.start_offset.saturating_add(relative);
        match self.end_offset {
            Some(end) => absolute.min(end),
            None => absolute,
        }
    }

    /// Maps an absolute position in the backing stream to a track-relative timestamp.
    pub fn map_absolute_to_relative(&self, absolute: Duration) -> Duration {
        let relative = absolute.saturating_sub(self.start_offset);
        match self.end_offset {
            Some(end) => relative.min(end.saturating_sub(self.start_offset)),
            None => relative,
        }
    }
}

#[derive(Default)]
pub(crate) struct SeekCoordinator {
    state: Mutex<SeekCoordinatorState>,
    worker_wake: Condvar,
}

#[derive(Default)]
struct SeekCoordinatorState {
    generation: u64,
    span: PlaybackSpan,
    pending_seek: Option<(u64, Duration)>,
    ready_seek: Option<ReadySeek>,
}

pub(crate) struct ReadySeek {
    pub(crate) generation: u64,
    pub(crate) landed_position: Duration,
    pub(crate) rx: Receiver<Vec<f32>>,
    pub(crate) decoder_done: Arc<AtomicBool>,
    pub(crate) recycle_tx: Option<SyncSender<Vec<f32>>>,
}

impl SeekCoordinator {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_span(span: PlaybackSpan) -> Self {
        Self {
            state: Mutex::new(SeekCoordinatorState {
                span,
                ..SeekCoordinatorState::default()
            }),
            worker_wake: Condvar::new(),
        }
    }

    pub(crate) fn request_seek(&self, relative_target: Duration) -> u64 {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.generation = guard.generation.saturating_add(1);
        let generation = guard.generation;
        let absolute_target = guard.span.map_relative_to_absolute(relative_target);
        guard.pending_seek = Some((generation, absolute_target));
        guard.ready_seek = None;
        self.worker_wake.notify_all();
        generation
    }

    pub(crate) fn is_superseded(&self, expected_generation: u64) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.generation != expected_generation || guard.pending_seek.is_some()
    }

    pub(crate) fn take_pending_seek(&self) -> Option<(u64, Duration)> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_seek.take()
    }

    pub(crate) fn publish_ready_seek(&self, mut ready: ReadySeek) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.generation == ready.generation && guard.pending_seek.is_none() {
            ready.landed_position = guard.span.map_absolute_to_relative(ready.landed_position);
            guard.ready_seek = Some(ready);
        }
    }

    pub(crate) fn take_ready_seek(&self) -> Option<ReadySeek> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.pending_seek.is_some() {
            return None;
        }
        guard.ready_seek.take()
    }

    pub(crate) fn has_ready_seek(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_seek.is_none() && guard.ready_seek.is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_pending_seek(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pending_seek.is_some()
    }

    pub(crate) fn clear_requests(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.generation = guard.generation.saturating_add(1);
        guard.pending_seek = None;
        guard.ready_seek = None;
        self.worker_wake.notify_all();
    }

    pub(crate) fn wait_while_idle(&self, stop_decoder: &AtomicBool, timeout: Duration) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !stop_decoder.load(Ordering::Acquire) && guard.pending_seek.is_none() {
            let _ = self.worker_wake.wait_timeout(guard, timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn coordinator_tracks_generations_and_rejects_stale_ready_seeks() {
        let coord = SeekCoordinator::new();
        let gen1 = coord.request_seek(Duration::from_secs(5));
        assert!(coord.has_pending_seek());
        assert_eq!(
            coord.take_pending_seek(),
            Some((gen1, Duration::from_secs(5)))
        );
        assert!(!coord.is_superseded(gen1));

        let gen2 = coord.request_seek(Duration::from_secs(15));
        assert!(gen2 > gen1);
        assert!(coord.is_superseded(gen1));

        let (_tx1, rx1) = mpsc::sync_channel(1);
        coord.publish_ready_seek(ReadySeek {
            generation: gen1,
            landed_position: Duration::from_secs(5),
            rx: rx1,
            decoder_done: Arc::new(AtomicBool::new(false)),
            recycle_tx: None,
        });
        assert!(!coord.has_ready_seek());
        assert!(coord.take_ready_seek().is_none());

        assert_eq!(
            coord.take_pending_seek(),
            Some((gen2, Duration::from_secs(15)))
        );
        let (_tx2, rx2) = mpsc::sync_channel(1);
        coord.publish_ready_seek(ReadySeek {
            generation: gen2,
            landed_position: Duration::from_secs(15),
            rx: rx2,
            decoder_done: Arc::new(AtomicBool::new(false)),
            recycle_tx: None,
        });
        assert!(coord.has_ready_seek());
        let taken = coord.take_ready_seek().expect("latest seek ready");
        assert_eq!(taken.generation, gen2);
        assert_eq!(taken.landed_position, Duration::from_secs(15));

        coord.clear_requests();
        assert!(!coord.has_pending_seek());
        assert!(!coord.has_ready_seek());
    }

    #[test]
    fn coordinator_maps_relative_cue_span_seek_offsets_accurately() {
        let span = PlaybackSpan::bounded(Duration::from_secs(60), Some(Duration::from_secs(150)));
        assert_eq!(
            span.virtual_duration(Some(Duration::from_secs(300))),
            Some(Duration::from_secs(90))
        );

        let coord = SeekCoordinator::with_span(span);
        let gen1 = coord.request_seek(Duration::from_secs(15));
        assert_eq!(
            coord.take_pending_seek(),
            Some((gen1, Duration::from_secs(75)))
        );

        let (_tx, rx) = mpsc::sync_channel(1);
        coord.publish_ready_seek(ReadySeek {
            generation: gen1,
            landed_position: Duration::from_secs(75),
            rx,
            decoder_done: Arc::new(AtomicBool::new(false)),
            recycle_tx: None,
        });
        let ready = coord.take_ready_seek().unwrap();
        assert_eq!(ready.landed_position, Duration::from_secs(15));
    }
}
