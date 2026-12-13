//! OS media transport controls abstraction and background platform bridges.
//!
//! Synchronizes state updates exclusively via [`PlaybackController::subscribe`]
//! on an isolated background thread so audio callbacks remain lock-free and
//! headless/offline environments fail softly to disabled.

pub mod mpris;
pub mod smtc;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::audio::{AudioError, PlaybackController, PlaybackState};

/// Normalized transport/volume command dispatched from an OS media service
/// (Linux MPRIS D-Bus or Windows SMTC) into [`PlaybackController`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaControlCommand {
    /// Request playback resume (or start if paused).
    Play,
    /// Suspend active playback.
    Pause,
    /// Toggle between playing and paused states.
    PlayPause,
    /// Skip forward to the next track in the queue.
    Next,
    /// Navigate to the previous track in playback history.
    Previous,
    /// Stop playback completely.
    Stop,
    /// Seek relatively by signed microseconds (`>= 0` forward, `< 0` backward).
    SeekRelativeMicros(i64),
    /// Seek to an absolute playback timestamp.
    SeekAbsolute(Duration),
    /// Update linear playback volume (`0.0..=1.0`).
    SetVolume(f64),
}

/// Applies an incoming [`MediaControlCommand`] onto [`PlaybackController`],
/// ignoring expected state-boundary no-ops (such as `Next` at queue end) cleanly.
pub fn apply_media_command(
    controller: &PlaybackController,
    cmd: MediaControlCommand,
) -> Result<(), AudioError> {
    match cmd {
        MediaControlCommand::Play => match controller.state() {
            PlaybackState::Paused => controller.resume(),
            _ => Ok(()),
        },
        MediaControlCommand::Pause => match controller.state() {
            PlaybackState::Playing | PlaybackState::Buffering => controller.pause(),
            _ => Ok(()),
        },
        MediaControlCommand::PlayPause => match controller.state() {
            PlaybackState::Playing | PlaybackState::Buffering => controller.pause(),
            PlaybackState::Paused => controller.resume(),
            _ => Ok(()),
        },
        MediaControlCommand::Next => match controller.next_track() {
            Ok(_) | Err(AudioError::InvalidState(_)) => Ok(()),
            Err(err) => Err(err),
        },
        MediaControlCommand::Previous => match controller.previous_track() {
            Ok(_) | Err(AudioError::InvalidState(_)) => Ok(()),
            Err(err) => Err(err),
        },
        MediaControlCommand::Stop => match controller.state() {
            PlaybackState::Stopped => Ok(()),
            _ => match controller.stop() {
                Ok(_) | Err(AudioError::InvalidState(_)) => Ok(()),
                Err(err) => Err(err),
            },
        },
        MediaControlCommand::SeekRelativeMicros(offset_us) => {
            if offset_us >= 0 {
                match controller.seek_forward(Duration::from_micros(offset_us as u64)) {
                    Ok(_) | Err(AudioError::InvalidState(_) | AudioError::SeekUnsupported(_)) => {
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            } else {
                match controller.seek_backward(Duration::from_micros(offset_us.unsigned_abs())) {
                    Ok(_) | Err(AudioError::InvalidState(_) | AudioError::SeekUnsupported(_)) => {
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            }
        }
        MediaControlCommand::SeekAbsolute(pos) => match controller.seek(pos) {
            Ok(_) | Err(AudioError::InvalidState(_) | AudioError::SeekUnsupported(_)) => Ok(()),
            Err(err) => Err(err),
        },
        MediaControlCommand::SetVolume(level) => {
            let clamped = if level.is_nan() {
                0.0
            } else {
                level.clamp(0.0, 1.0) as f32
            };
            controller.set_volume(clamped).map(|_| ())
        }
    }
}

/// Active RAII background bridge handle for OS media controls.
///
/// Stopping or dropping the handle signals the background thread to exit cleanly.
#[derive(Debug)]
pub struct MediaControlsHandle {
    backend_name: &'static str,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl MediaControlsHandle {
    /// Returns the active OS media controls backend label (`"MPRIS (D-Bus)"` or `"Disabled"`).
    pub const fn backend_name(&self) -> &'static str {
        self.backend_name
    }

    /// Starts platform media controls when `enabled` is `true` and a session service is reachable.
    ///
    /// Never blocks the caller or crashes if running headless without a session bus/window.
    pub fn start(
        controller: &PlaybackController,
        enabled: bool,
        parent_shutdown: Arc<AtomicBool>,
    ) -> Self {
        let local_shutdown = Arc::new(AtomicBool::new(false));
        if !enabled {
            return Self {
                backend_name: "Disabled",
                shutdown: local_shutdown,
                worker: None,
            };
        }

        #[cfg(target_os = "linux")]
        {
            if !mpris::should_attempt_dbus_session() {
                tracing::debug!(
                    "no Linux D-Bus session bus detected; MPRIS media controls disabled"
                );
                Self {
                    backend_name: "Disabled",
                    shutdown: local_shutdown,
                    worker: None,
                }
            } else {
                let worker = mpris::spawn_mpris_bridge(
                    controller.clone(),
                    Arc::clone(&local_shutdown),
                    parent_shutdown,
                );
                Self {
                    backend_name: "MPRIS (D-Bus)",
                    shutdown: local_shutdown,
                    worker,
                }
            }
        }

        #[cfg(windows)]
        {
            let worker = smtc::spawn_smtc_bridge(
                controller.clone(),
                Arc::clone(&local_shutdown),
                parent_shutdown,
            );
            Self {
                backend_name: "SMTC (Windows)",
                shutdown: local_shutdown,
                worker,
            }
        }

        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (controller, parent_shutdown);
            Self {
                backend_name: "Disabled",
                shutdown: local_shutdown,
                worker: None,
            }
        }
    }
}

impl Drop for MediaControlsHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn apply_media_command_drives_controller_transitions_and_volume_safely() {
        let controller = PlaybackController::new();
        controller.enqueue(PathBuf::from("a.flac")).unwrap();
        controller.enqueue(PathBuf::from("b.flac")).unwrap();
        controller.set_state_for_test(PlaybackState::Playing);

        apply_media_command(&controller, MediaControlCommand::Pause).unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);

        apply_media_command(&controller, MediaControlCommand::Play).unwrap();
        assert_eq!(controller.state(), PlaybackState::Playing);

        apply_media_command(&controller, MediaControlCommand::PlayPause).unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);

        apply_media_command(&controller, MediaControlCommand::PlayPause).unwrap();
        assert_eq!(controller.state(), PlaybackState::Playing);

        apply_media_command(&controller, MediaControlCommand::SetVolume(0.65)).unwrap();
        assert_eq!(controller.volume_percent(), 65);

        // Next / Previous update active queue position without failing on boundaries.
        apply_media_command(&controller, MediaControlCommand::Next).unwrap();
        assert_eq!(controller.queue_snapshot().current_index, Some(1));
        controller.set_state_for_test(PlaybackState::Playing);
        apply_media_command(&controller, MediaControlCommand::Previous).unwrap();
        assert_eq!(controller.queue_snapshot().current_index, Some(0));

        controller.set_state_for_test(PlaybackState::Playing);
        apply_media_command(&controller, MediaControlCommand::Stop).unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        // Repeated Stop when already Stopped stays soft no-op.
        apply_media_command(&controller, MediaControlCommand::Stop).unwrap();
    }

    #[test]
    fn disabled_media_controls_handle_stops_cleanly() {
        let controller = PlaybackController::new();
        let shutdown = Arc::new(AtomicBool::new(false));
        let handle = MediaControlsHandle::start(&controller, false, shutdown);
        assert_eq!(handle.backend_name(), "Disabled");
        drop(handle);
    }
}
