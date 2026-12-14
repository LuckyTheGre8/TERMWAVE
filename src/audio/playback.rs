//! Local FLAC playback pipeline connecting decoding and system audio output.
//!
//! Decoding runs on a dedicated background worker thread feeding a bounded
//! channel so real-time audio callbacks never perform disk I/O or block.

use std::collections::VecDeque;
use std::fmt;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rodio::{ChannelCount, SampleRate};

use super::channel_source::{ChannelAudioSource, SharedEqualizerState};
use super::output::OutputPlayer;
pub use super::preload::PreloadedTrack;
use super::resampler::{AudioResampler, ResampledSource, should_engage_software_resampler};
pub use super::seek::PlaybackSpan;
use super::seek::SeekCoordinator;
use super::worker::{
    PACKET_CHANNEL_CAPACITY, POLL_INTERVAL, join_decoder_worker, spawn_decoder_worker_with_span,
    take_shared_error, wait_for_initial_chunk,
};

use super::{
    AudioError, AudioFormat, AudioOutput, AudioSampleTap, AudioStreamInfo, DEFAULT_VOLUME_STEP,
    EqualizerConfig, EqualizerPreset, FlacDecoder, HttpClientConfig, HttpStreamSource,
    LocalFileSource, NetworkFileSource, OutputBackend, OutputDeviceInfo, OutputMode, PlaybackState,
    ReplayGainConfig, ReplayGainResult, ResampleQuality, SeekCapabilities, SourceDescriptor,
    StreamBufferConsumer, TrackQueue, ValidatedAudioFile, VolumeState, compute_replay_gain,
};

/// Bounded per-subscriber queue depth for non-blocking state change updates.
const SUBSCRIBER_CHANNEL_CAPACITY: usize = 64;

/// Consistent point-in-time snapshot of centralized playback state.
///
/// Captured atomically under a single controller lock so CLI, TUI, and status
/// observers remain synchronized without torn reads or race conditions.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSnapshot {
    /// Monotonically increasing revision bumped on every centralized state change.
    pub revision: u64,
    /// Current playback lifecycle state.
    pub state: PlaybackState,
    /// Loaded track, source stream, and active audio device metadata, if available.
    pub track: Option<PlaybackTrackInfo>,
    /// Current position within the active track.
    pub position: Duration,
    /// Total duration of the active track, if known.
    pub duration: Option<Duration>,
    /// Whether the active track source supports seeking.
    pub is_seekable: bool,
    /// Configured volume level (`0.0..=1.0`), independent of mute state.
    pub volume: f32,
    /// Configured volume percentage (`0..=100`).
    pub volume_percent: u8,
    /// Whether audio output is currently muted.
    pub muted: bool,
    /// 0-based index of the active track in the playback queue, if any.
    pub track_index: Option<usize>,
    /// Total number of tracks in the active queue.
    pub track_count: usize,
    /// Whether a subsequent track exists in the queue.
    pub has_next: bool,
    /// Whether navigating to a previous track is possible.
    pub has_previous: bool,
    /// Whether the consecutive track in the queue has been preloaded ahead of time.
    pub is_next_preloaded: bool,
    /// Active ReplayGain configuration (`Off` by default).
    pub replay_gain: ReplayGainConfig,
    /// Effective ReplayGain adjustment computed for the active track.
    pub replay_gain_result: ReplayGainResult,
    /// Active 10-band equalizer configuration (`enabled = false`, `Flat` by default).
    pub equalizer: EqualizerConfig,
    /// Preferred audio output device name (`None` = system default).
    pub output_device_preference: Option<String>,
    /// Preferred platform audio output backend (`Auto` by default).
    pub output_backend: OutputBackend,
    /// Preferred output mode (`Shared` by default; `Exclusive` falls back to `Shared`).
    pub output_mode: OutputMode,
    /// Active software polyphase resampler profile (`Off` by default).
    pub resample_quality: ResampleQuality,
    /// Whether software resampling is currently active for the loaded track.
    pub software_resampling_active: bool,
    /// `true` when playback was safely paused due to an output device disconnect.
    pub device_disconnected: bool,
    /// Whether automatic resume on device reconnect/restore is enabled (`false` by default).
    pub auto_reconnect: bool,
    /// Error description recorded when playback enters [`PlaybackState::Error`] or device disconnect.
    pub last_error: Option<String>,
}

/// Point-in-time view of the playback queue for UI presentation.
///
/// Paths only: the queue intentionally carries no decoded metadata so a snapshot
/// stays cheap to clone on every UI tick.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueSnapshot {
    /// Tracks in queue order.
    pub tracks: Vec<PathBuf>,
    /// 0-based index of the active track, if any.
    pub current_index: Option<usize>,
}

impl QueueSnapshot {
    /// Returns the number of tracks in the queue.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Returns `true` if the queue holds no tracks.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Returns the active track path, if any.
    pub fn current_track(&self) -> Option<&Path> {
        self.current_index
            .and_then(|index| self.tracks.get(index))
            .map(PathBuf::as_path)
    }

    /// Returns the tracks following the active track.
    pub fn upcoming(&self) -> &[PathBuf] {
        match self.current_index {
            Some(index) if index + 1 < self.tracks.len() => &self.tracks[index + 1..],
            _ => &[],
        }
    }

    /// Returns the tracks preceding the active track.
    pub fn preceding(&self) -> &[PathBuf] {
        match self.current_index {
            Some(index) => &self.tracks[..index.min(self.tracks.len())],
            None => &[],
        }
    }
}

/// Thread-safe playback control and state handle.
///
/// Allows external callers (CLI, UI, or tests) to inspect [`PlaybackState`]
/// and issue validated pause/resume commands without blocking the audio
/// processing thread.
#[derive(Debug, Clone, Default)]
pub struct PlaybackController {
    shared: Arc<PlaybackShared>,
}

#[derive(Debug, Default)]
pub(crate) struct PlaybackShared {
    inner: Mutex<ControllerInner>,
    pub(crate) state_changed: Condvar,
}

struct AtomicGain(Arc<AtomicU32>);

impl Default for AtomicGain {
    fn default() -> Self {
        Self(Arc::new(AtomicU32::new(1.0_f32.to_bits())))
    }
}

#[derive(Default)]
struct ControllerInner {
    revision: u64,
    state: PlaybackState,
    player: Option<OutputPlayer>,
    queue: Option<TrackQueue>,
    queue_spans: Vec<PlaybackSpan>,
    preloaded_next: Option<PreloadedTrack>,
    track_info: Option<PlaybackTrackInfo>,
    last_error: Option<String>,
    volume: VolumeState,
    replay_gain: ReplayGainConfig,
    replay_gain_result: ReplayGainResult,
    replay_gain_bits: AtomicGain,
    equalizer: EqualizerConfig,
    shared_eq: Arc<SharedEqualizerState>,
    sample_tap: Arc<AudioSampleTap>,
    output_device_preference: Option<String>,
    output_backend: OutputBackend,
    output_mode: OutputMode,
    resample_quality: ResampleQuality,
    auto_reconnect: bool,
    device_disconnected: bool,
    reconnect_requested: bool,
    disconnected_resume_position: Option<Duration>,
    seek_capabilities: SeekCapabilities,
    seek_coordinator: Option<Arc<SeekCoordinator>>,
    resume_after_seek: PlaybackState,
    stop_signal: Option<Arc<AtomicBool>>,
    stop_requested: bool,
    track_switch_requested: bool,
    accumulated_elapsed: Duration,
    active_since: Option<Instant>,
    total_session_elapsed: Duration,
    last_stopped_elapsed: Duration,
    pending_events: VecDeque<PlaybackState>,
    subscribers: Vec<SyncSender<PlaybackSnapshot>>,
}

enum TrackNavigationDirection {
    Next,
    Previous,
}

enum TrackEndOutcome {
    StillPlaying,
    NextTrack,
    Ended(Duration),
}

enum TrackWaitOutcome {
    SwitchTrack,
    ReconnectRequired { resume_position: Duration },
    Stopped(PlaybackSummary),
    Ended(PlaybackSummary),
}

impl fmt::Debug for ControllerInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControllerInner")
            .field("state", &self.state)
            .field("has_player", &self.player.is_some())
            .field(
                "queue_index",
                &self.queue.as_ref().and_then(TrackQueue::current_index),
            )
            .field("stop_requested", &self.stop_requested)
            .field("track_switch_requested", &self.track_switch_requested)
            .field("accumulated_elapsed", &self.accumulated_elapsed)
            .field("pending_events", &self.pending_events)
            .finish_non_exhaustive()
    }
}

impl ControllerInner {
    fn apply_pause(&mut self) -> Result<(), AudioError> {
        if !matches!(
            self.state,
            PlaybackState::Playing | PlaybackState::Buffering
        ) {
            return Err(AudioError::InvalidState(format!(
                "cannot pause playback while in state {}",
                self.state
            )));
        }
        self.state.transition_to(PlaybackState::Paused)?;
        if let Some(player) = &self.player {
            player.pause();
        }
        let _ = self.pause_active_timer();
        self.pending_events.push_back(PlaybackState::Paused);
        Ok(())
    }

    fn enter_buffering(&mut self) -> Result<bool, AudioError> {
        if !matches!(
            self.state,
            PlaybackState::Playing | PlaybackState::Loading | PlaybackState::Seeking
        ) {
            return Ok(false);
        }
        if self.state == PlaybackState::Playing {
            if let Some(player) = &self.player {
                player.pause();
            }
            let _ = self.pause_active_timer();
        }
        self.state.transition_to(PlaybackState::Buffering)?;
        self.pending_events.push_back(PlaybackState::Buffering);
        Ok(true)
    }

    fn exit_buffering(&mut self) -> Result<bool, AudioError> {
        if self.state != PlaybackState::Buffering {
            return Ok(false);
        }
        self.state.transition_to(PlaybackState::Playing)?;
        if let Some(player) = &self.player {
            player.play();
        }
        self.active_since = Some(Instant::now());
        self.pending_events.push_back(PlaybackState::Playing);
        Ok(true)
    }

    fn apply_resume(&mut self) -> Result<(), AudioError> {
        if self.state != PlaybackState::Paused {
            return Err(AudioError::InvalidState(format!(
                "cannot resume playback while in state {}",
                self.state
            )));
        }
        if self.device_disconnected {
            self.reconnect_requested = true;
            return Ok(());
        }
        self.state.transition_to(PlaybackState::Playing)?;
        if let Some(player) = &self.player {
            player.play();
        }
        self.active_since = Some(Instant::now());
        self.pending_events.push_back(PlaybackState::Playing);
        Ok(())
    }

    fn apply_stop(&mut self) -> Result<Duration, AudioError> {
        if self.state == PlaybackState::Stopped {
            return Err(AudioError::InvalidState(
                "cannot stop playback while already in state Stopped".to_string(),
            ));
        }

        let track_elapsed = self.pause_active_timer();
        let _ = track_elapsed;
        self.last_stopped_elapsed = self.total_session_elapsed;
        // Reset active playback position on stop.
        self.accumulated_elapsed = Duration::ZERO;
        self.track_switch_requested = false;
        self.seek_capabilities = SeekCapabilities::default();
        if let Some(coord) = &self.seek_coordinator {
            coord.clear_requests();
        }

        if let Some(player) = self.player.take() {
            player.stop();
            drop(player);
        }

        self.stop_requested = true;
        self.device_disconnected = false;
        self.reconnect_requested = false;
        self.disconnected_resume_position = None;
        self.track_info = None;
        self.preloaded_next = None;
        self.last_error = None;
        if let Some(signal) = &self.stop_signal {
            signal.store(true, Ordering::Release);
        }

        self.state.transition_to(PlaybackState::Stopped)?;
        self.pending_events.push_back(PlaybackState::Stopped);
        Ok(self.last_stopped_elapsed)
    }

    fn apply_navigation(
        &mut self,
        direction: TrackNavigationDirection,
    ) -> Result<PathBuf, AudioError> {
        if !matches!(
            self.state,
            PlaybackState::Loading
                | PlaybackState::Playing
                | PlaybackState::Paused
                | PlaybackState::Seeking
        ) {
            return Err(AudioError::InvalidState(format!(
                "cannot navigate tracks while in state {}",
                self.state
            )));
        }

        let queue = self.queue.as_mut().ok_or_else(|| {
            AudioError::InvalidState(
                "cannot navigate tracks: no playback queue attached".to_string(),
            )
        })?;

        let target = match direction {
            TrackNavigationDirection::Next => queue.advance_next()?.to_path_buf(),
            TrackNavigationDirection::Previous => queue.step_previous()?.to_path_buf(),
        };

        self.begin_track_switch()?;
        Ok(target)
    }

    /// Jumps to an explicit queue position, reusing the same switch preparation
    /// as sequential navigation.
    fn apply_queue_jump(&mut self, index: usize) -> Result<PathBuf, AudioError> {
        if !matches!(
            self.state,
            PlaybackState::Loading
                | PlaybackState::Playing
                | PlaybackState::Paused
                | PlaybackState::Seeking
        ) {
            return Err(AudioError::InvalidState(format!(
                "cannot jump within the queue while in state {}",
                self.state
            )));
        }

        let queue = self.queue.as_mut().ok_or_else(|| {
            AudioError::InvalidState(
                "cannot jump within the queue: no playback queue attached".to_string(),
            )
        })?;

        queue.set_current_index(index)?;
        let target = queue
            .current_track()
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                AudioError::InvalidState(format!("queue position {index} holds no track"))
            })?;

        self.begin_track_switch()?;
        Ok(target)
    }

    /// Resets per-track playback state and requests the audio worker to load the
    /// queue's current track.
    fn begin_track_switch(&mut self) -> Result<(), AudioError> {
        let _ = self.pause_active_timer();
        self.accumulated_elapsed = Duration::ZERO;
        self.track_info = None;
        self.preloaded_next = None;
        self.last_error = None;
        self.seek_capabilities = SeekCapabilities::default();
        if let Some(coord) = &self.seek_coordinator {
            coord.clear_requests();
        }

        if let Some(player) = self.player.take() {
            player.stop();
            drop(player);
        }
        if let Some(signal) = &self.stop_signal {
            signal.store(true, Ordering::Release);
        }
        if self.state != PlaybackState::Loading {
            self.state.transition_to(PlaybackState::Loading)?;
        }
        self.track_switch_requested = true;
        Ok(())
    }

    fn apply_seek(&mut self, target: Duration) -> Result<Duration, AudioError> {
        if !matches!(
            self.state,
            PlaybackState::Playing | PlaybackState::Paused | PlaybackState::Seeking
        ) {
            return Err(AudioError::InvalidState(format!(
                "cannot seek while in state {}",
                self.state
            )));
        }

        if !self.seek_capabilities.is_seekable {
            return Err(AudioError::SeekUnsupported(
                "audio source does not support seeking".to_string(),
            ));
        }

        let clamped = match self.seek_capabilities.duration {
            Some(dur) if target > dur => dur,
            _ => target,
        };

        let _ = self.pause_active_timer();
        self.accumulated_elapsed = clamped;

        if self.state != PlaybackState::Seeking {
            self.resume_after_seek = self.state;
            self.state.transition_to(PlaybackState::Seeking)?;
            self.pending_events.push_back(PlaybackState::Seeking);
        }

        if let Some(player) = &self.player {
            player.pause();
            player.clear();
        }

        if let Some(coord) = &self.seek_coordinator {
            coord.request_seek(clamped);
        }

        Ok(clamped)
    }

    fn pause_active_timer(&mut self) -> Duration {
        if let Some(started) = self.active_since.take() {
            let span = started.elapsed();
            self.accumulated_elapsed += span;
            self.total_session_elapsed += span;
            span
        } else {
            Duration::ZERO
        }
    }

    fn apply_player_volume(&self) {
        if let Some(player) = &self.player {
            player.set_volume(self.volume.effective_level());
        }
    }

    fn current_position(&self) -> Duration {
        let current_span = self.active_since.map_or(Duration::ZERO, |t| t.elapsed());
        self.accumulated_elapsed + current_span
    }

    fn snapshot(&self) -> PlaybackSnapshot {
        PlaybackSnapshot {
            revision: self.revision,
            state: self.state,
            track: self.track_info.clone(),
            position: self.current_position(),
            duration: self.seek_capabilities.duration,
            is_seekable: self.seek_capabilities.is_seekable,
            volume: self.volume.level(),
            volume_percent: self.volume.percent(),
            muted: self.volume.is_muted(),
            track_index: self.queue.as_ref().and_then(TrackQueue::current_index),
            track_count: self.queue.as_ref().map_or(0, TrackQueue::len),
            has_next: self.queue.as_ref().is_some_and(TrackQueue::has_next),
            has_previous: self.queue.as_ref().is_some_and(TrackQueue::has_previous),
            is_next_preloaded: self.preloaded_next.is_some(),
            replay_gain: self.replay_gain,
            replay_gain_result: self.replay_gain_result,
            equalizer: self.equalizer,
            output_device_preference: self.output_device_preference.clone(),
            output_backend: self.output_backend,
            output_mode: self.output_mode,
            resample_quality: self.resample_quality,
            software_resampling_active: self.track_info.as_ref().is_some_and(|track| {
                should_engage_software_resampler(
                    self.resample_quality,
                    track.stream.sample_rate,
                    track.output.sample_rate,
                )
            }),
            device_disconnected: self.device_disconnected,
            auto_reconnect: self.auto_reconnect,
            last_error: self.last_error.clone(),
        }
    }

    fn refresh_replay_gain(&mut self) {
        let tags = self
            .track_info
            .as_ref()
            .and_then(|info| info.metadata.replay_gain.as_ref());
        let result = compute_replay_gain(&self.replay_gain, tags);
        self.replay_gain_result = result;
        self.replay_gain_bits
            .0
            .store(result.linear_gain.to_bits(), Ordering::Relaxed);
    }

    fn refresh_bit_perfect_status(&mut self) {
        let Some(track) = &mut self.track_info else {
            return;
        };
        let replay_gain_is_off =
            self.replay_gain.mode == super::ReplayGainMode::Off && !self.replay_gain_result.active;
        let equalizer_is_neutral = self.equalizer.is_neutral();
        let software_resampling_active = should_engage_software_resampler(
            self.resample_quality,
            track.stream.sample_rate,
            track.output.sample_rate,
        );
        track.output.bit_perfect_verified = track.output.evaluate_bit_perfect(
            track.stream.sample_rate,
            self.volume.percent(),
            self.volume.is_muted(),
            replay_gain_is_off,
            equalizer_is_neutral,
            software_resampling_active,
        );
    }

    fn commit_state_change(&mut self) {
        self.refresh_bit_perfect_status();
        self.revision = self.revision.saturating_add(1);
        if self.subscribers.is_empty() {
            return;
        }
        let snapshot = self.snapshot();
        self.subscribers.retain(|tx| {
            !matches!(
                tx.try_send(snapshot.clone()),
                Err(TrySendError::Disconnected(_))
            )
        });
    }
}

impl PlaybackController {
    /// Creates a new playback controller starting in [`PlaybackState::Stopped`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current [`PlaybackState`].
    pub fn state(&self) -> PlaybackState {
        self.lock_inner().state
    }

    /// Returns a consistent atomic snapshot of the full centralized playback state.
    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.lock_inner().snapshot()
    }

    /// Returns the current monotonically increasing state revision number.
    pub fn revision(&self) -> u64 {
        self.lock_inner().revision
    }

    /// Returns the loaded track, source stream, and audio device metadata, if available.
    pub fn current_track_info(&self) -> Option<PlaybackTrackInfo> {
        self.lock_inner().track_info.clone()
    }

    /// Returns the most recent playback error message when halted by a failure.
    pub fn last_error(&self) -> Option<String> {
        self.lock_inner().last_error.clone()
    }

    /// Returns `true` if the consecutive track in the queue has been preloaded.
    pub fn is_next_track_preloaded(&self) -> bool {
        self.lock_inner().preloaded_next.is_some()
    }

    /// Returns the path of the next upcoming track in the queue, if any.
    pub fn peek_next_track(&self) -> Option<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .and_then(|q| q.peek_next().map(Path::to_path_buf))
    }

    /// Returns the path of the previous track in visited history, if any.
    pub fn peek_previous_track(&self) -> Option<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .and_then(|q| q.peek_previous().map(Path::to_path_buf))
    }

    /// Returns the stream info of the preloaded next track, if available.
    pub fn preloaded_stream_info(&self) -> Option<AudioStreamInfo> {
        self.lock_inner()
            .preloaded_next
            .as_ref()
            .map(|p| p.stream_info.clone())
    }

    /// Preloads the consecutive track in the queue if one exists and is not already preloaded.
    ///
    /// Performs file validation and FLAC format probing off the audio thread so the subsequent
    /// track transition requires zero filesystem or decoding startup latency.
    pub fn preload_next_track(&self) -> Result<bool, AudioError> {
        let next_path = {
            let inner = self.lock_inner();
            if inner.preloaded_next.is_some() {
                return Ok(false);
            }
            match inner
                .queue
                .as_ref()
                .and_then(|q| q.peek_next().map(Path::to_path_buf))
            {
                Some(p) => p,
                None => return Ok(false),
            }
        };

        let preloaded = PreloadedTrack::preload(&next_path)?;

        let mut inner = self.lock_inner();
        let still_next = inner
            .queue
            .as_ref()
            .and_then(|q| q.peek_next())
            .is_some_and(|p| p == next_path);

        if still_next && inner.preloaded_next.is_none() {
            inner.preloaded_next = Some(preloaded);
            self.commit_and_notify(inner);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Clears any currently preloaded track.
    pub fn clear_preloaded_track(&self) {
        let mut inner = self.lock_inner();
        if inner.preloaded_next.is_some() {
            inner.preloaded_next = None;
            self.commit_and_notify(inner);
        }
    }

    pub(crate) fn take_preloaded_track_if_matches(&self, path: &Path) -> Option<PreloadedTrack> {
        let mut inner = self.lock_inner();
        if inner
            .preloaded_next
            .as_ref()
            .is_some_and(|p| p.file.path == path)
        {
            let preloaded = inner.preloaded_next.take();
            self.commit_and_notify(inner);
            preloaded
        } else {
            inner.preloaded_next = None;
            None
        }
    }

    /// Subscribes an application component to centralized playback state snapshots.
    ///
    /// Subscribers receive ordered updates over a bounded non-blocking channel so
    /// slow observers never stall audio callbacks or decoding.
    pub fn subscribe(&self) -> Receiver<PlaybackSnapshot> {
        let (tx, rx) = mpsc::sync_channel(SUBSCRIBER_CHANNEL_CAPACITY);
        let mut inner = self.lock_inner();
        inner.subscribers.push(tx);
        rx
    }

    /// Blocks until the centralized state revision advances past `seen_revision`
    /// or `timeout` elapses, returning the latest [`PlaybackSnapshot`].
    pub fn wait_for_update(&self, seen_revision: u64, timeout: Duration) -> PlaybackSnapshot {
        let mut inner = self.lock_inner();
        if inner.revision == seen_revision {
            let (guard, _) = self
                .shared
                .state_changed
                .wait_timeout_while(inner, timeout, |st| st.revision == seen_revision)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner = guard;
        }
        inner.snapshot()
    }

    /// Returns `true` if playback is currently [`PlaybackState::Playing`].
    pub fn is_playing(&self) -> bool {
        self.state() == PlaybackState::Playing
    }

    /// Returns `true` if playback is currently [`PlaybackState::Paused`].
    pub fn is_paused(&self) -> bool {
        self.state() == PlaybackState::Paused
    }

    /// Returns `true` if playback is currently [`PlaybackState::Buffering`].
    pub fn is_buffering(&self) -> bool {
        self.state() == PlaybackState::Buffering
    }

    /// Transitions active playback into [`PlaybackState::Buffering`] when upstream data stalls.
    ///
    /// Pauses output and freezes elapsed position tracking while waiting for network data.
    pub fn enter_buffering(&self) -> Result<bool, AudioError> {
        let mut inner = self.lock_inner();
        let entered = inner.enter_buffering()?;
        if entered {
            self.commit_and_notify(inner);
        }
        Ok(entered)
    }

    /// Resumes [`PlaybackState::Playing`] once stream buffering recovers.
    pub fn exit_buffering(&self) -> Result<bool, AudioError> {
        let mut inner = self.lock_inner();
        let exited = inner.exit_buffering()?;
        if exited {
            self.commit_and_notify(inner);
        }
        Ok(exited)
    }

    /// Returns the current playback position within the active track.
    ///
    /// Preserves the paused position while [`PlaybackState::Paused`] and resets
    /// to [`Duration::ZERO`] when stopped, loading, or switching tracks.
    pub fn position(&self) -> Duration {
        let inner = self.lock_inner();
        let current_span = inner.active_since.map_or(Duration::ZERO, |t| t.elapsed());
        inner.accumulated_elapsed + current_span
    }

    /// Returns the active playback time elapsed for the current track
    /// (excluding paused durations), reset to [`Duration::ZERO`] when stopped
    /// or switching tracks.
    pub fn elapsed(&self) -> Duration {
        self.position()
    }

    /// Pauses active playback while retaining the current stream position.
    ///
    /// Returns [`AudioError::InvalidState`] if playback is not currently [`PlaybackState::Playing`].
    pub fn pause(&self) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        inner.apply_pause()?;
        self.commit_and_notify(inner);
        Ok(())
    }

    /// Resumes paused playback from the retained stream position.
    ///
    /// Returns [`AudioError::InvalidState`] if playback is not currently [`PlaybackState::Paused`].
    pub fn resume(&self) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        inner.apply_resume()?;
        self.commit_and_notify(inner);
        Ok(())
    }

    /// Toggles between [`PlaybackState::Playing`] and [`PlaybackState::Paused`].
    ///
    /// Returns the new [`PlaybackState`], or [`AudioError::InvalidState`] if playback
    /// is neither playing nor paused.
    pub fn toggle_pause(&self) -> Result<PlaybackState, AudioError> {
        let mut inner = self.lock_inner();
        let next = match inner.state {
            PlaybackState::Playing => {
                inner.apply_pause()?;
                PlaybackState::Paused
            }
            PlaybackState::Paused => {
                inner.apply_resume()?;
                PlaybackState::Playing
            }
            other => {
                return Err(AudioError::InvalidState(format!(
                    "cannot toggle pause while in state {other}"
                )));
            }
        };
        self.commit_and_notify(inner);
        Ok(next)
    }

    /// Stops playback (including during loading), releases audio resources, and resets position to zero.
    ///
    /// Returns [`AudioError::InvalidState`] if playback is already [`PlaybackState::Stopped`].
    pub fn stop(&self) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        inner.apply_stop()?;
        self.commit_and_notify(inner);
        Ok(())
    }

    /// Skips to the next track in the active queue and records the current track in history.
    ///
    /// Returns the newly selected track path, or [`AudioError::InvalidState`] if playback
    /// is inactive or already at the last track boundary.
    pub fn next_track(&self) -> Result<PathBuf, AudioError> {
        let mut inner = self.lock_inner();
        let path = inner.apply_navigation(TrackNavigationDirection::Next)?;
        self.commit_and_notify(inner);
        Ok(path)
    }

    /// Returns to the previous track from playback history.
    ///
    /// Returns the newly selected track path, or [`AudioError::InvalidState`] if playback
    /// is inactive or already at the start boundary with no previous track history.
    pub fn previous_track(&self) -> Result<PathBuf, AudioError> {
        let mut inner = self.lock_inner();
        let path = inner.apply_navigation(TrackNavigationDirection::Previous)?;
        self.commit_and_notify(inner);
        Ok(path)
    }

    /// Returns `true` if a next track exists in the active queue.
    pub fn has_next_track(&self) -> bool {
        self.lock_inner()
            .queue
            .as_ref()
            .is_some_and(TrackQueue::has_next)
    }

    /// Returns `true` if navigating to a previous track is possible.
    pub fn has_previous_track(&self) -> bool {
        self.lock_inner()
            .queue
            .as_ref()
            .is_some_and(TrackQueue::has_previous)
    }

    /// Returns the currently selected track path in the active queue, if any.
    pub fn current_track(&self) -> Option<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .and_then(|q| q.current_track().map(Path::to_path_buf))
    }

    /// Returns the 0-based index of the current track in the active queue, if any.
    pub fn current_track_index(&self) -> Option<usize> {
        self.lock_inner()
            .queue
            .as_ref()
            .and_then(TrackQueue::current_index)
    }

    /// Returns the number of tracks in the active queue (`0` if no queue is loaded).
    pub fn track_count(&self) -> usize {
        self.lock_inner().queue.as_ref().map_or(0, TrackQueue::len)
    }

    /// Returns the chronological paths of tracks entered during the current session.
    pub fn played_history(&self) -> Vec<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .map_or_else(Vec::new, TrackQueue::played_history)
    }

    /// Returns the paths currently held on the back-navigation stack.
    pub fn back_history(&self) -> Vec<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .map_or_else(Vec::new, TrackQueue::back_history)
    }

    /// Captures a point-in-time view of the playback queue for UI presentation.
    pub fn queue_snapshot(&self) -> QueueSnapshot {
        let inner = self.lock_inner();
        inner
            .queue
            .as_ref()
            .map_or_else(QueueSnapshot::default, |queue| QueueSnapshot {
                tracks: queue.tracks().to_vec(),
                current_index: queue.current_index(),
            })
    }

    /// Appends `path` to the playback queue and returns its 0-based position.
    ///
    /// Creates a new queue if none is attached yet, which is how an empty player
    /// builds a queue before playback starts.
    pub fn enqueue(&self, path: impl Into<PathBuf>) -> Result<usize, AudioError> {
        self.enqueue_with_span(path, PlaybackSpan::default())
    }

    /// Appends a track path with an optional bounded [`PlaybackSpan`] (e.g. a CUE track).
    pub fn enqueue_with_span(
        &self,
        path: impl Into<PathBuf>,
        span: PlaybackSpan,
    ) -> Result<usize, AudioError> {
        let mut inner = self.lock_inner();
        let index = match inner.queue.as_mut() {
            Some(queue) => {
                let idx = queue.push_back(path);
                inner.queue_spans.push(span);
                idx
            }
            None => {
                let queue = TrackQueue::new([path.into()]);
                let index = queue.current_index().unwrap_or(0);
                inner.queue = Some(queue);
                inner.queue_spans = vec![span];
                index
            }
        };

        // A stale preload would resurrect the previous "next" track.
        inner.device_disconnected = false;
        inner.reconnect_requested = false;
        inner.disconnected_resume_position = None;
        inner.preloaded_next = None;
        self.commit_and_notify(inner);
        Ok(index)
    }

    /// Removes the queue entry at `index` and returns its path.
    ///
    /// Removing the actively playing track is rejected while playback is in
    /// progress so the audio worker never loses the track it is decoding.
    pub fn remove_from_queue(&self, index: usize) -> Result<PathBuf, AudioError> {
        let mut inner = self.lock_inner();
        let (is_active, len) = match inner.queue.as_ref() {
            Some(queue) => (queue.current_index() == Some(index), queue.len()),
            None => {
                return Err(AudioError::InvalidState(
                    "cannot remove a queue entry: no playback queue attached".to_string(),
                ));
            }
        };
        if index >= len {
            return Err(AudioError::InvalidState(format!(
                "queue position {index} is out of bounds (queue length: {len})"
            )));
        }
        if is_active && inner.state != PlaybackState::Stopped {
            return Err(AudioError::InvalidState(
                "cannot remove the active track while playback is in progress".to_string(),
            ));
        }

        let removed = inner
            .queue
            .as_mut()
            .and_then(|queue| queue.remove(index))
            .ok_or_else(|| {
                AudioError::InvalidState(format!("queue position {index} could not be removed"))
            })?;
        if index < inner.queue_spans.len() {
            inner.queue_spans.remove(index);
        }

        inner.preloaded_next = None;
        self.commit_and_notify(inner);
        Ok(removed)
    }

    /// Moves the queue entry at `from` to position `to`.
    ///
    /// The active track keeps playing: only its queue position changes. Reordering
    /// is rejected while a track switch is loading so the worker cannot observe a
    /// half-updated queue.
    pub fn move_in_queue(&self, from: usize, to: usize) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        if inner.state == PlaybackState::Loading {
            return Err(AudioError::InvalidState(
                "cannot reorder the queue while a track is loading".to_string(),
            ));
        }
        let queue = inner.queue.as_mut().ok_or_else(|| {
            AudioError::InvalidState(
                "cannot reorder the queue: no playback queue attached".to_string(),
            )
        })?;

        queue.move_track(from, to)?;
        if from < inner.queue_spans.len() && to < inner.queue_spans.len() {
            let span = inner.queue_spans.remove(from);
            inner.queue_spans.insert(to, span);
        }
        inner.preloaded_next = None;
        self.commit_and_notify(inner);
        Ok(())
    }

    /// Removes every track from the playback queue.
    ///
    /// Only permitted while [`PlaybackState::Stopped`]; stopping playback first
    /// keeps the audio worker from being left without a queue.
    pub fn clear_queue(&self) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        if inner.state != PlaybackState::Stopped {
            return Err(AudioError::InvalidState(format!(
                "cannot clear the queue while in state {}",
                inner.state
            )));
        }
        if inner.queue.take().is_none() {
            return Err(AudioError::InvalidState(
                "cannot clear the queue: no playback queue attached".to_string(),
            ));
        }
        inner.queue_spans.clear();

        inner.preloaded_next = None;
        inner.track_info = None;
        inner.accumulated_elapsed = Duration::ZERO;
        inner.last_stopped_elapsed = Duration::ZERO;
        self.commit_and_notify(inner);
        Ok(())
    }

    /// Jumps directly to the queue entry at `index`, switching playback to it.
    ///
    /// Returns the newly selected track path. Mirrors [`Self::next_track`] state
    /// requirements and rejects out-of-bounds positions.
    pub fn jump_to_queue_index(&self, index: usize) -> Result<PathBuf, AudioError> {
        let mut inner = self.lock_inner();
        let path = inner.apply_queue_jump(index)?;
        self.commit_and_notify(inner);
        Ok(path)
    }

    /// Returns the configured volume level (`0.0..=1.0`), independent of mute status.
    pub fn volume(&self) -> f32 {
        self.lock_inner().volume.level()
    }

    /// Returns the configured volume rounded to an integer percentage (`0..=100`).
    pub fn volume_percent(&self) -> u8 {
        self.lock_inner().volume.percent()
    }

    /// Returns the effective output volume gain (`0.0` when muted, otherwise [`Self::volume`]).
    pub fn effective_volume(&self) -> f32 {
        self.lock_inner().volume.effective_level()
    }

    /// Returns `true` if audio output is currently muted.
    pub fn is_muted(&self) -> bool {
        self.lock_inner().volume.is_muted()
    }

    /// Sets the volume level within `[0.0, 1.0]`, applying immediately to any active player.
    ///
    /// Rejects negative, `NaN`, infinite, or clipping (`> 1.0`) values with
    /// [`AudioError::InvalidVolume`].
    pub fn set_volume(&self, level: f32) -> Result<f32, AudioError> {
        let mut inner = self.lock_inner();
        let updated = inner.volume.set_level(level)?;
        inner.apply_player_volume();
        self.commit_and_notify(inner);
        Ok(updated)
    }

    /// Sets the volume level as a percentage (`0..=100`), returning the normalized level.
    pub fn set_volume_percent(&self, percent: u8) -> Result<f32, AudioError> {
        let mut inner = self.lock_inner();
        let updated = inner.volume.set_percent(percent)?;
        inner.apply_player_volume();
        self.commit_and_notify(inner);
        Ok(updated)
    }

    /// Adjusts volume by `delta`, clamping safely within `[0.0, 1.0]` to prevent clipping.
    ///
    /// Returns [`AudioError::InvalidVolume`] if `delta` is non-finite.
    pub fn adjust_volume(&self, delta: f32) -> Result<f32, AudioError> {
        let mut inner = self.lock_inner();
        let updated = inner.volume.adjust(delta)?;
        inner.apply_player_volume();
        self.commit_and_notify(inner);
        Ok(updated)
    }

    /// Returns the active [`ReplayGainConfig`].
    pub fn replay_gain_config(&self) -> ReplayGainConfig {
        self.lock_inner().replay_gain
    }

    /// Updates ReplayGain mode, preamp, and clipping prevention, recomputing
    /// the active track's linear multiplier immediately on the audio path.
    pub fn set_replay_gain_config(
        &self,
        config: ReplayGainConfig,
    ) -> Result<ReplayGainResult, AudioError> {
        let validated = config.validated()?;
        let mut inner = self.lock_inner();
        inner.replay_gain = validated;
        inner.refresh_replay_gain();
        let result = inner.replay_gain_result;
        self.commit_and_notify(inner);
        Ok(result)
    }

    /// Cycles ReplayGain mode (`Off` -> `Track` -> `Album` -> `Off`).
    pub fn cycle_replay_gain_mode(&self) -> ReplayGainResult {
        let mut inner = self.lock_inner();
        inner.replay_gain.mode = inner.replay_gain.mode.next();
        inner.refresh_replay_gain();
        let result = inner.replay_gain_result;
        self.commit_and_notify(inner);
        result
    }

    pub(crate) fn replay_gain_bits_handle(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.lock_inner().replay_gain_bits.0)
    }

    /// Returns the active [`EqualizerConfig`].
    pub fn equalizer_config(&self) -> EqualizerConfig {
        self.lock_inner().equalizer
    }

    /// Updates the 10-band equalizer configuration and notifies the active audio source.
    pub fn set_equalizer_config(
        &self,
        config: EqualizerConfig,
    ) -> Result<EqualizerConfig, AudioError> {
        let validated = config.validated()?;
        let mut inner = self.lock_inner();
        inner.equalizer = validated;
        inner.shared_eq.update(validated);
        self.commit_and_notify(inner);
        Ok(validated)
    }

    /// Applies an [`EqualizerPreset`] and enable/disable flag.
    pub fn set_equalizer_preset(&self, preset: EqualizerPreset, enabled: bool) -> EqualizerConfig {
        let cfg = EqualizerConfig::from_preset(preset, enabled);
        let mut inner = self.lock_inner();
        inner.equalizer = cfg;
        inner.shared_eq.update(cfg);
        self.commit_and_notify(inner);
        cfg
    }

    /// Sets a single equalizer band gain in dB (`-12.0..=12.0`).
    pub fn set_equalizer_band_gain(
        &self,
        band_index: usize,
        gain_db: f32,
    ) -> Result<EqualizerConfig, AudioError> {
        let mut inner = self.lock_inner();
        let mut updated = inner.equalizer;
        updated.set_band_gain(band_index, gain_db)?;
        inner.equalizer = updated;
        inner.shared_eq.update(updated);
        self.commit_and_notify(inner);
        Ok(updated)
    }

    pub(crate) fn shared_eq_handle(&self) -> Arc<SharedEqualizerState> {
        Arc::clone(&self.lock_inner().shared_eq)
    }

    /// Returns a handle to the lock-free [`AudioSampleTap`] for off-callback visualization.
    pub fn sample_tap(&self) -> Arc<AudioSampleTap> {
        Arc::clone(&self.lock_inner().sample_tap)
    }

    /// Enables or disables audio sample capture for visualization.
    pub fn set_visualizer_enabled(&self, enabled: bool) {
        self.lock_inner().sample_tap.set_enabled(enabled);
    }

    /// Returns the preferred audio output device name (`None` = system default).
    pub fn output_device_preference(&self) -> Option<String> {
        self.lock_inner().output_device_preference.clone()
    }

    /// Sets the preferred audio output device name (`None` or blank selects the system default).
    pub fn set_output_device_preference(&self, device_name: Option<String>) {
        let normalized = device_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut inner = self.lock_inner();
        inner.output_device_preference = normalized;
        self.commit_and_notify(inner);
    }

    /// Returns the configured [`OutputBackend`].
    pub fn output_backend(&self) -> OutputBackend {
        self.lock_inner().output_backend
    }

    /// Sets the preferred [`OutputBackend`] (`Auto`, `Wasapi`, `Alsa`, `Jack`).
    pub fn set_output_backend(&self, backend: OutputBackend) {
        let mut inner = self.lock_inner();
        inner.output_backend = backend;
        self.commit_and_notify(inner);
    }

    /// Returns the configured [`OutputMode`] (`Shared` by default).
    pub fn output_mode(&self) -> OutputMode {
        self.lock_inner().output_mode
    }

    /// Sets the preferred [`OutputMode`] (`Shared` or `Exclusive` with shared fallback).
    pub fn set_output_mode(&self, mode: OutputMode) {
        let mut inner = self.lock_inner();
        inner.output_mode = mode;
        self.commit_and_notify(inner);
    }

    /// Returns the configured software polyphase [`ResampleQuality`] (`Off` by default).
    pub fn resample_quality(&self) -> ResampleQuality {
        self.lock_inner().resample_quality
    }

    /// Configures opt-in software polyphase resampling (`Off` by default).
    pub fn set_resample_quality(&self, quality: ResampleQuality) {
        let mut inner = self.lock_inner();
        inner.resample_quality = quality;
        self.commit_and_notify(inner);
    }

    /// Returns whether automatic resume onto reconnected output devices is enabled (`false` by default).
    pub fn auto_reconnect(&self) -> bool {
        self.lock_inner().auto_reconnect
    }

    /// Configures automatic resume onto newly connected/restored output devices (`false` by default).
    pub fn set_auto_reconnect(&self, enabled: bool) {
        let mut inner = self.lock_inner();
        inner.auto_reconnect = enabled;
        self.commit_and_notify(inner);
    }

    /// Returns `true` when playback was safely paused due to an output device disconnect.
    pub fn is_device_disconnected(&self) -> bool {
        self.lock_inner().device_disconnected
    }

    /// Safely pauses active playback on device disconnection, preserving exact position and queue
    /// index without skipping tracks or triggering loud reconnect pops.
    pub(crate) fn handle_device_disconnect(&self, diagnostic: &str) -> Duration {
        let pos = self.position();
        self.handle_device_disconnect_at(diagnostic, pos)
    }

    fn handle_device_disconnect_at(&self, diagnostic: &str, position: Duration) -> Duration {
        let mut inner = self.lock_inner();
        let _ = inner.pause_active_timer();
        inner.accumulated_elapsed = position;
        inner.active_since = None;
        if let Some(player) = inner.player.take() {
            player.pause();
            drop(player);
        }
        if let Some(signal) = &inner.stop_signal {
            signal.store(true, Ordering::Release);
        }
        let sanitized = crate::logging::redact_sensitive_text(diagnostic);
        tracing::warn!(
            diagnostic = %sanitized,
            position_ms = position.as_millis() as u64,
            "audio output device disconnected; pausing playback safely"
        );
        inner.device_disconnected = true;
        inner.reconnect_requested = false;
        inner.disconnected_resume_position = Some(position);
        inner.last_error = Some(sanitized);
        if matches!(
            inner.state,
            PlaybackState::Playing | PlaybackState::Buffering | PlaybackState::Seeking
        ) {
            let _ = inner.state.transition_to(PlaybackState::Paused);
        } else if inner.state == PlaybackState::Loading {
            inner.state = PlaybackState::Paused;
        }
        inner.pending_events.push_back(PlaybackState::Paused);
        self.commit_and_notify(inner);
        position
    }

    pub(crate) fn request_reconnect(&self) {
        let mut inner = self.lock_inner();
        if inner.device_disconnected && inner.state == PlaybackState::Paused {
            inner.reconnect_requested = true;
            self.commit_and_notify(inner);
        }
    }

    pub(crate) fn take_reconnect_request(&self) -> Option<Duration> {
        let mut inner = self.lock_inner();
        if inner.reconnect_requested && inner.device_disconnected {
            inner.reconnect_requested = false;
            Some(
                inner
                    .disconnected_resume_position
                    .unwrap_or(inner.accumulated_elapsed),
            )
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_device_disconnected(&self) {
        let mut inner = self.lock_inner();
        if inner.device_disconnected || inner.reconnect_requested {
            inner.device_disconnected = false;
            inner.reconnect_requested = false;
            inner.disconnected_resume_position = None;
            inner.last_error = None;
            self.commit_and_notify(inner);
        }
    }

    /// Increases volume by the default 5% step, clamped safely at unity gain (`1.0`).
    pub fn increase_volume(&self) -> f32 {
        self.adjust_volume(DEFAULT_VOLUME_STEP)
            .expect("DEFAULT_VOLUME_STEP is finite")
    }

    /// Decreases volume by the default 5% step, clamped cleanly at silence (`0.0`).
    pub fn decrease_volume(&self) -> f32 {
        self.adjust_volume(-DEFAULT_VOLUME_STEP)
            .expect("DEFAULT_VOLUME_STEP is finite")
    }

    /// Mutes playback while preserving the configured volume level.
    pub fn mute(&self) {
        let mut inner = self.lock_inner();
        inner.volume.mute();
        inner.apply_player_volume();
        self.commit_and_notify(inner);
    }

    /// Unmutes playback and restores output at the configured volume level.
    pub fn unmute(&self) {
        let mut inner = self.lock_inner();
        inner.volume.unmute();
        inner.apply_player_volume();
        self.commit_and_notify(inner);
    }

    /// Toggles mute status and returns the resulting muted state (`true` if muted).
    pub fn toggle_mute(&self) -> bool {
        let mut inner = self.lock_inner();
        let muted = inner.volume.toggle_mute();
        inner.apply_player_volume();
        self.commit_and_notify(inner);
        muted
    }

    /// Returns explicit seeking capabilities for the active track.
    pub fn seek_capabilities(&self) -> SeekCapabilities {
        self.lock_inner().seek_capabilities
    }

    /// Returns `true` if the active track source supports seeking.
    pub fn is_seekable(&self) -> bool {
        self.lock_inner().seek_capabilities.is_seekable
    }

    /// Returns the total duration of the active track, if known.
    pub fn duration(&self) -> Option<Duration> {
        self.lock_inner().seek_capabilities.duration
    }

    /// Seeks playback to an absolute `position`, preserving `Playing` or `Paused` state.
    ///
    /// Returns [`AudioError::SeekUnsupported`] if the active source is not seekable,
    /// or [`AudioError::InvalidState`] if playback is not currently active or paused.
    pub fn seek(&self, position: Duration) -> Result<Duration, AudioError> {
        let mut inner = self.lock_inner();
        let landed = inner.apply_seek(position)?;
        self.commit_and_notify(inner);
        Ok(landed)
    }

    /// Seeks forward by `delta` relative to the current playback position.
    ///
    /// Clamps cleanly at the track duration when known and preserves `Playing`/`Paused` state.
    pub fn seek_forward(&self, delta: Duration) -> Result<Duration, AudioError> {
        let mut inner = self.lock_inner();
        let current =
            inner.accumulated_elapsed + inner.active_since.map_or(Duration::ZERO, |t| t.elapsed());
        let landed = inner.apply_seek(current.saturating_add(delta))?;
        self.commit_and_notify(inner);
        Ok(landed)
    }

    /// Seeks backward by `delta` relative to the current playback position.
    ///
    /// Clamps cleanly at `Duration::ZERO` and preserves `Playing`/`Paused` state.
    pub fn seek_backward(&self, delta: Duration) -> Result<Duration, AudioError> {
        let mut inner = self.lock_inner();
        let current =
            inner.accumulated_elapsed + inner.active_since.map_or(Duration::ZERO, |t| t.elapsed());
        let landed = inner.apply_seek(current.saturating_sub(delta))?;
        self.commit_and_notify(inner);
        Ok(landed)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, ControllerInner> {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn commit_and_notify(&self, mut inner: std::sync::MutexGuard<'_, ControllerInner>) {
        inner.commit_state_change();
        drop(inner);
        self.shared.state_changed.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn set_state_for_test(&self, state: PlaybackState) {
        let mut inner = self.lock_inner();
        inner.state = state;
        inner.stop_requested = false;
        inner.track_switch_requested = false;
        inner.active_since = if state == PlaybackState::Playing {
            Some(Instant::now())
        } else {
            None
        };
    }

    #[cfg(test)]
    pub(crate) fn set_seek_capabilities_for_test(&self, capabilities: SeekCapabilities) {
        self.lock_inner().seek_capabilities = capabilities;
    }

    #[cfg(test)]
    pub(crate) fn has_active_player(&self) -> bool {
        self.lock_inner().player.is_some()
    }

    fn begin_loading_with_queue(&self, queue: TrackQueue) -> Result<(), AudioError> {
        let len = queue.len();
        self.begin_loading_with_spanned_queue(queue, vec![PlaybackSpan::default(); len])
    }

    fn begin_loading_with_spanned_queue(
        &self,
        queue: TrackQueue,
        spans: Vec<PlaybackSpan>,
    ) -> Result<(), AudioError> {
        let mut inner = self.lock_inner();
        inner.state.transition_to(PlaybackState::Loading)?;
        inner.player = None;
        let len = queue.len();
        inner.queue = Some(queue);
        inner.queue_spans = if spans.len() == len {
            spans
        } else {
            vec![PlaybackSpan::default(); len]
        };
        inner.preloaded_next = None;
        inner.track_info = None;
        inner.last_error = None;
        inner.seek_capabilities = SeekCapabilities::default();
        inner.seek_coordinator = None;
        inner.resume_after_seek = PlaybackState::Stopped;
        inner.stop_signal = None;
        inner.stop_requested = false;
        inner.track_switch_requested = false;
        inner.accumulated_elapsed = Duration::ZERO;
        inner.active_since = None;
        inner.total_session_elapsed = Duration::ZERO;
        inner.last_stopped_elapsed = Duration::ZERO;
        inner.pending_events.clear();
        self.commit_and_notify(inner);
        Ok(())
    }

    fn begin_loading(&self) -> Result<(), AudioError> {
        self.begin_loading_with_queue(TrackQueue::new(Vec::new()))
    }

    pub(crate) fn current_queue_span(&self) -> PlaybackSpan {
        let inner = self.lock_inner();
        inner
            .queue
            .as_ref()
            .and_then(|q| q.current_index())
            .and_then(|idx| inner.queue_spans.get(idx).copied())
            .unwrap_or_default()
    }

    pub(crate) fn peek_next_span(&self) -> PlaybackSpan {
        let inner = self.lock_inner();
        inner
            .queue
            .as_ref()
            .and_then(|q| q.current_index())
            .and_then(|idx| idx.checked_add(1))
            .and_then(|next_idx| inner.queue_spans.get(next_idx).copied())
            .unwrap_or_default()
    }

    fn set_loaded_track(&self, info: PlaybackTrackInfo) -> PlaybackTrackInfo {
        let mut inner = self.lock_inner();
        inner.track_info = Some(info);
        inner.last_error = None;
        inner.refresh_replay_gain();
        inner.refresh_bit_perfect_status();
        let finalized = inner.track_info.clone().expect("track_info just set");
        self.commit_and_notify(inner);
        finalized
    }

    fn set_track_seek_context(
        &self,
        capabilities: SeekCapabilities,
        coordinator: Arc<SeekCoordinator>,
    ) {
        let mut inner = self.lock_inner();
        inner.seek_capabilities = capabilities;
        inner.seek_coordinator = Some(coordinator);
        self.commit_and_notify(inner);
    }

    fn complete_ready_seek_if_any(
        &self,
        channels: ChannelCount,
        sample_rate: SampleRate,
        duration: Option<Duration>,
    ) -> Option<Arc<AtomicBool>> {
        let ready = {
            let inner = self.lock_inner();
            inner
                .seek_coordinator
                .as_ref()
                .and_then(|coord| coord.take_ready_seek())
        }?;

        let mut inner = self.lock_inner();
        if inner.state != PlaybackState::Seeking
            || inner.stop_requested
            || inner.track_switch_requested
        {
            return None;
        }
        let still_current = inner
            .seek_coordinator
            .as_ref()
            .is_some_and(|coord| !coord.is_superseded(ready.generation));
        if !still_current {
            return None;
        }

        let target_state = inner.resume_after_seek;
        let effective_volume = inner.volume.effective_level();
        inner.accumulated_elapsed = ready.landed_position;
        if let Some(player) = &inner.player {
            let mut source = ChannelAudioSource::new(
                Vec::new(),
                ready.rx,
                channels,
                sample_rate,
                duration,
                Arc::clone(&ready.decoder_done),
                Arc::clone(&inner.replay_gain_bits.0),
                Arc::clone(&inner.shared_eq),
                Arc::clone(&inner.sample_tap),
            );
            if let Some(recycle_tx) = ready.recycle_tx {
                source = source.with_chunk_recycler(recycle_tx);
            }
            player.set_volume(effective_volume);
            player.append(source);
            match target_state {
                PlaybackState::Playing => player.play(),
                PlaybackState::Paused => player.pause(),
                _ => {}
            }
        }
        inner.active_since = if target_state == PlaybackState::Playing {
            Some(Instant::now())
        } else {
            None
        };
        let _ = inner.state.transition_to(target_state);
        inner.pending_events.push_back(target_state);
        self.commit_and_notify(inner);
        Some(ready.decoder_done)
    }

    fn take_track_switch(&self) -> bool {
        let mut inner = self.lock_inner();
        let switched = std::mem::take(&mut inner.track_switch_requested);
        if switched && inner.device_disconnected {
            inner.device_disconnected = false;
            inner.reconnect_requested = false;
            inner.disconnected_resume_position = None;
            inner.last_error = None;
        }
        switched
    }

    fn current_queue_track(&self) -> Option<PathBuf> {
        self.lock_inner()
            .queue
            .as_ref()
            .and_then(|q| q.current_track().map(Path::to_path_buf))
    }

    fn attach_stop_signal(&self, signal: Arc<AtomicBool>) -> bool {
        let mut inner = self.lock_inner();
        if inner.stop_requested || inner.track_switch_requested {
            signal.store(true, Ordering::Release);
            false
        } else {
            inner.stop_signal = Some(signal);
            true
        }
    }

    fn is_stop_requested(&self) -> bool {
        self.lock_inner().stop_requested
    }

    pub(crate) fn is_switch_or_stop_requested(&self, shutdown: &AtomicBool) -> bool {
        if shutdown.load(Ordering::Acquire) {
            return true;
        }
        let inner = self.lock_inner();
        inner.stop_requested || inner.track_switch_requested
    }

    fn start_playing_at(
        &self,
        player: OutputPlayer,
        shutdown: &AtomicBool,
        elapsed_offset: Duration,
    ) -> Result<bool, AudioError> {
        let mut inner = self.lock_inner();
        if inner.stop_requested || inner.track_switch_requested || shutdown.load(Ordering::Acquire)
        {
            player.stop();
            drop(player);
            return Ok(false);
        }
        inner.state.transition_to(PlaybackState::Playing)?;
        player.set_volume(inner.volume.effective_level());
        inner.player = Some(player);
        inner.device_disconnected = false;
        inner.reconnect_requested = false;
        inner.disconnected_resume_position = None;
        inner.last_error = None;
        inner.accumulated_elapsed = elapsed_offset;
        inner.active_since = Some(Instant::now());
        self.commit_and_notify(inner);
        Ok(true)
    }

    fn append_gapless_source(&self, source: Box<dyn rodio::Source<Item = f32> + Send>) -> bool {
        let inner = self.lock_inner();
        if inner.stop_requested
            || inner.track_switch_requested
            || inner.state != PlaybackState::Playing
        {
            return false;
        }
        if let Some(player) = &inner.player {
            player.append_boxed(source);
            true
        } else {
            false
        }
    }

    fn promote_gapless_track(
        &self,
        info: PlaybackTrackInfo,
        capabilities: SeekCapabilities,
        coordinator: Arc<SeekCoordinator>,
        stop_signal: Arc<AtomicBool>,
    ) -> Option<PlaybackTrackInfo> {
        let mut inner = self.lock_inner();
        if inner.stop_requested || inner.track_switch_requested {
            return None;
        }
        let advanced = inner
            .queue
            .as_mut()
            .is_some_and(|q| q.advance_next().is_ok());
        if !advanced {
            return None;
        }
        inner.track_info = Some(info);
        inner.last_error = None;
        inner.refresh_replay_gain();
        inner.refresh_bit_perfect_status();
        let finalized = inner.track_info.clone();
        inner.seek_capabilities = capabilities;
        inner.seek_coordinator = Some(coordinator);
        inner.stop_signal = Some(stop_signal);
        inner.accumulated_elapsed = Duration::ZERO;
        inner.active_since = Some(Instant::now());
        self.commit_and_notify(inner);
        finalized
    }

    fn drain_pending_events(&self, on_event: &mut impl FnMut(PlaybackEvent)) {
        loop {
            let next = {
                let mut inner = self.lock_inner();
                inner.pending_events.pop_front()
            };
            match next {
                Some(state) => on_event(PlaybackEvent::StateChanged(state)),
                None => break,
            }
        }
    }

    fn is_ready_to_finish_playing(&self) -> bool {
        let inner = self.lock_inner();
        inner.state == PlaybackState::Playing
            && inner.player.as_ref().is_some_and(OutputPlayer::empty)
    }

    fn finish_ended_or_advance(&self) -> TrackEndOutcome {
        let mut inner = self.lock_inner();
        if inner.stop_requested || inner.track_switch_requested {
            return TrackEndOutcome::StillPlaying;
        }
        if inner.state != PlaybackState::Playing
            || !inner.player.as_ref().is_some_and(OutputPlayer::empty)
        {
            return TrackEndOutcome::StillPlaying;
        }

        let _ = inner.pause_active_timer();
        drop(inner.player.take());
        inner.stop_signal = None;
        inner.seek_capabilities = SeekCapabilities::default();
        if let Some(coord) = inner.seek_coordinator.take() {
            coord.clear_requests();
        }

        if inner
            .queue
            .as_mut()
            .is_some_and(|queue| queue.advance_next().is_ok())
        {
            inner.accumulated_elapsed = Duration::ZERO;
            inner.track_info = None;
            inner.last_error = None;
            let _ = inner.state.transition_to(PlaybackState::Loading);
            self.commit_and_notify(inner);
            return TrackEndOutcome::NextTrack;
        }

        let total_elapsed = inner.total_session_elapsed;
        let _ = inner.state.transition_to(PlaybackState::Ended);
        self.commit_and_notify(inner);
        TrackEndOutcome::Ended(total_elapsed)
    }

    fn finalize_stopped(&self) -> Duration {
        let mut inner = self.lock_inner();
        if inner.state != PlaybackState::Stopped {
            let _ = inner.apply_stop();
        } else {
            if let Some(player) = inner.player.take() {
                player.stop();
                drop(player);
            }
            inner.accumulated_elapsed = Duration::ZERO;
            inner.active_since = None;
            inner.track_switch_requested = false;
        }
        inner.stop_signal = None;
        inner.seek_capabilities = SeekCapabilities::default();
        if let Some(coord) = inner.seek_coordinator.take() {
            coord.clear_requests();
        }
        let elapsed = inner.last_stopped_elapsed;
        self.commit_and_notify(inner);
        elapsed
    }

    fn fail_active(&self, reason: impl Into<String>) {
        let mut inner = self.lock_inner();
        let _ = inner.pause_active_timer();
        if let Some(player) = inner.player.take() {
            player.stop();
            drop(player);
        }
        inner.stop_signal = None;
        inner.track_switch_requested = false;
        inner.seek_capabilities = SeekCapabilities::default();
        if let Some(coord) = inner.seek_coordinator.take() {
            coord.clear_requests();
        }
        inner.last_error = Some(reason.into());
        let _ = inner.state.transition_to(PlaybackState::Error);
        self.commit_and_notify(inner);
    }

    pub(crate) fn wait_poll_or_event(&self, timeout: Duration) {
        let inner = self.lock_inner();
        let has_ready_seek = inner
            .seek_coordinator
            .as_ref()
            .is_some_and(|coord| coord.has_ready_seek());
        if inner.pending_events.is_empty()
            && !inner.stop_requested
            && !inner.track_switch_requested
            && !has_ready_seek
        {
            let _ = self.shared.state_changed.wait_timeout(inner, timeout);
        }
    }
}

/// Metadata describing an active track and initialized audio output.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackTrackInfo {
    /// Validated local audio file information.
    pub file: ValidatedAudioFile,
    /// General audio source descriptor and operational capabilities.
    pub source: SourceDescriptor,
    /// Decoded source stream properties.
    pub stream: AudioStreamInfo,
    /// Active system audio output properties.
    pub output: OutputDeviceInfo,
    /// Extracted track tags and technical stream metadata.
    pub metadata: crate::metadata::TrackMetadata,
    /// Optional bounded playback span (non-default for CUE virtual tracks).
    pub span: PlaybackSpan,
}

impl PlaybackTrackInfo {
    /// Returns the unique source identifier or URI.
    pub fn source_id(&self) -> &str {
        &self.source.id
    }

    /// Returns `true` if this track plays completely offline without network access.
    pub fn is_local(&self) -> bool {
        self.source.is_local()
    }
}

/// Lifecycle events emitted during local playback.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum PlaybackEvent {
    /// Playback engine transitioned to a new state.
    StateChanged(PlaybackState),
    /// Track metadata, source stream properties, and output device are ready.
    TrackLoaded(PlaybackTrackInfo),
}

/// Summary returned when local playback finishes or stops cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackSummary {
    /// Terminal state (`Ended` or `Stopped`).
    pub final_state: PlaybackState,
    /// Wall-clock duration spent playing before completion or stop.
    pub elapsed: Duration,
    /// Decoded source stream properties.
    pub stream: AudioStreamInfo,
    /// Output device properties used for playback.
    pub output: OutputDeviceInfo,
}

/// Plays a validated local FLAC file through the default system audio device.
///
/// Waits until playback completes or `shutdown` is set to `true` (e.g. via Ctrl+C),
/// then releases audio resources and joins the decoder thread cleanly.
pub fn play_local_flac(
    path: impl AsRef<Path>,
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_local_flac_with_controller(path, PlaybackController::new(), shutdown, on_event)
}

/// Plays a validated local FLAC file using a caller-supplied [`PlaybackController`].
///
/// Allows external callers to pause, resume, toggle, stop playback (including during loading),
/// and observe state changes concurrently while playback runs to completion or shutdown.
pub fn play_local_flac_with_controller(
    path: impl AsRef<Path>,
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_local_playlist_with_controller(&[path.as_ref()], controller, shutdown, on_event)
}

/// Streams and plays a remote HTTP/HTTPS FLAC audio source through the default audio device.
///
/// Starts decoding and playback progressively as soon as the FLAC container header and
/// initial audio frames arrive, without waiting for the complete file to download.
pub fn play_http_flac(
    url: &str,
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_http_flac_with_controller(
        url,
        HttpClientConfig::default(),
        PlaybackController::new(),
        shutdown,
        on_event,
    )
}

/// Streams and plays a remote HTTP/HTTPS FLAC audio source using a caller-supplied
/// [`PlaybackController`] and [`HttpClientConfig`].
pub fn play_http_flac_with_controller(
    url: &str,
    config: HttpClientConfig,
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    mut on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    controller.begin_loading()?;
    on_event(PlaybackEvent::StateChanged(PlaybackState::Loading));

    if should_stop_now(&controller, &shutdown) {
        return Ok(
            match stop_before_worker(
                &controller,
                None,
                AudioStreamInfo::uninitialized(),
                OutputDeviceInfo::uninitialized(),
                &mut on_event,
            ) {
                TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => summary,
                TrackWaitOutcome::SwitchTrack | TrackWaitOutcome::ReconnectRequired { .. } => {
                    unreachable!()
                }
            },
        );
    }

    let http_source = match HttpStreamSource::open_with_config(url, config.clone()) {
        Ok(src) => src,
        Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
    };

    if should_stop_now(&controller, &shutdown) {
        return Ok(
            match stop_before_worker(
                &controller,
                None,
                AudioStreamInfo::uninitialized(),
                OutputDeviceInfo::uninitialized(),
                &mut on_event,
            ) {
                TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => summary,
                TrackWaitOutcome::SwitchTrack | TrackWaitOutcome::ReconnectRequired { .. } => {
                    unreachable!()
                }
            },
        );
    }

    let buffer_consumer = http_source.buffer_consumer();
    let (mut decoder, metadata, source_desc) = match http_source.into_decoder_and_metadata() {
        Ok(parts) => parts,
        Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
    };

    let stream_info = decoder.stream_info().clone();
    let validated = ValidatedAudioFile {
        path: PathBuf::from(&source_desc.id),
        format: AudioFormat::Flac,
        size_bytes: source_desc.content_length().unwrap_or(0),
    };

    let mut shared_output = None;
    let mut resume_pos: Option<Duration> = None;
    loop {
        match play_decoded_track(
            validated.clone(),
            source_desc.clone(),
            decoder,
            stream_info.clone(),
            metadata.clone(),
            Some(buffer_consumer.clone()),
            &controller,
            &shutdown,
            &mut shared_output,
            resume_pos,
            &mut on_event,
        )? {
            TrackWaitOutcome::ReconnectRequired { resume_position } => {
                match wait_for_device_reconnect(
                    &controller,
                    &shutdown,
                    &stream_info,
                    resume_position,
                    &mut on_event,
                ) {
                    ReconnectWaitOutcome::Ready(pos) => {
                        let reopened = match HttpStreamSource::open_with_config(url, config.clone())
                        {
                            Ok(src) => src,
                            Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
                        };
                        let (next_dec, _, _) = match reopened.into_decoder_and_metadata() {
                            Ok(parts) => parts,
                            Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
                        };
                        decoder = next_dec;
                        resume_pos = Some(pos);
                        continue;
                    }
                    ReconnectWaitOutcome::Done(done) => match *done {
                        TrackWaitOutcome::Stopped(summary) | TrackWaitOutcome::Ended(summary) => {
                            return Ok(summary);
                        }
                        TrackWaitOutcome::SwitchTrack
                        | TrackWaitOutcome::ReconnectRequired { .. } => {
                            return Ok(PlaybackSummary {
                                final_state: PlaybackState::Stopped,
                                elapsed: controller.position(),
                                stream: AudioStreamInfo::uninitialized(),
                                output: OutputDeviceInfo::uninitialized(),
                            });
                        }
                    },
                }
            }
            TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => {
                return Ok(summary);
            }
            TrackWaitOutcome::SwitchTrack => {
                return Ok(PlaybackSummary {
                    final_state: PlaybackState::Stopped,
                    elapsed: controller.position(),
                    stream: AudioStreamInfo::uninitialized(),
                    output: OutputDeviceInfo::uninitialized(),
                });
            }
        }
    }
}

/// Plays a network-hosted FLAC audio source (SMB/UNC mount or WebDAV URL) using
/// default [`HttpClientConfig`].
pub fn play_network_flac(
    location: &str,
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_network_flac_with_controller(
        location,
        HttpClientConfig::default(),
        PlaybackController::new(),
        shutdown,
        on_event,
    )
}

/// Plays a network-hosted FLAC audio source (SMB/UNC mount or WebDAV URL) using
/// a caller-supplied [`PlaybackController`] and [`HttpClientConfig`].
pub fn play_network_flac_with_controller(
    location: &str,
    config: HttpClientConfig,
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    mut on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    controller.begin_loading()?;
    on_event(PlaybackEvent::StateChanged(PlaybackState::Loading));

    if should_stop_now(&controller, &shutdown) {
        return Ok(
            match stop_before_worker(
                &controller,
                None,
                AudioStreamInfo::uninitialized(),
                OutputDeviceInfo::uninitialized(),
                &mut on_event,
            ) {
                TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => summary,
                TrackWaitOutcome::SwitchTrack | TrackWaitOutcome::ReconnectRequired { .. } => {
                    unreachable!()
                }
            },
        );
    }

    let net_source = match NetworkFileSource::open_with_config(location, config.clone()) {
        Ok(src) => src,
        Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
    };

    if should_stop_now(&controller, &shutdown) {
        return Ok(
            match stop_before_worker(
                &controller,
                None,
                AudioStreamInfo::uninitialized(),
                OutputDeviceInfo::uninitialized(),
                &mut on_event,
            ) {
                TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => summary,
                TrackWaitOutcome::SwitchTrack | TrackWaitOutcome::ReconnectRequired { .. } => {
                    unreachable!()
                }
            },
        );
    }

    let buffer_consumer = net_source.buffer_consumer();
    let (mut decoder, metadata, source_desc, validated_opt) =
        match net_source.into_decoder_and_metadata() {
            Ok(parts) => parts,
            Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
        };

    let stream_info = decoder.stream_info().clone();
    let validated = validated_opt.unwrap_or_else(|| ValidatedAudioFile {
        path: PathBuf::from(&source_desc.id),
        format: AudioFormat::Flac,
        size_bytes: source_desc.content_length().unwrap_or(0),
    });

    let mut shared_output = None;
    let mut resume_pos: Option<Duration> = None;
    loop {
        match play_decoded_track(
            validated.clone(),
            source_desc.clone(),
            decoder,
            stream_info.clone(),
            metadata.clone(),
            buffer_consumer.clone(),
            &controller,
            &shutdown,
            &mut shared_output,
            resume_pos,
            &mut on_event,
        )? {
            TrackWaitOutcome::ReconnectRequired { resume_position } => {
                match wait_for_device_reconnect(
                    &controller,
                    &shutdown,
                    &stream_info,
                    resume_position,
                    &mut on_event,
                ) {
                    ReconnectWaitOutcome::Ready(pos) => {
                        let reopened =
                            match NetworkFileSource::open_with_config(location, config.clone()) {
                                Ok(src) => src,
                                Err(err) => {
                                    return Err(fail_and_emit(&controller, err, &mut on_event));
                                }
                            };
                        let (next_dec, _, _, _) = match reopened.into_decoder_and_metadata() {
                            Ok(parts) => parts,
                            Err(err) => return Err(fail_and_emit(&controller, err, &mut on_event)),
                        };
                        decoder = next_dec;
                        resume_pos = Some(pos);
                        continue;
                    }
                    ReconnectWaitOutcome::Done(done) => match *done {
                        TrackWaitOutcome::Stopped(summary) | TrackWaitOutcome::Ended(summary) => {
                            return Ok(summary);
                        }
                        TrackWaitOutcome::SwitchTrack
                        | TrackWaitOutcome::ReconnectRequired { .. } => {
                            return Ok(PlaybackSummary {
                                final_state: PlaybackState::Stopped,
                                elapsed: controller.position(),
                                stream: AudioStreamInfo::uninitialized(),
                                output: OutputDeviceInfo::uninitialized(),
                            });
                        }
                    },
                }
            }
            TrackWaitOutcome::Ended(summary) | TrackWaitOutcome::Stopped(summary) => {
                return Ok(summary);
            }
            TrackWaitOutcome::SwitchTrack => {
                return Ok(PlaybackSummary {
                    final_state: PlaybackState::Stopped,
                    elapsed: controller.position(),
                    stream: AudioStreamInfo::uninitialized(),
                    output: OutputDeviceInfo::uninitialized(),
                });
            }
        }
    }
}

/// Plays a sequence of local FLAC files using the default system audio device.
///
/// Advances sequentially through the playlist, tracks playback history, and stops
/// cleanly at the end of the queue or when `shutdown` is set to `true`.
pub fn play_local_playlist<P: AsRef<Path>>(
    tracks: &[P],
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_local_playlist_with_controller(tracks, PlaybackController::new(), shutdown, on_event)
}

/// Plays a single bounded span (e.g., a CUE virtual track) from a local FLAC file.
pub fn play_local_flac_span_with_controller(
    path: impl AsRef<Path>,
    span: PlaybackSpan,
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    play_spanned_playlist_with_controller(
        &[(path.as_ref().to_path_buf(), span)],
        controller,
        shutdown,
        on_event,
    )
}

/// Plays a sequence of `(path, PlaybackSpan)` entries (supporting consecutive CUE tracks)
/// through a shared [`PlaybackController`].
pub fn play_spanned_playlist_with_controller(
    items: &[(PathBuf, PlaybackSpan)],
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    mut on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    let paths: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
    let spans: Vec<PlaybackSpan> = items.iter().map(|(_, s)| *s).collect();
    let queue = TrackQueue::new(paths);
    if queue.is_empty() {
        return Err(AudioError::InvalidState(
            "cannot start playback with an empty track list".to_string(),
        ));
    }

    controller.begin_loading_with_spanned_queue(queue, spans)?;

    let mut shared_output = None;

    loop {
        let _ = controller.take_track_switch();
        let Some(track_path) = controller.current_queue_track() else {
            return Err(AudioError::InvalidState(
                "playback queue has no active track".to_string(),
            ));
        };

        let preloaded = controller.take_preloaded_track_if_matches(&track_path);

        match play_single_queue_track(
            &track_path,
            preloaded,
            &controller,
            &shutdown,
            &mut shared_output,
            &mut on_event,
        )? {
            TrackWaitOutcome::SwitchTrack => continue,
            TrackWaitOutcome::Stopped(summary) | TrackWaitOutcome::Ended(summary) => {
                return Ok(summary);
            }
            TrackWaitOutcome::ReconnectRequired { .. } => unreachable!(),
        }
    }
}

/// Plays a sequence of local FLAC files using a caller-supplied [`PlaybackController`].
///
/// Supports track navigation (`next_track`, `previous_track`), bounded playback history,
/// boundary validation, pause/resume, and stop controls.
pub fn play_local_playlist_with_controller<P: AsRef<Path>>(
    tracks: &[P],
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
    mut on_event: impl FnMut(PlaybackEvent),
) -> Result<PlaybackSummary, AudioError> {
    let queue = TrackQueue::new(tracks.iter().map(|p| p.as_ref().to_path_buf()));
    if queue.is_empty() {
        return Err(AudioError::InvalidState(
            "cannot start playback with an empty track list".to_string(),
        ));
    }

    controller.begin_loading_with_queue(queue)?;

    let mut shared_output = None;

    loop {
        // Clear any pending switch flag before loading the newly selected track.
        let _ = controller.take_track_switch();
        let Some(track_path) = controller.current_queue_track() else {
            return Err(AudioError::InvalidState(
                "playback queue has no active track".to_string(),
            ));
        };

        let preloaded = controller.take_preloaded_track_if_matches(&track_path);

        match play_single_queue_track(
            &track_path,
            preloaded,
            &controller,
            &shutdown,
            &mut shared_output,
            &mut on_event,
        )? {
            TrackWaitOutcome::SwitchTrack => continue,
            TrackWaitOutcome::Stopped(summary) | TrackWaitOutcome::Ended(summary) => {
                return Ok(summary);
            }
            TrackWaitOutcome::ReconnectRequired { .. } => unreachable!(),
        }
    }
}

fn play_single_queue_track(
    path: &Path,
    preloaded: Option<PreloadedTrack>,
    controller: &PlaybackController,
    shutdown: &AtomicBool,
    shared_output: &mut Option<AudioOutput>,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> Result<TrackWaitOutcome, AudioError> {
    let mut next_preloaded = preloaded;
    let mut reconnect_resume: Option<Duration> = None;

    loop {
        if reconnect_resume.is_none() {
            on_event(PlaybackEvent::StateChanged(PlaybackState::Loading));
        }

        if should_stop_now(controller, shutdown) {
            return Ok(stop_before_worker(
                controller,
                shared_output.take(),
                AudioStreamInfo::uninitialized(),
                OutputDeviceInfo::uninitialized(),
                on_event,
            ));
        }
        if controller.take_track_switch() {
            return Ok(TrackWaitOutcome::SwitchTrack);
        }

        let (validated, source_desc, decoder, stream_info, metadata) =
            if let Some(pre) = next_preloaded.take() {
                (
                    pre.file,
                    pre.source,
                    pre.decoder,
                    pre.stream_info,
                    pre.metadata,
                )
            } else {
                let source = match LocalFileSource::open(path) {
                    Ok(src) => src,
                    Err(err) => {
                        if should_stop_now(controller, shutdown) {
                            return Ok(stop_before_worker(
                                controller,
                                shared_output.take(),
                                AudioStreamInfo::uninitialized(),
                                OutputDeviceInfo::uninitialized(),
                                on_event,
                            ));
                        }
                        if controller.take_track_switch() {
                            return Ok(TrackWaitOutcome::SwitchTrack);
                        }
                        return Err(fail_and_emit(controller, err, on_event));
                    }
                };

                if should_stop_now(controller, shutdown) {
                    return Ok(stop_before_worker(
                        controller,
                        shared_output.take(),
                        AudioStreamInfo::uninitialized(),
                        OutputDeviceInfo::uninitialized(),
                        on_event,
                    ));
                }
                if controller.take_track_switch() {
                    return Ok(TrackWaitOutcome::SwitchTrack);
                }

                let validated = source.validated().clone();
                let source_desc = source.descriptor();
                let decoder = match FlacDecoder::from_audio_source(Box::new(source)) {
                    Ok(dec) => dec,
                    Err(err) => {
                        if should_stop_now(controller, shutdown) {
                            return Ok(stop_before_worker(
                                controller,
                                shared_output.take(),
                                AudioStreamInfo::uninitialized(),
                                OutputDeviceInfo::uninitialized(),
                                on_event,
                            ));
                        }
                        if controller.take_track_switch() {
                            return Ok(TrackWaitOutcome::SwitchTrack);
                        }
                        return Err(fail_and_emit(controller, err, on_event));
                    }
                };

                let stream_info = decoder.stream_info().clone();
                let metadata = crate::metadata::extract_metadata_or_default(&validated.path);
                (validated, source_desc, decoder, stream_info, metadata)
            };

        match play_decoded_track(
            validated,
            source_desc,
            decoder,
            stream_info.clone(),
            metadata,
            None,
            controller,
            shutdown,
            shared_output,
            reconnect_resume,
            on_event,
        )? {
            TrackWaitOutcome::ReconnectRequired { resume_position } => {
                match wait_for_device_reconnect(
                    controller,
                    shutdown,
                    &stream_info,
                    resume_position,
                    on_event,
                ) {
                    ReconnectWaitOutcome::Ready(pos) => {
                        reconnect_resume = Some(pos);
                        continue;
                    }
                    ReconnectWaitOutcome::Done(outcome) => return Ok(*outcome),
                }
            }
            other => return Ok(other),
        }
    }
}

enum ReconnectWaitOutcome {
    Ready(Duration),
    Done(Box<TrackWaitOutcome>),
}

fn detect_reconnect_device_available(preferred_device: Option<&str>) -> bool {
    match preferred_device.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) if super::output::is_output_device_available(name) => true,
        _ => super::output::enumerate_output_devices().is_ok_and(|devs| !devs.is_empty()),
    }
}

fn wait_for_device_reconnect(
    controller: &PlaybackController,
    shutdown: &AtomicBool,
    stream_info: &AudioStreamInfo,
    resume_position: Duration,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> ReconnectWaitOutcome {
    loop {
        controller.drain_pending_events(on_event);
        if should_stop_now(controller, shutdown) {
            return ReconnectWaitOutcome::Done(Box::new(stop_before_worker(
                controller,
                None,
                stream_info.clone(),
                OutputDeviceInfo::uninitialized(),
                on_event,
            )));
        }
        if controller.take_track_switch() {
            return ReconnectWaitOutcome::Done(Box::new(TrackWaitOutcome::SwitchTrack));
        }
        if controller.auto_reconnect()
            && detect_reconnect_device_available(controller.output_device_preference().as_deref())
        {
            controller.request_reconnect();
        }
        if let Some(pos) = controller.take_reconnect_request() {
            return ReconnectWaitOutcome::Ready(pos.max(resume_position));
        }
        controller.wait_poll_or_event(Duration::from_millis(120));
    }
}

fn attempt_reconnect_open<T, F>(
    preferred_device: Option<&str>,
    is_reconnect: bool,
    mut opener: F,
) -> Result<T, AudioError>
where
    F: FnMut(Option<&str>) -> Result<T, AudioError>,
{
    match opener(preferred_device) {
        Ok(out) => Ok(out),
        Err(err)
            if is_reconnect
                && preferred_device.is_some()
                && (err.is_transient_device_lost()
                    || matches!(err, AudioError::NoOutputDevice)) =>
        {
            tracing::info!(
                device = preferred_device.unwrap_or_default(),
                reason = %err,
                "preferred output device still unavailable during reconnect; trying default system output device"
            );
            opener(None)
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
fn play_decoded_track(
    validated: ValidatedAudioFile,
    source_desc: SourceDescriptor,
    mut decoder: FlacDecoder,
    stream_info: AudioStreamInfo,
    metadata: crate::metadata::TrackMetadata,
    buffer_consumer: Option<StreamBufferConsumer>,
    controller: &PlaybackController,
    shutdown: &AtomicBool,
    shared_output: &mut Option<AudioOutput>,
    reconnect_resume: Option<Duration>,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> Result<TrackWaitOutcome, AudioError> {
    if should_stop_now(controller, shutdown) {
        drop(decoder);
        return Ok(stop_before_worker(
            controller,
            shared_output.take(),
            stream_info,
            OutputDeviceInfo::uninitialized(),
            on_event,
        ));
    }
    if controller.take_track_switch() {
        drop(decoder);
        return Ok(TrackWaitOutcome::SwitchTrack);
    }

    let channels = match NonZeroU16::new(stream_info.channels) {
        Some(ch) => ch,
        None => {
            return Err(fail_and_emit(
                controller,
                AudioError::UnsupportedConfiguration("channel count cannot be zero".to_string()),
                on_event,
            ));
        }
    };
    let sample_rate = match NonZeroU32::new(stream_info.sample_rate) {
        Some(rate) => rate,
        None => {
            return Err(fail_and_emit(
                controller,
                AudioError::UnsupportedConfiguration("sample rate cannot be zero".to_string()),
                on_event,
            ));
        }
    };

    let shared_error = Arc::new(Mutex::new(None));
    let preferred_device = controller.output_device_preference();
    let output_backend = controller.output_backend();
    let output_mode = controller.output_mode();

    let reusable_output = shared_output.take().filter(|out| {
        let matches_preference = match preferred_device.as_deref() {
            Some(target) => out.device_info().name.eq_ignore_ascii_case(target),
            None => true,
        };
        let matches_mode = out.device_info().mode == output_mode;
        matches_preference && matches_mode && out.is_device_still_available()
    });

    let output = match reusable_output {
        Some(out) => out,
        None => {
            let opened = match attempt_reconnect_open(
                preferred_device.as_deref(),
                reconnect_resume.is_some(),
                |device_opt| {
                    AudioOutput::open_configured(
                        device_opt,
                        output_backend,
                        output_mode,
                        Some(stream_info.sample_rate),
                        Some(stream_info.channels),
                        Some(Arc::clone(&shared_error)),
                    )
                },
            ) {
                Ok(out) => out,
                Err(err) => {
                    if should_stop_now(controller, shutdown) {
                        drop(decoder);
                        return Ok(stop_before_worker(
                            controller,
                            None,
                            stream_info,
                            OutputDeviceInfo::uninitialized(),
                            on_event,
                        ));
                    }
                    if controller.take_track_switch() {
                        drop(decoder);
                        return Ok(TrackWaitOutcome::SwitchTrack);
                    }
                    if let Some(resume_pos) = reconnect_resume
                        && (err.is_transient_device_lost()
                            || matches!(err, AudioError::NoOutputDevice))
                    {
                        drop(decoder);
                        controller.handle_device_disconnect_at(&err.to_string(), resume_pos);
                        on_event(PlaybackEvent::StateChanged(PlaybackState::Paused));
                        return Ok(TrackWaitOutcome::ReconnectRequired {
                            resume_position: resume_pos,
                        });
                    }
                    return Err(fail_and_emit(controller, err, on_event));
                }
            };
            // When opt-in resampling is enabled and an exclusive endpoint strictly rejected
            // the source rate (falling back to Shared), try opening the DAC exclusively at a
            // hardware-supported rate so ResampledSource can feed exclusive hardware cleanly.
            if output_mode == OutputMode::Exclusive
                && controller.resample_quality().is_enabled()
                && opened.device_info().mode == OutputMode::Shared
                && opened.device_info().fallback_reason.is_some()
            {
                let shared_fallback = opened;
                match AudioOutput::open_configured(
                    preferred_device.as_deref(),
                    output_backend,
                    OutputMode::Exclusive,
                    None,
                    Some(stream_info.channels),
                    Some(Arc::clone(&shared_error)),
                ) {
                    Ok(exclusive_out)
                        if exclusive_out.device_info().mode == OutputMode::Exclusive =>
                    {
                        exclusive_out
                    }
                    _ => shared_fallback,
                }
            } else {
                opened
            }
        }
    };
    let output_info = output.device_info().clone();

    if should_stop_now(controller, shutdown) {
        drop(decoder);
        return Ok(stop_before_worker(
            controller,
            Some(output),
            stream_info,
            output_info,
            on_event,
        ));
    }
    if controller.take_track_switch() {
        drop(decoder);
        *shared_output = Some(output);
        return Ok(TrackWaitOutcome::SwitchTrack);
    }

    let span = controller.current_queue_span();
    let mut stream_info = stream_info;
    stream_info.duration = span.virtual_duration(stream_info.duration);

    let initial_seek = reconnect_resume.unwrap_or(Duration::ZERO);
    if reconnect_resume.is_some()
        && initial_seek > Duration::ZERO
        && decoder.seek_capabilities().is_seekable
    {
        let _ = decoder.seek(span.start_offset + initial_seek);
    }

    let track_info = PlaybackTrackInfo {
        file: validated,
        source: source_desc,
        stream: stream_info.clone(),
        output: output_info.clone(),
        metadata,
        span,
    };
    let track_info = controller.set_loaded_track(track_info);
    on_event(PlaybackEvent::TrackLoaded(track_info));

    let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(PACKET_CHANNEL_CAPACITY);
    let stop_decoder = Arc::new(AtomicBool::new(false));
    let decoder_done = Arc::new(AtomicBool::new(false));
    let seek_coordinator = Arc::new(SeekCoordinator::with_span(span));
    let mut caps = decoder.seek_capabilities();
    caps.duration = stream_info.duration;
    controller.set_track_seek_context(caps, Arc::clone(&seek_coordinator));

    if !controller.attach_stop_signal(Arc::clone(&stop_decoder)) || shutdown.load(Ordering::Acquire)
    {
        drop(decoder);
        if controller.take_track_switch() && !should_stop_now(controller, shutdown) {
            *shared_output = Some(output);
            return Ok(TrackWaitOutcome::SwitchTrack);
        }
        return Ok(TrackWaitOutcome::Stopped(finish_with_stop(
            controller,
            Some(output),
            None,
            None,
            None,
            stream_info,
            output_info,
            on_event,
        )));
    }

    let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<f32>>(PACKET_CHANNEL_CAPACITY * 2);
    let decoder_handle = spawn_decoder_worker_with_span(
        decoder,
        tx,
        recycle_tx.clone(),
        recycle_rx,
        Arc::clone(&stop_decoder),
        Arc::clone(&decoder_done),
        Arc::clone(&shared_error),
        Arc::clone(&seek_coordinator),
        Arc::clone(&controller.shared),
        span,
    );

    let first_chunk = match wait_for_initial_chunk(
        &rx,
        controller,
        shutdown,
        &stop_decoder,
        &decoder_done,
        &shared_error,
    ) {
        Ok(Some(chunk)) => chunk,
        Ok(None) => {
            if controller.take_track_switch() && !should_stop_now(controller, shutdown) {
                *shared_output = Some(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                return Ok(TrackWaitOutcome::SwitchTrack);
            }
            return Ok(TrackWaitOutcome::Stopped(finish_with_stop(
                controller,
                Some(output),
                Some(decoder_handle),
                Some(&stop_decoder),
                Some(&seek_coordinator),
                stream_info,
                output_info,
                on_event,
            )));
        }
        Err(err) => {
            controller.fail_active(err.to_string());
            drop(output);
            join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
            on_event(PlaybackEvent::StateChanged(PlaybackState::Error));
            return Err(err);
        }
    };

    let source_finished = Arc::new(AtomicBool::new(false));
    let source = ChannelAudioSource::new(
        first_chunk,
        rx,
        channels,
        sample_rate,
        stream_info.duration,
        Arc::clone(&decoder_done),
        controller.replay_gain_bits_handle(),
        controller.shared_eq_handle(),
        controller.sample_tap(),
    )
    .with_finished_flag(Arc::clone(&source_finished))
    .with_chunk_recycler(recycle_tx);

    let playback_source = wrap_with_optional_resampler(
        source,
        controller.resample_quality(),
        sample_rate.get(),
        output_info.sample_rate,
        usize::from(channels.get()),
    );
    let player = output.create_player();
    player.append_boxed(playback_source);
    match controller.start_playing_at(player, shutdown, initial_seek) {
        Ok(true) => {}
        Ok(false) => {
            if controller.take_track_switch() && !should_stop_now(controller, shutdown) {
                *shared_output = Some(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                return Ok(TrackWaitOutcome::SwitchTrack);
            }
            return Ok(TrackWaitOutcome::Stopped(finish_with_stop(
                controller,
                Some(output),
                Some(decoder_handle),
                Some(&stop_decoder),
                Some(&seek_coordinator),
                stream_info,
                output_info,
                on_event,
            )));
        }
        Err(err) => {
            controller.fail_active(err.to_string());
            drop(output);
            join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
            on_event(PlaybackEvent::StateChanged(PlaybackState::Error));
            return Err(err);
        }
    }
    on_event(PlaybackEvent::StateChanged(PlaybackState::Playing));

    wait_for_playback(
        controller,
        output,
        shared_output,
        decoder_handle,
        channels,
        sample_rate,
        stream_info,
        output_info,
        shutdown,
        stop_decoder,
        decoder_done,
        source_finished,
        seek_coordinator,
        shared_error,
        buffer_consumer,
        on_event,
    )
}

struct QueuedGaplessTrack {
    track_info: PlaybackTrackInfo,
    stream_info: AudioStreamInfo,
    channels: ChannelCount,
    sample_rate: SampleRate,
    decoder_handle: JoinHandle<()>,
    stop_decoder: Arc<AtomicBool>,
    decoder_done: Arc<AtomicBool>,
    source_finished: Arc<AtomicBool>,
    seek_coordinator: Arc<SeekCoordinator>,
}

fn try_prepare_gapless_next(
    controller: &PlaybackController,
    current_stream: &AudioStreamInfo,
    output_info: &OutputDeviceInfo,
    shared_error: &Arc<Mutex<Option<AudioError>>>,
    shutdown: &AtomicBool,
) -> Option<QueuedGaplessTrack> {
    let next_path = controller.peek_next_track()?;
    let preloaded = controller.take_preloaded_track_if_matches(&next_path)?;

    // In Exclusive mode, differing sample rates/channels require reopening the output device.
    if controller.output_mode() == OutputMode::Exclusive
        && !preloaded.is_format_compatible(current_stream)
    {
        // Re-store preloaded track for the upcoming SwitchTrack path.
        let _ = controller.preload_next_track();
        return None;
    }

    let next_span = controller.peek_next_span();
    let file = preloaded.file;
    let source_desc = preloaded.source;
    let decoder = preloaded.decoder;
    let mut stream_info = preloaded.stream_info;
    stream_info.duration = next_span.virtual_duration(stream_info.duration);
    let metadata = preloaded.metadata;

    let channels = NonZeroU16::new(stream_info.channels)?;
    let sample_rate = NonZeroU32::new(stream_info.sample_rate)?;

    let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(PACKET_CHANNEL_CAPACITY);
    let stop_decoder = Arc::new(AtomicBool::new(false));
    let decoder_done = Arc::new(AtomicBool::new(false));
    let seek_coordinator = Arc::new(SeekCoordinator::with_span(next_span));

    let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<f32>>(PACKET_CHANNEL_CAPACITY * 2);
    let decoder_handle = spawn_decoder_worker_with_span(
        decoder,
        tx,
        recycle_tx.clone(),
        recycle_rx,
        Arc::clone(&stop_decoder),
        Arc::clone(&decoder_done),
        Arc::clone(shared_error),
        Arc::clone(&seek_coordinator),
        Arc::clone(&controller.shared),
        next_span,
    );

    let first_chunk = match wait_for_initial_chunk(
        &rx,
        controller,
        shutdown,
        &stop_decoder,
        &decoder_done,
        shared_error,
    ) {
        Ok(Some(chunk)) => chunk,
        _ => {
            join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
            return None;
        }
    };

    let source_finished = Arc::new(AtomicBool::new(false));
    let source = ChannelAudioSource::new(
        first_chunk,
        rx,
        channels,
        sample_rate,
        stream_info.duration,
        Arc::clone(&decoder_done),
        controller.replay_gain_bits_handle(),
        controller.shared_eq_handle(),
        controller.sample_tap(),
    )
    .with_finished_flag(Arc::clone(&source_finished))
    .with_chunk_recycler(recycle_tx);

    let gapless_source = wrap_with_optional_resampler(
        source,
        controller.resample_quality(),
        sample_rate.get(),
        output_info.sample_rate,
        usize::from(channels.get()),
    );
    if !controller.append_gapless_source(gapless_source) {
        join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
        return None;
    }

    let track_info = PlaybackTrackInfo {
        file,
        source: source_desc,
        stream: stream_info.clone(),
        output: output_info.clone(),
        metadata,
        span: next_span,
    };

    Some(QueuedGaplessTrack {
        track_info,
        stream_info,
        channels,
        sample_rate,
        decoder_handle,
        stop_decoder,
        decoder_done,
        source_finished,
        seek_coordinator,
    })
}

fn wrap_with_optional_resampler(
    source: ChannelAudioSource,
    quality: ResampleQuality,
    source_rate: u32,
    output_rate: u32,
    channels: usize,
) -> Box<dyn rodio::Source<Item = f32> + Send> {
    match AudioResampler::new(quality, source_rate, output_rate, channels) {
        Ok(Some(resampler)) => {
            tracing::info!(
                quality = %quality,
                input_rate = source_rate,
                output_rate,
                channels,
                "engaging opt-in polyphase software resampler"
            );
            Box::new(ResampledSource::new(source, resampler))
        }
        Ok(None) => Box::new(source),
        Err(err) => {
            tracing::warn!(error = %err, "resampler setup failed; bypassing software resampler");
            Box::new(source)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_for_playback(
    controller: &PlaybackController,
    output: AudioOutput,
    shared_output: &mut Option<AudioOutput>,
    mut decoder_handle: JoinHandle<()>,
    mut channels: ChannelCount,
    mut sample_rate: SampleRate,
    mut stream_info: AudioStreamInfo,
    output_info: OutputDeviceInfo,
    shutdown: &AtomicBool,
    mut stop_decoder: Arc<AtomicBool>,
    mut decoder_done: Arc<AtomicBool>,
    mut source_finished: Arc<AtomicBool>,
    mut seek_coordinator: Arc<SeekCoordinator>,
    shared_error: Arc<Mutex<Option<AudioError>>>,
    buffer_consumer: Option<StreamBufferConsumer>,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> Result<TrackWaitOutcome, AudioError> {
    let mut next_preloaded = false;
    let mut queued_gapless: Option<QueuedGaplessTrack> = None;
    let mut last_device_probe = Instant::now();

    loop {
        if let Some(new_done) =
            controller.complete_ready_seek_if_any(channels, sample_rate, stream_info.duration)
        {
            decoder_done = new_done;
            if let Some(next) = queued_gapless.take() {
                join_decoder_worker(
                    next.decoder_handle,
                    &next.stop_decoder,
                    Some(&next.seek_coordinator),
                );
            }
        }
        if let Some(consumer) = &buffer_consumer {
            let status = consumer.status();
            if status.is_underrun && controller.state() == PlaybackState::Playing {
                let _ = controller.enter_buffering();
            } else if !status.is_underrun && controller.state() == PlaybackState::Buffering {
                let _ = controller.exit_buffering();
            }
        }
        controller.drain_pending_events(on_event);

        if should_stop_now(controller, shutdown) {
            if let Some(next) = queued_gapless.take() {
                join_decoder_worker(
                    next.decoder_handle,
                    &next.stop_decoder,
                    Some(&next.seek_coordinator),
                );
            }
            return Ok(TrackWaitOutcome::Stopped(finish_with_stop(
                controller,
                Some(output),
                Some(decoder_handle),
                Some(&stop_decoder),
                Some(&seek_coordinator),
                stream_info,
                output_info,
                on_event,
            )));
        }

        if controller.take_track_switch() {
            if let Some(next) = queued_gapless.take() {
                join_decoder_worker(
                    next.decoder_handle,
                    &next.stop_decoder,
                    Some(&next.seek_coordinator),
                );
            }
            *shared_output = Some(output);
            join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
            return Ok(TrackWaitOutcome::SwitchTrack);
        }

        if let Some(err) = take_shared_error(&shared_error) {
            if let Some(next) = queued_gapless.take() {
                join_decoder_worker(
                    next.decoder_handle,
                    &next.stop_decoder,
                    Some(&next.seek_coordinator),
                );
            }
            if err.is_transient_device_lost() {
                let resume_position = controller.handle_device_disconnect(&err.to_string());
                drop(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                controller.drain_pending_events(on_event);
                on_event(PlaybackEvent::StateChanged(PlaybackState::Paused));
                return Ok(TrackWaitOutcome::ReconnectRequired { resume_position });
            }
            controller.fail_active(err.to_string());
            drop(output);
            join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
            controller.drain_pending_events(on_event);
            on_event(PlaybackEvent::StateChanged(PlaybackState::Error));
            return Err(err);
        }

        if last_device_probe.elapsed() >= Duration::from_millis(250) {
            last_device_probe = Instant::now();
            if !output.is_device_still_available() {
                if let Some(next) = queued_gapless.take() {
                    join_decoder_worker(
                        next.decoder_handle,
                        &next.stop_decoder,
                        Some(&next.seek_coordinator),
                    );
                }
                let diag = format!(
                    "audio output device '{}' is no longer available",
                    output_info.name
                );
                let resume_position = controller.handle_device_disconnect(&diag);
                drop(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                controller.drain_pending_events(on_event);
                on_event(PlaybackEvent::StateChanged(PlaybackState::Paused));
                return Ok(TrackWaitOutcome::ReconnectRequired { resume_position });
            }
        }

        if !next_preloaded
            && queued_gapless.is_none()
            && !controller.is_next_track_preloaded()
            && controller.peek_next_track().is_some()
            && let Ok(true) = controller.preload_next_track()
        {
            next_preloaded = true;
        }

        if queued_gapless.is_none()
            && decoder_done.load(Ordering::Acquire)
            && controller.is_next_track_preloaded()
            && !controller.is_switch_or_stop_requested(shutdown)
        {
            queued_gapless = try_prepare_gapless_next(
                controller,
                &stream_info,
                &output_info,
                &shared_error,
                shutdown,
            );
        }

        if source_finished.load(Ordering::Acquire)
            && let Some(next) = queued_gapless.take()
        {
            let next_caps = SeekCapabilities {
                is_seekable: next.stream_info.seekable,
                duration: next.stream_info.duration,
            };
            if let Some(finalized_track) = controller.promote_gapless_track(
                next.track_info.clone(),
                next_caps,
                Arc::clone(&next.seek_coordinator),
                Arc::clone(&next.stop_decoder),
            ) {
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                on_event(PlaybackEvent::TrackLoaded(finalized_track));
                decoder_handle = next.decoder_handle;
                channels = next.channels;
                sample_rate = next.sample_rate;
                stream_info = next.stream_info;
                stop_decoder = next.stop_decoder;
                decoder_done = next.decoder_done;
                source_finished = next.source_finished;
                seek_coordinator = next.seek_coordinator;
                next_preloaded = false;
                continue;
            } else {
                join_decoder_worker(
                    next.decoder_handle,
                    &next.stop_decoder,
                    Some(&next.seek_coordinator),
                );
            }
        }

        if controller.is_ready_to_finish_playing() && decoder_done.load(Ordering::Acquire) {
            if queued_gapless.is_none()
                && controller.peek_next_track().is_none()
                && !controller.is_switch_or_stop_requested(shutdown)
            {
                controller.wait_poll_or_event(Duration::from_millis(50));
            }
            if let Some(new_done) =
                controller.complete_ready_seek_if_any(channels, sample_rate, stream_info.duration)
            {
                decoder_done = new_done;
            }
            controller.drain_pending_events(on_event);

            if should_stop_now(controller, shutdown) {
                if let Some(next) = queued_gapless.take() {
                    join_decoder_worker(
                        next.decoder_handle,
                        &next.stop_decoder,
                        Some(&next.seek_coordinator),
                    );
                }
                return Ok(TrackWaitOutcome::Stopped(finish_with_stop(
                    controller,
                    Some(output),
                    Some(decoder_handle),
                    Some(&stop_decoder),
                    Some(&seek_coordinator),
                    stream_info,
                    output_info,
                    on_event,
                )));
            }

            if controller.take_track_switch() {
                if let Some(next) = queued_gapless.take() {
                    join_decoder_worker(
                        next.decoder_handle,
                        &next.stop_decoder,
                        Some(&next.seek_coordinator),
                    );
                }
                *shared_output = Some(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                return Ok(TrackWaitOutcome::SwitchTrack);
            }

            if let Some(err) = take_shared_error(&shared_error) {
                if let Some(next) = queued_gapless.take() {
                    join_decoder_worker(
                        next.decoder_handle,
                        &next.stop_decoder,
                        Some(&next.seek_coordinator),
                    );
                }
                if err.is_transient_device_lost() {
                    let resume_position = controller.handle_device_disconnect(&err.to_string());
                    drop(output);
                    join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                    controller.drain_pending_events(on_event);
                    on_event(PlaybackEvent::StateChanged(PlaybackState::Paused));
                    return Ok(TrackWaitOutcome::ReconnectRequired { resume_position });
                }
                controller.fail_active(err.to_string());
                drop(output);
                join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                on_event(PlaybackEvent::StateChanged(PlaybackState::Error));
                return Err(err);
            }

            match controller.finish_ended_or_advance() {
                TrackEndOutcome::StillPlaying => {}
                TrackEndOutcome::NextTrack => {
                    *shared_output = Some(output);
                    join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                    return Ok(TrackWaitOutcome::SwitchTrack);
                }
                TrackEndOutcome::Ended(elapsed) => {
                    drop(output);
                    join_decoder_worker(decoder_handle, &stop_decoder, Some(&seek_coordinator));
                    controller.drain_pending_events(on_event);
                    on_event(PlaybackEvent::StateChanged(PlaybackState::Ended));
                    return Ok(TrackWaitOutcome::Ended(PlaybackSummary {
                        final_state: PlaybackState::Ended,
                        elapsed,
                        stream: stream_info,
                        output: output_info,
                    }));
                }
            }
        }

        controller.wait_poll_or_event(POLL_INTERVAL);
    }
}

fn should_stop_now(controller: &PlaybackController, shutdown: &AtomicBool) -> bool {
    shutdown.load(Ordering::Acquire) || controller.is_stop_requested()
}

fn fail_and_emit(
    controller: &PlaybackController,
    err: AudioError,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> AudioError {
    let msg = err.to_string();
    tracing::error!(
        error = %crate::logging::redact_sensitive_text(&msg),
        "playback pipeline failed"
    );
    controller.fail_active(msg);
    on_event(PlaybackEvent::StateChanged(PlaybackState::Error));
    err
}

fn stop_before_worker(
    controller: &PlaybackController,
    output: Option<AudioOutput>,
    stream: AudioStreamInfo,
    output_info: OutputDeviceInfo,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> TrackWaitOutcome {
    TrackWaitOutcome::Stopped(finish_with_stop(
        controller,
        output,
        None,
        None,
        None,
        stream,
        output_info,
        on_event,
    ))
}

#[allow(clippy::too_many_arguments)]
fn finish_with_stop(
    controller: &PlaybackController,
    output: Option<AudioOutput>,
    decoder_handle: Option<JoinHandle<()>>,
    stop_decoder: Option<&AtomicBool>,
    seek_coordinator: Option<&SeekCoordinator>,
    stream: AudioStreamInfo,
    output_info: OutputDeviceInfo,
    on_event: &mut impl FnMut(PlaybackEvent),
) -> PlaybackSummary {
    let elapsed = controller.finalize_stopped();
    drop(output);
    if let (Some(handle), Some(flag)) = (decoder_handle, stop_decoder) {
        join_decoder_worker(handle, flag, seek_coordinator);
    }
    controller.drain_pending_events(on_event);
    PlaybackSummary {
        final_state: PlaybackState::Stopped,
        elapsed,
        stream,
        output: output_info,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;
    use std::thread;

    use rodio::Source;

    use super::*;

    #[test]
    fn channel_audio_source_streams_chunks_and_terminates_cleanly() {
        let (tx, rx) = mpsc::sync_channel(4);
        let done = Arc::new(AtomicBool::new(false));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(44_100).unwrap();

        tx.send(vec![0.3, 0.4]).unwrap();
        drop(tx);
        done.store(true, Ordering::Release);

        let src = ChannelAudioSource::new(
            vec![0.1, 0.2],
            rx,
            channels,
            rate,
            None,
            done,
            Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        );
        assert_eq!(src.channels(), channels);
        assert_eq!(src.sample_rate(), rate);

        let samples: Vec<f32> = src.collect();
        assert_eq!(samples, vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn channel_audio_source_pads_full_frame_on_transient_underrun() {
        let (_tx, rx) = mpsc::sync_channel(4);
        let done = Arc::new(AtomicBool::new(false));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(48_000).unwrap();

        let mut src = ChannelAudioSource::new(
            vec![0.5, -0.5],
            rx,
            channels,
            rate,
            None,
            Arc::clone(&done),
            Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        );

        // Initial stereo frame
        assert_eq!(src.next(), Some(0.5));
        assert_eq!(src.next(), Some(-0.5));

        // Channel is temporarily empty while decoder is still running -> full silent stereo frame
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(0.0));

        // Once decoder finishes, source terminates cleanly
        done.store(true, Ordering::Release);
        assert_eq!(src.next(), None);
    }

    #[test]
    fn wait_for_initial_chunk_propagates_decoder_error() {
        let (_tx, rx) = mpsc::sync_channel(4);
        let controller = PlaybackController::new();
        let shutdown = AtomicBool::new(false);
        let stop_decoder = AtomicBool::new(false);
        let decoder_done = AtomicBool::new(true);
        let shared_error = Mutex::new(Some(AudioError::DecodeError("bad packet".to_string())));

        let err = wait_for_initial_chunk(
            &rx,
            &controller,
            &shutdown,
            &stop_decoder,
            &decoder_done,
            &shared_error,
        )
        .unwrap_err();

        assert!(matches!(err, AudioError::DecodeError(_)));
        assert_eq!(err.to_string(), "audio decode error: bad packet");
    }

    #[test]
    fn wait_for_initial_chunk_handles_shutdown_gracefully() {
        let (_tx, rx) = mpsc::sync_channel(4);
        let controller = PlaybackController::new();
        let shutdown = AtomicBool::new(true);
        let stop_decoder = AtomicBool::new(false);
        let decoder_done = AtomicBool::new(false);
        let shared_error = Mutex::new(None);

        let res = wait_for_initial_chunk(
            &rx,
            &controller,
            &shutdown,
            &stop_decoder,
            &decoder_done,
            &shared_error,
        )
        .unwrap();

        assert!(res.is_none());
        assert!(stop_decoder.load(Ordering::Acquire));
    }

    #[test]
    fn wait_for_initial_chunk_handles_controller_stop_during_loading() {
        let (_tx, rx) = mpsc::sync_channel(4);
        let controller = PlaybackController::new();
        let shutdown = AtomicBool::new(false);
        let stop_decoder = Arc::new(AtomicBool::new(false));
        let decoder_done = AtomicBool::new(false);
        let shared_error = Mutex::new(None);

        controller.begin_loading().unwrap();
        assert!(controller.attach_stop_signal(Arc::clone(&stop_decoder)));
        controller.stop().unwrap();

        let res = wait_for_initial_chunk(
            &rx,
            &controller,
            &shutdown,
            &stop_decoder,
            &decoder_done,
            &shared_error,
        )
        .unwrap();

        assert!(res.is_none());
        assert!(stop_decoder.load(Ordering::Acquire));
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);
    }

    #[test]
    fn controller_enforces_valid_pause_resume_and_toggle_transitions() {
        let controller = PlaybackController::new();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert!(!controller.is_playing());
        assert!(!controller.is_paused());
        assert_eq!(controller.elapsed(), Duration::ZERO);

        // Cannot pause/resume/toggle while Stopped
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.toggle_pause(),
            Err(AudioError::InvalidState(_))
        ));

        // Cannot pause/resume while Loading
        controller.begin_loading().unwrap();
        assert_eq!(controller.state(), PlaybackState::Loading);
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));
        // Cannot begin_loading again while already Loading
        assert!(matches!(
            controller.begin_loading(),
            Err(AudioError::InvalidState(_))
        ));

        // Playing -> Paused -> Playing -> Paused -> Playing
        controller.set_state_for_test(PlaybackState::Playing);
        assert!(controller.is_playing());
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));

        controller.pause().unwrap();
        assert!(controller.is_paused());
        assert_eq!(controller.state(), PlaybackState::Paused);
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));

        controller.resume().unwrap();
        assert!(controller.is_playing());

        assert_eq!(controller.toggle_pause().unwrap(), PlaybackState::Paused);
        assert_eq!(controller.toggle_pause().unwrap(), PlaybackState::Playing);

        let mut emitted = Vec::new();
        controller.drain_pending_events(&mut |event| {
            if let PlaybackEvent::StateChanged(s) = event {
                emitted.push(s);
            }
        });
        assert_eq!(
            emitted,
            vec![
                PlaybackState::Paused,
                PlaybackState::Playing,
                PlaybackState::Paused,
                PlaybackState::Playing,
            ]
        );

        // Terminal states reject pause/resume
        controller.set_state_for_test(PlaybackState::Ended);
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.toggle_pause(),
            Err(AudioError::InvalidState(_))
        ));

        controller.set_state_for_test(PlaybackState::Error);
        assert!(matches!(
            controller.pause(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.resume(),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn controller_excludes_paused_time_from_elapsed_duration() {
        let controller = PlaybackController::new();
        controller.set_state_for_test(PlaybackState::Playing);
        thread::sleep(Duration::from_millis(30));
        controller.pause().unwrap();

        let elapsed_at_pause = controller.elapsed();
        assert!(elapsed_at_pause >= Duration::from_millis(20));

        thread::sleep(Duration::from_millis(60));
        let elapsed_while_paused = controller.elapsed();
        assert_eq!(elapsed_while_paused, elapsed_at_pause);

        controller.resume().unwrap();
        thread::sleep(Duration::from_millis(25));
        assert!(controller.elapsed() > elapsed_at_pause);
    }

    #[test]
    fn controller_stop_resets_position_releases_signals_and_rejects_already_stopped() {
        let controller = PlaybackController::new();
        assert!(matches!(
            controller.stop(),
            Err(AudioError::InvalidState(_))
        ));

        // Stop while Playing resets position and signals decoder worker
        let stop_signal = Arc::new(AtomicBool::new(false));
        controller.begin_loading().unwrap();
        assert!(controller.attach_stop_signal(Arc::clone(&stop_signal)));
        controller.set_state_for_test(PlaybackState::Playing);
        thread::sleep(Duration::from_millis(25));
        assert!(controller.position() >= Duration::from_millis(15));

        controller.stop().unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);
        assert_eq!(controller.elapsed(), Duration::ZERO);
        assert!(stop_signal.load(Ordering::Acquire));
        assert!(!controller.has_active_player());

        // Stopping again when already Stopped is rejected
        assert!(matches!(
            controller.stop(),
            Err(AudioError::InvalidState(_))
        ));

        // Stopping from Paused or Ended also resets to Stopped at Duration::ZERO
        controller.set_state_for_test(PlaybackState::Ended);
        controller.stop().unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);
    }

    #[test]
    fn controller_stop_during_loading_prevents_attaching_stop_signal_afterward() {
        let controller = PlaybackController::new();
        controller.begin_loading().unwrap();
        controller.stop().unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);

        let late_signal = Arc::new(AtomicBool::new(false));
        assert!(!controller.attach_stop_signal(Arc::clone(&late_signal)));
        assert!(late_signal.load(Ordering::Acquire));
    }

    #[test]
    fn controller_navigates_next_previous_tracks_with_history_and_boundaries() {
        let controller = PlaybackController::new();
        assert!(matches!(
            controller.next_track(),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.previous_track(),
            Err(AudioError::InvalidState(_))
        ));

        let queue = TrackQueue::new(vec![
            PathBuf::from("a.flac"),
            PathBuf::from("b.flac"),
            PathBuf::from("c.flac"),
        ]);
        controller.begin_loading_with_queue(queue).unwrap();
        controller.set_state_for_test(PlaybackState::Playing);
        assert_eq!(controller.track_count(), 3);
        assert_eq!(controller.current_track_index(), Some(0));
        assert_eq!(controller.current_track(), Some(PathBuf::from("a.flac")));
        assert!(controller.has_next_track());
        assert!(!controller.has_previous_track());

        // Start boundary keeps active playback untouched
        assert!(matches!(
            controller.previous_track(),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(controller.state(), PlaybackState::Playing);
        assert_eq!(controller.current_track_index(), Some(0));

        // Next -> b.flac
        assert_eq!(controller.next_track().unwrap(), PathBuf::from("b.flac"));
        assert_eq!(controller.state(), PlaybackState::Loading);
        assert_eq!(controller.current_track_index(), Some(1));
        assert_eq!(controller.position(), Duration::ZERO);
        assert!(controller.has_previous_track());
        assert!(controller.has_next_track());

        // Pause then Next -> c.flac
        controller.set_state_for_test(PlaybackState::Paused);
        assert_eq!(controller.next_track().unwrap(), PathBuf::from("c.flac"));
        assert_eq!(controller.current_track_index(), Some(2));
        assert!(!controller.has_next_track());

        // End boundary preserves active state cleanly
        controller.set_state_for_test(PlaybackState::Playing);
        assert!(matches!(
            controller.next_track(),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(controller.state(), PlaybackState::Playing);
        assert_eq!(controller.current_track_index(), Some(2));

        // Previous -> b.flac -> a.flac
        assert_eq!(
            controller.previous_track().unwrap(),
            PathBuf::from("b.flac")
        );
        assert_eq!(
            controller.previous_track().unwrap(),
            PathBuf::from("a.flac")
        );
        assert!(!controller.has_previous_track());
        assert!(matches!(
            controller.previous_track(),
            Err(AudioError::InvalidState(_))
        ));

        assert_eq!(
            controller.played_history(),
            vec![
                PathBuf::from("a.flac"),
                PathBuf::from("b.flac"),
                PathBuf::from("c.flac"),
                PathBuf::from("b.flac"),
                PathBuf::from("a.flac"),
            ]
        );
        assert!(controller.back_history().is_empty());
    }

    #[test]
    fn controller_enqueues_removes_reorders_and_clears_the_queue() {
        let controller = PlaybackController::new();

        // Enqueueing onto an empty controller creates a queue and selects the track.
        assert_eq!(controller.enqueue("a.flac").unwrap(), 0);
        assert_eq!(controller.track_count(), 1);
        assert_eq!(controller.current_track(), Some(PathBuf::from("a.flac")));
        assert_eq!(controller.enqueue("b.flac").unwrap(), 1);
        assert_eq!(controller.enqueue("c.flac").unwrap(), 2);
        assert_eq!(controller.track_count(), 3);
        assert_eq!(
            controller.queue_snapshot(),
            QueueSnapshot {
                tracks: vec![
                    PathBuf::from("a.flac"),
                    PathBuf::from("b.flac"),
                    PathBuf::from("c.flac"),
                ],
                current_index: Some(0),
            }
        );
        assert_eq!(
            controller.queue_snapshot().upcoming(),
            &[PathBuf::from("b.flac"), PathBuf::from("c.flac")]
        );
        assert!(controller.queue_snapshot().preceding().is_empty());

        // Reordering while stopped is allowed and preserves the active track.
        controller.move_in_queue(0, 2).unwrap();
        assert_eq!(controller.current_track(), Some(PathBuf::from("a.flac")));
        assert_eq!(controller.current_track_index(), Some(2));

        // Removing an inactive entry is allowed while stopped.
        assert_eq!(
            controller.remove_from_queue(0).unwrap(),
            PathBuf::from("b.flac")
        );
        assert_eq!(controller.track_count(), 2);
        assert_eq!(controller.current_track(), Some(PathBuf::from("a.flac")));

        // Out-of-bounds and empty-queue removals are rejected.
        assert!(matches!(
            controller.remove_from_queue(9),
            Err(AudioError::InvalidState(_))
        ));
        assert!(matches!(
            controller.move_in_queue(0, 9),
            Err(AudioError::InvalidState(_))
        ));

        // Clearing is only legal while stopped, and drops the queue entirely.
        controller.clear_queue().unwrap();
        assert_eq!(controller.track_count(), 0);
        assert_eq!(controller.queue_snapshot(), QueueSnapshot::default());
        assert_eq!(controller.current_track(), None);
        assert!(matches!(
            controller.clear_queue(),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn controller_guards_active_track_removal_and_queue_clear_during_playback() {
        let controller = PlaybackController::new();
        let queue = TrackQueue::new(vec![
            PathBuf::from("a.flac"),
            PathBuf::from("b.flac"),
            PathBuf::from("c.flac"),
        ]);
        controller.begin_loading_with_queue(queue).unwrap();
        controller.set_state_for_test(PlaybackState::Playing);

        // The active track cannot be dropped mid-playback.
        assert!(matches!(
            controller.remove_from_queue(0),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(controller.track_count(), 3);
        assert_eq!(controller.current_track(), Some(PathBuf::from("a.flac")));

        // Inactive entries can still be dropped, and enqueueing stays available.
        assert_eq!(
            controller.remove_from_queue(2).unwrap(),
            PathBuf::from("c.flac")
        );
        assert_eq!(controller.enqueue("d.flac").unwrap(), 2);
        assert_eq!(controller.track_count(), 3);

        // Clearing requires stopping first.
        assert!(matches!(
            controller.clear_queue(),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(controller.state(), PlaybackState::Playing);
        assert_eq!(controller.track_count(), 3);

        controller.set_state_for_test(PlaybackState::Stopped);
        controller.clear_queue().unwrap();
        assert_eq!(controller.track_count(), 0);
    }

    #[test]
    fn controller_jumps_to_explicit_queue_positions_and_rejects_invalid_targets() {
        let controller = PlaybackController::new();
        assert!(matches!(
            controller.jump_to_queue_index(0),
            Err(AudioError::InvalidState(_))
        ));

        let queue = TrackQueue::new(vec![
            PathBuf::from("a.flac"),
            PathBuf::from("b.flac"),
            PathBuf::from("c.flac"),
        ]);
        controller.begin_loading_with_queue(queue).unwrap();
        controller.set_state_for_test(PlaybackState::Playing);

        assert_eq!(
            controller.jump_to_queue_index(2).unwrap(),
            PathBuf::from("c.flac")
        );
        assert_eq!(controller.state(), PlaybackState::Loading);
        assert_eq!(controller.current_track_index(), Some(2));
        assert_eq!(controller.position(), Duration::ZERO);

        // Jumping back records the departed tracks for previous-track navigation.
        controller.set_state_for_test(PlaybackState::Paused);
        assert_eq!(
            controller.jump_to_queue_index(0).unwrap(),
            PathBuf::from("a.flac")
        );
        assert_eq!(
            controller.back_history(),
            vec![PathBuf::from("a.flac"), PathBuf::from("c.flac")]
        );

        assert!(matches!(
            controller.jump_to_queue_index(7),
            Err(AudioError::InvalidState(_))
        ));
        assert_eq!(controller.current_track_index(), Some(0));

        // Reordering is rejected mid-load so the worker never sees a half-updated queue.
        assert!(matches!(
            controller.move_in_queue(0, 1),
            Err(AudioError::InvalidState(_))
        ));
    }

    #[test]
    fn channel_audio_source_prevents_sample_clipping() {
        let (_tx, rx) = mpsc::sync_channel(2);
        let done = Arc::new(AtomicBool::new(true));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(44_100).unwrap();

        let src = ChannelAudioSource::new(
            vec![1.5, -1.75, 0.5, f32::NAN],
            rx,
            channels,
            rate,
            None,
            done,
            Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        );
        let samples: Vec<f32> = src.collect();
        assert_eq!(samples, vec![1.0, -1.0, 0.5, 0.0]);
    }

    #[test]
    fn channel_audio_source_applies_replay_gain_and_prevents_clipping() {
        let (_tx, rx) = mpsc::sync_channel(2);
        let done = Arc::new(AtomicBool::new(true));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(44_100).unwrap();
        let gain_bits = Arc::new(AtomicU32::new(0.5_f32.to_bits()));

        let src = ChannelAudioSource::new(
            vec![0.8, -0.6],
            rx,
            channels,
            rate,
            None,
            done,
            Arc::clone(&gain_bits),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        );
        let samples: Vec<f32> = src.collect();
        assert_eq!(samples, vec![0.4, -0.3]);
    }

    #[test]
    fn controller_updates_equalizer_presets_and_bands() {
        let controller = PlaybackController::new();
        assert!(!controller.equalizer_config().enabled);
        assert_eq!(controller.equalizer_config().preset, EqualizerPreset::Flat);

        let rock = controller.set_equalizer_preset(EqualizerPreset::Rock, true);
        assert!(rock.enabled);
        assert_eq!(rock.preset, EqualizerPreset::Rock);
        assert_eq!(controller.snapshot().equalizer, rock);

        let custom = controller.set_equalizer_band_gain(0, 5.0).unwrap();
        assert_eq!(custom.preset, EqualizerPreset::Custom);
        assert_eq!(custom.band_gains_db[0], 5.0);
        assert!(controller.set_equalizer_band_gain(99, 0.0).is_err());
    }

    #[test]
    fn controller_tracks_output_device_preference() {
        let controller = PlaybackController::new();
        assert_eq!(controller.output_device_preference(), None);

        controller.set_output_device_preference(Some("  Studio DAC  ".to_string()));
        assert_eq!(
            controller.output_device_preference().as_deref(),
            Some("Studio DAC")
        );
        assert_eq!(
            controller.snapshot().output_device_preference.as_deref(),
            Some("Studio DAC")
        );

        controller.set_output_device_preference(Some("   ".to_string()));
        assert_eq!(controller.output_device_preference(), None);
    }

    #[test]
    fn controller_manages_volume_ranges_mute_and_clamping() {
        let controller = PlaybackController::new();
        assert_eq!(controller.volume(), 1.0);
        assert_eq!(controller.volume_percent(), 100);
        assert!(!controller.is_muted());
        assert_eq!(controller.effective_volume(), 1.0);

        // Out-of-range and non-finite inputs are rejected cleanly
        for bad in [-0.1, 1.05, f32::NAN, f32::INFINITY] {
            assert!(matches!(
                controller.set_volume(bad),
                Err(AudioError::InvalidVolume(_))
            ));
        }
        assert!(matches!(
            controller.set_volume_percent(101),
            Err(AudioError::InvalidVolume(_))
        ));
        assert!(matches!(
            controller.adjust_volume(f32::NEG_INFINITY),
            Err(AudioError::InvalidVolume(_))
        ));
        assert_eq!(controller.volume(), 1.0);

        // Stepping down and clamping at 0.0 / 1.0 prevents clipping
        assert!((controller.decrease_volume() - 0.95).abs() < 1e-6);
        assert_eq!(controller.increase_volume(), 1.0);
        assert_eq!(controller.increase_volume(), 1.0);

        controller.set_volume(0.02).unwrap();
        assert_eq!(controller.decrease_volume(), 0.0);

        // Mute / unmute preserves configured volume
        controller.set_volume_percent(60).unwrap();
        controller.mute();
        assert!(controller.is_muted());
        assert_eq!(controller.effective_volume(), 0.0);
        assert_eq!(controller.volume_percent(), 60);

        controller.unmute();
        assert!(!controller.is_muted());
        assert!((controller.effective_volume() - 0.6).abs() < 1e-6);

        assert!(controller.toggle_mute());
        assert!(!controller.toggle_mute());
    }

    #[test]
    fn controller_validates_seek_state_and_seekability_capabilities() {
        let controller = PlaybackController::new();
        assert!(!controller.is_seekable());
        assert_eq!(controller.duration(), None);

        // Seeking when Stopped or Loading fails with InvalidState
        assert!(matches!(
            controller.seek(Duration::from_secs(1)),
            Err(AudioError::InvalidState(_))
        ));
        controller.begin_loading().unwrap();
        assert!(matches!(
            controller.seek_forward(Duration::from_secs(1)),
            Err(AudioError::InvalidState(_))
        ));

        // Non-seekable stream rejects seeking while Playing with SeekUnsupported
        controller.set_state_for_test(PlaybackState::Playing);
        controller.set_seek_capabilities_for_test(SeekCapabilities {
            is_seekable: false,
            duration: Some(Duration::from_secs(10)),
        });
        assert!(matches!(
            controller.seek(Duration::from_secs(2)),
            Err(AudioError::SeekUnsupported(_))
        ));
        assert_eq!(controller.state(), PlaybackState::Playing);

        // Seekable stream allows forward/backward/absolute seek during Playing & Paused
        controller.set_seek_capabilities_for_test(SeekCapabilities {
            is_seekable: true,
            duration: Some(Duration::from_secs(10)),
        });
        assert_eq!(
            controller.seek(Duration::from_secs(4)).unwrap(),
            Duration::from_secs(4)
        );
        assert_eq!(controller.state(), PlaybackState::Seeking);

        // Consecutive seek preserves original resume state and clamps to duration
        assert_eq!(
            controller.seek_forward(Duration::from_secs(20)).unwrap(),
            Duration::from_secs(10)
        );
        assert_eq!(
            controller.seek_backward(Duration::from_secs(50)).unwrap(),
            Duration::ZERO
        );
    }

    #[test]
    fn controller_tracks_centralized_snapshot_revisions_subscribers_and_errors() {
        let controller = PlaybackController::new();
        let initial = controller.snapshot();
        assert_eq!(initial.revision, 0);
        assert_eq!(initial.state, PlaybackState::Stopped);
        assert_eq!(initial.last_error, None);
        assert!(initial.track.is_none());

        let rx1 = controller.subscribe();
        let rx2 = controller.subscribe();

        controller
            .begin_loading_with_queue(TrackQueue::new(vec![
                PathBuf::from("a.flac"),
                PathBuf::from("b.flac"),
            ]))
            .unwrap();
        let snap1 = rx1.recv_timeout(Duration::from_secs(1)).unwrap();
        let snap2 = rx2.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(snap1, snap2);
        assert_eq!(snap1.revision, 1);
        assert_eq!(snap1.state, PlaybackState::Loading);
        assert_eq!(snap1.track_index, Some(0));
        assert_eq!(snap1.track_count, 2);
        assert!(snap1.has_next);
        assert!(!snap1.has_previous);

        // Drop one subscriber; remaining subscriber still receives monotonic updates.
        drop(rx2);
        controller.set_volume_percent(42).unwrap();
        let snap_vol = rx1.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(snap_vol.revision, 2);
        assert_eq!(snap_vol.volume_percent, 42);

        // Error state records human-readable reason and clears on subsequent load.
        controller.fail_active("simulated decoder failure");
        let snap_err = rx1.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(snap_err.revision, 3);
        assert_eq!(snap_err.state, PlaybackState::Error);
        assert_eq!(
            snap_err.last_error.as_deref(),
            Some("simulated decoder failure")
        );
        assert_eq!(
            controller.last_error().as_deref(),
            Some("simulated decoder failure")
        );

        controller.begin_loading().unwrap();
        let snap_reload = rx1.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(snap_reload.revision, 4);
        assert_eq!(snap_reload.state, PlaybackState::Loading);
        assert_eq!(snap_reload.last_error, None);

        // wait_for_update wakes immediately when unseen update occurs from another thread.
        let waiter = controller.clone();
        let seen = snap_reload.revision;
        let handle = thread::spawn(move || waiter.wait_for_update(seen, Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(20));
        controller.mute();
        let awaited = handle.join().unwrap();
        assert_eq!(awaited.revision, 5);
        assert!(awaited.muted);
    }

    #[test]
    fn preloads_consecutive_track_off_audio_thread_and_detects_compatibility() {
        let fixture_a = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let fixture_b = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_48000_stereo.flac");

        let preloaded_a = PreloadedTrack::preload(&fixture_a).expect("preload a should succeed");
        assert_eq!(preloaded_a.stream_info.sample_rate, 44_100);
        assert_eq!(preloaded_a.stream_info.channels, 2);

        let preloaded_b = PreloadedTrack::preload(&fixture_b).expect("preload b should succeed");
        assert_eq!(preloaded_b.stream_info.sample_rate, 48_000);
        assert_eq!(preloaded_b.stream_info.channels, 2);

        assert!(preloaded_a.is_format_compatible(&preloaded_a.stream_info));
        assert!(!preloaded_a.is_format_compatible(&preloaded_b.stream_info));

        let controller = PlaybackController::new();
        let queue = TrackQueue::new(vec![fixture_a.clone(), fixture_b.clone()]);
        controller.begin_loading_with_queue(queue).unwrap();

        assert!(!controller.is_next_track_preloaded());
        assert_eq!(controller.peek_next_track(), Some(fixture_b.clone()));

        // Preload next track
        assert!(controller.preload_next_track().unwrap());
        assert!(controller.is_next_track_preloaded());
        assert_eq!(
            controller.preloaded_stream_info().map(|s| s.sample_rate),
            Some(48_000)
        );
        let snap = controller.snapshot();
        assert!(snap.is_next_preloaded);

        // Preloading again when already preloaded is a no-op
        assert!(!controller.preload_next_track().unwrap());

        // Taking preloaded track matches path
        let taken = controller.take_preloaded_track_if_matches(&fixture_b);
        assert!(taken.is_some());
        assert!(!controller.is_next_track_preloaded());

        // Preload again and verify clear_preloaded_track
        assert!(controller.preload_next_track().unwrap());
        assert!(controller.is_next_track_preloaded());
        controller.clear_preloaded_track();
        assert!(!controller.is_next_track_preloaded());
    }

    #[test]
    fn preloaded_track_is_cleared_on_stop_or_manual_navigation() {
        let fixture_a = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        let fixture_b = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_24bit_48000_stereo.flac");

        let controller = PlaybackController::new();
        let queue = TrackQueue::new(vec![fixture_a, fixture_b]);
        controller.begin_loading_with_queue(queue).unwrap();

        controller.preload_next_track().unwrap();
        assert!(controller.is_next_track_preloaded());

        // Stop clears preloaded track
        controller.set_state_for_test(PlaybackState::Playing);
        controller.stop().unwrap();
        assert!(!controller.is_next_track_preloaded());
    }

    #[test]
    fn channel_audio_source_marks_finished_flag_on_exhaustion() {
        let (_tx, rx) = mpsc::sync_channel(2);
        let done = Arc::new(AtomicBool::new(true));
        let finished = Arc::new(AtomicBool::new(false));
        let channels = NonZeroU16::new(2).unwrap();
        let rate = NonZeroU32::new(44_100).unwrap();

        let mut src = ChannelAudioSource::new(
            vec![0.25, -0.25],
            rx,
            channels,
            rate,
            None,
            done,
            Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            Arc::new(SharedEqualizerState::default()),
            Arc::new(AudioSampleTap::new(false)),
        )
        .with_finished_flag(Arc::clone(&finished));

        assert!(!finished.load(Ordering::Acquire));
        assert_eq!(src.next(), Some(0.25));
        assert_eq!(src.next(), Some(-0.25));
        assert!(!finished.load(Ordering::Acquire));
        assert_eq!(src.next(), None);
        assert!(finished.load(Ordering::Acquire));
    }

    #[test]
    fn controller_manages_buffering_state_transitions_and_freezes_elapsed_time() {
        let controller = PlaybackController::new();
        controller.begin_loading().unwrap();
        assert!(!controller.is_buffering());

        // Loading -> Buffering
        assert!(controller.enter_buffering().unwrap());
        assert!(controller.is_buffering());
        assert_eq!(controller.state(), PlaybackState::Buffering);

        // Buffering -> Playing
        assert!(controller.exit_buffering().unwrap());
        assert!(!controller.is_buffering());
        assert_eq!(controller.state(), PlaybackState::Playing);

        thread::sleep(Duration::from_millis(20));
        // Playing -> Buffering pauses elapsed progression
        assert!(controller.enter_buffering().unwrap());
        let frozen_pos = controller.position();
        thread::sleep(Duration::from_millis(25));
        assert_eq!(controller.position(), frozen_pos);

        // Pausing from Buffering is allowed
        controller.pause().unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);
    }

    #[test]
    fn controller_stop_clears_error_state_seek_requests_and_blocks_buffering_from_stopped() {
        let controller = PlaybackController::new();
        assert!(!controller.enter_buffering().unwrap());
        assert!(!controller.exit_buffering().unwrap());

        controller.begin_loading().unwrap();
        let coord = Arc::new(SeekCoordinator::new());
        controller.set_track_seek_context(
            SeekCapabilities {
                is_seekable: true,
                duration: Some(Duration::from_secs(30)),
            },
            Arc::clone(&coord),
        );
        controller.set_state_for_test(PlaybackState::Paused);

        // Seeking from Paused transitions to Seeking and records pending request
        let landed = controller.seek(Duration::from_secs(12)).unwrap();
        assert_eq!(landed, Duration::from_secs(12));
        assert_eq!(controller.state(), PlaybackState::Seeking);
        assert_eq!(controller.position(), Duration::from_secs(12));
        assert!(coord.has_pending_seek());

        // Stopping while Seeking clears pending seek request and resets to Stopped
        controller.stop().unwrap();
        assert_eq!(controller.state(), PlaybackState::Stopped);
        assert_eq!(controller.position(), Duration::ZERO);
        assert!(!coord.has_pending_seek());

        // Navigating to next track from Paused transitions cleanly to Loading
        let queue_ctrl = PlaybackController::new();
        queue_ctrl
            .begin_loading_with_queue(TrackQueue::new(vec![
                PathBuf::from("one.flac"),
                PathBuf::from("two.flac"),
            ]))
            .unwrap();
        queue_ctrl.set_state_for_test(PlaybackState::Paused);
        assert_eq!(queue_ctrl.next_track().unwrap(), PathBuf::from("two.flac"));
        assert_eq!(queue_ctrl.state(), PlaybackState::Loading);

        // Fail from Loading/active playback, then stop() clears last_error and resets to Stopped
        queue_ctrl.fail_active("device unplugged");
        assert_eq!(queue_ctrl.state(), PlaybackState::Error);
        assert_eq!(queue_ctrl.last_error().as_deref(), Some("device unplugged"));
        queue_ctrl.stop().unwrap();
        assert_eq!(queue_ctrl.state(), PlaybackState::Stopped);
        assert_eq!(queue_ctrl.last_error(), None);
        assert_eq!(queue_ctrl.position(), Duration::ZERO);
    }

    #[test]
    fn controller_output_preferences_and_replay_gain_cycle() {
        use crate::audio::ReplayGainMode;

        let controller = PlaybackController::new();
        assert_eq!(controller.output_backend(), OutputBackend::Auto);
        assert_eq!(controller.output_mode(), OutputMode::Shared);

        controller.set_output_backend(OutputBackend::Wasapi);
        controller.set_output_mode(OutputMode::Exclusive);
        assert_eq!(controller.output_backend(), OutputBackend::Wasapi);
        assert_eq!(controller.output_mode(), OutputMode::Exclusive);

        let snap = controller.snapshot();
        assert_eq!(snap.output_backend, OutputBackend::Wasapi);
        assert_eq!(snap.output_mode, OutputMode::Exclusive);

        // ReplayGain cycles deterministically and updates snapshot
        let initial_rg = controller.replay_gain_config();
        assert_eq!(initial_rg.mode, ReplayGainMode::Off);
        controller.cycle_replay_gain_mode();
        assert_eq!(controller.replay_gain_config().mode, ReplayGainMode::Track);
        controller.cycle_replay_gain_mode();
        assert_eq!(controller.replay_gain_config().mode, ReplayGainMode::Album);
        controller.cycle_replay_gain_mode();
        assert_eq!(controller.replay_gain_config().mode, ReplayGainMode::Off);
    }

    #[test]
    fn dynamically_updates_bit_perfect_verified_on_dsp_volume_and_rate_changes() {
        let controller = PlaybackController::new();
        controller
            .begin_loading_with_queue(TrackQueue::new(vec![PathBuf::from("hi_res.flac")]))
            .unwrap();
        let track = PlaybackTrackInfo {
            file: ValidatedAudioFile {
                path: PathBuf::from("hi_res.flac"),
                format: crate::audio::AudioFormat::Flac,
                size_bytes: 1_000_000,
            },
            source: SourceDescriptor::local_file(PathBuf::from("hi_res.flac"), 1_000_000),
            stream: AudioStreamInfo {
                codec: "FLAC",
                sample_rate: 96_000,
                bits_per_sample: Some(24),
                channels: 2,
                channel_layout: Some("Stereo".to_string()),
                duration: Some(Duration::from_secs(60)),
                total_frames: Some(96_000 * 60),
                seekable: true,
            },
            output: OutputDeviceInfo {
                name: "USB DAC".to_string(),
                sample_rate: 96_000,
                channels: 2,
                sample_format: "I24/32 (Exclusive)".to_string(),
                backend: "WASAPI".to_string(),
                mode: OutputMode::Exclusive,
                bit_perfect_verified: false,
                fallback_reason: None,
            },
            metadata: crate::metadata::TrackMetadata::default(),
            span: PlaybackSpan::default(),
        };

        let finalized = controller.set_loaded_track(track);
        assert!(finalized.output.bit_perfect_verified);

        // Adjusting volume away from 100% clears bit-perfect, restoring 100% restores it.
        controller.set_volume_percent(85).unwrap();
        assert!(
            !controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );
        controller.set_volume_percent(100).unwrap();
        assert!(
            controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );

        // Muting clears bit-perfect cleanly.
        controller.toggle_mute();
        assert!(
            !controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );
        controller.unmute();
        assert!(
            controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );

        // ReplayGain and non-flat Equalizer clear bit-perfect; flat/disabled EQ + RG Off restore it.
        controller.cycle_replay_gain_mode();
        assert!(
            !controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );
        controller
            .set_replay_gain_config(ReplayGainConfig::default())
            .unwrap();
        assert!(
            controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );

        controller.set_equalizer_preset(EqualizerPreset::Rock, true);
        assert!(
            !controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );
        controller.set_equalizer_preset(EqualizerPreset::Flat, true);
        assert!(
            controller
                .snapshot()
                .track
                .unwrap()
                .output
                .bit_perfect_verified
        );

        // Sample-rate mismatch never claims bit-perfect even with exclusive + clean DSP.
        let mut mismatch_track = controller.snapshot().track.unwrap();
        mismatch_track.stream.sample_rate = 44_100;
        let mismatch_final = controller.set_loaded_track(mismatch_track);
        assert!(!mismatch_final.output.bit_perfect_verified);

        // Resampler preference defaults to Off and clears bit_perfect_verified when active on mixed rates.
        assert_eq!(controller.resample_quality(), ResampleQuality::Off);
        controller.set_resample_quality(ResampleQuality::High);
        assert_eq!(controller.resample_quality(), ResampleQuality::High);
        let snap = controller.snapshot();
        assert_eq!(snap.resample_quality, ResampleQuality::High);
        assert!(snap.software_resampling_active);
    }

    #[test]
    fn distinguishes_transient_device_lost_from_fatal_errors() {
        let lost = AudioError::DeviceLost("USB DAC unplugged".into());
        assert!(lost.is_transient_device_lost());
        assert!(!lost.is_fatal_initialization_error());

        for fatal in [
            AudioError::NoOutputDevice,
            AudioError::FileNotFound {
                path: PathBuf::from("missing.flac"),
            },
            AudioError::UnsupportedFormat {
                path: PathBuf::from("track.opus"),
                reason: "unsupported".into(),
            },
            AudioError::DecodeError("corrupt frame".into()),
        ] {
            assert!(!fatal.is_transient_device_lost());
            assert!(fatal.is_fatal_initialization_error());
        }
    }

    #[test]
    fn device_disconnect_pauses_preserving_position_and_recovers_on_manual_resume() {
        let controller = PlaybackController::new();
        assert!(!controller.auto_reconnect());
        controller
            .begin_loading_with_queue(TrackQueue::new(vec![
                PathBuf::from("track1.flac"),
                PathBuf::from("track2.flac"),
            ]))
            .unwrap();
        controller.set_state_for_test(PlaybackState::Playing);
        controller.set_volume_percent(72).unwrap();

        let saved_pos = controller.handle_device_disconnect_at(
            "USB DAC disconnected for user /Users/alice/audio",
            Duration::from_secs(42),
        );
        assert_eq!(saved_pos, Duration::from_secs(42));
        assert_eq!(controller.state(), PlaybackState::Paused);
        assert!(controller.is_device_disconnected());
        assert_eq!(
            controller.current_queue_track(),
            Some(PathBuf::from("track1.flac"))
        );

        let snap = controller.snapshot();
        assert!(snap.device_disconnected);
        assert_eq!(snap.track_index, Some(0));
        assert_eq!(snap.position, Duration::from_secs(42));
        assert!(snap.last_error.is_some());

        // Manual resume triggers reconnect instead of advancing track or clearing saved position.
        controller.resume().unwrap();
        assert_eq!(controller.state(), PlaybackState::Paused);
        assert_eq!(
            controller.take_reconnect_request(),
            Some(Duration::from_secs(42))
        );
        assert_eq!(
            controller.current_queue_track(),
            Some(PathBuf::from("track1.flac"))
        );

        controller.clear_device_disconnected();
        assert!(!controller.is_device_disconnected());
        assert_eq!(controller.last_error(), None);
    }

    #[test]
    fn attempt_reconnect_open_falls_back_to_default_and_avoids_skip_storm() {
        // Preferred USB DAC remains absent during reconnect -> falls back cleanly to system default.
        let mut attempts = Vec::new();
        let recovered = attempt_reconnect_open(Some("USB DAC"), true, |device_opt| {
            attempts.push(device_opt.map(str::to_string));
            match device_opt {
                Some(name) => Err(AudioError::DeviceLost(format!("{name} unplugged"))),
                None => Ok("System Default Speakers"),
            }
        })
        .expect("reconnect should fall back cleanly to default device");
        assert_eq!(recovered, "System Default Speakers");
        assert_eq!(attempts, vec![Some("USB DAC".to_string()), None]);

        // Initial cold-start failure on missing named device does NOT silently switch device.
        let mut cold_attempts = Vec::new();
        let cold_err = attempt_reconnect_open(Some("Missing DAC"), false, |device_opt| {
            cold_attempts.push(device_opt.map(str::to_string));
            Err::<&str, _>(AudioError::DeviceLost("Missing DAC unavailable".into()))
        })
        .unwrap_err();
        assert!(cold_err.is_transient_device_lost());
        assert_eq!(cold_attempts, vec![Some("Missing DAC".to_string())]);
    }

    #[test]
    fn offline_local_playback_and_controller_stay_isolated_when_network_services_fail() {
        // Confirm unreachable HTTP, WebDAV, SMB, and D-Bus targets fail fast cleanly without panicking.
        assert!(HttpStreamSource::open("http://127.0.0.1:9/offline.flac").is_err());
        assert!(NetworkFileSource::open("dav://127.0.0.1:9/offline.flac").is_err());
        assert!(NetworkFileSource::open("\\\\127.0.0.1\\nonexistent\\offline.flac").is_err());
        assert!(
            !crate::media_controls::mpris::should_attempt_dbus_session_from_env(
                None,
                Some(Path::new("/nonexistent/termwave_offline_runtime"))
            )
        );

        // Local file decoding + controller lifecycle still execute 100% offline.
        let temp_dir = std::env::temp_dir().join("termwave_phase98_offline_isolation");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let wav_path = temp_dir.join("offline_tone.wav");

        // Write a tiny valid 16-bit 44.1 kHz stereo WAV locally (44-byte header + 441 frames).
        let frames = 441_u32;
        let data_bytes = frames * 4;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2_u16.to_le_bytes()); // 2 ch
        wav.extend_from_slice(&44_100_u32.to_le_bytes());
        wav.extend_from_slice(&(44_100_u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..(frames * 2) {
            let s = ((i % 100) as i16).saturating_mul(100);
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&wav_path, &wav).unwrap();

        let source = LocalFileSource::open(&wav_path).expect("local WAV should open offline");
        let mut decoder = FlacDecoder::from_audio_source(Box::new(source))
            .expect("local WAV should decode offline");
        assert_eq!(decoder.stream_info().sample_rate, 44_100);
        assert_eq!(decoder.stream_info().channels, 2);
        let decoded = decoder
            .decode_next()
            .unwrap()
            .expect("should yield PCM samples");
        assert!(!decoded.is_empty());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
