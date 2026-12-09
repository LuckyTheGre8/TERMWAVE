//! Generation-tagged seek coordination between the playback controller and decoder worker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct SeekCoordinator {
    state: Mutex<SeekCoordinatorState>,
    worker_wake: Condvar,
}

#[derive(Default)]
struct SeekCoordinatorState {
    generation: u64,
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
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn request_seek(&self, target: Duration) -> u64 {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.generation = guard.generation.saturating_add(1);
        let generation = guard.generation;
        guard.pending_seek = Some((generation, target));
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

    pub(crate) fn publish_ready_seek(&self, ready: ReadySeek) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.generation == ready.generation && guard.pending_seek.is_none() {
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
}
