//! Bounded retry, exponential backoff, and cancellation primitives for HTTP streams.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Default maximum number of reconnect attempts after a transient disconnect.
pub const DEFAULT_HTTP_MAX_RETRIES: usize = 3;

/// Bounded retry policy for transient HTTP/HTTPS connection and stream transfer interruptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryPolicy {
    /// Maximum number of reconnect attempts (`0` disables automatic retries).
    pub max_retries: usize,
    /// Initial delay before the first reconnect attempt.
    pub initial_backoff: Duration,
    /// Upper cap on exponential backoff delay between retries.
    pub max_backoff: Duration,
    /// Maximum total wall-clock budget allowed across recovery attempts before failing.
    pub max_recovery_duration: Duration,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_HTTP_MAX_RETRIES,
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(3),
            max_recovery_duration: Duration::from_secs(15),
        }
    }
}

impl RecoveryPolicy {
    /// Creates a policy that disables automatic retries and fails immediately on disconnect.
    pub fn disabled() -> Self {
        Self {
            max_retries: 0,
            initial_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            max_recovery_duration: Duration::ZERO,
        }
    }

    /// Computes exponential backoff duration for 0-based retry `attempt`, clamped by `max_backoff`.
    pub fn backoff_for_attempt(&self, attempt: usize) -> Duration {
        let shift = attempt.min(10) as u32;
        let scaled = self
            .initial_backoff
            .saturating_mul(1_u32.checked_shl(shift).unwrap_or(u32::MAX));
        scaled.min(self.max_backoff)
    }
}

/// Snapshot of network recovery telemetry for an [`super::HttpStreamSource`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoverySnapshot {
    /// Total number of mid-stream or connection interruptions detected.
    pub disconnect_count: u64,
    /// Total number of reconnect attempts issued.
    pub retry_attempts: u64,
    /// Number of successful mid-stream resumes via HTTP `Range` or reconnect.
    pub successful_resumes: u64,
    /// Last recovery failure detail recorded, if any.
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct HttpRecoveryStats {
    pub(super) disconnect_count: AtomicU64,
    pub(super) retry_attempts: AtomicU64,
    pub(super) successful_resumes: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl HttpRecoveryStats {
    pub(super) fn snapshot(&self) -> RecoverySnapshot {
        RecoverySnapshot {
            disconnect_count: self.disconnect_count.load(Ordering::Acquire),
            retry_attempts: self.retry_attempts.load(Ordering::Acquire),
            successful_resumes: self.successful_resumes.load(Ordering::Acquire),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        }
    }

    pub(super) fn set_last_error(&self, msg: impl Into<String>) {
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(msg.into());
    }
}

#[derive(Debug, Default)]
pub(super) struct CancelSignal {
    cancelled: AtomicBool,
    lock: Mutex<()>,
    cv: Condvar,
}

impl CancelSignal {
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.cv.notify_all();
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Sleeps up to `duration`, returning early (`false`) if cancelled.
    pub(super) fn wait_unless_cancelled(&self, duration: Duration) -> bool {
        if self.is_cancelled() {
            return false;
        }
        if duration.is_zero() {
            return !self.is_cancelled();
        }
        let guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let (_guard, _) = self
            .cv
            .wait_timeout_while(guard, duration, |_| !self.is_cancelled())
            .unwrap_or_else(|p| p.into_inner());
        !self.is_cancelled()
    }
}
