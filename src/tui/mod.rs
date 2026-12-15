//! Terminal User Interface (TUI) subsystem powered by Ratatui and Crossterm.
//!
//! Owns terminal initialization, raw-mode/alternate-screen restoration, and
//! the event-driven rendering loop while keeping audio decoding and playback
//! decoupled.

pub mod artwork;
pub mod browser;
pub mod keymap;
pub mod layout;
pub mod now_playing;
pub mod search;
pub mod terminal;
pub mod theme;
pub mod views;
pub mod widgets;

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::backend::Backend;
use thiserror::Error;

use crate::audio::{
    AudioError, AudioSampleTap, EQ_BAND_COUNT, EqualizerConfig, MAX_EQ_GAIN_DB, MAX_PREAMP_DB,
    MIN_EQ_GAIN_DB, MIN_PREAMP_DB, PlaybackController, PlaybackSnapshot, PlaybackState,
    QueueSnapshot, ReplayGainMode, SpectrumAnalyzer, TrackQueue,
};
use crate::config::{AppConfig, ConfigError, ThemeConfig};
use crate::library::{LibraryDatabase, LibraryError};

pub use artwork::{
    TERMWAVE_ARTWORK_IMAGE_ID, TerminalArtworkState, TerminalImageProtocol,
    detect_protocol_from_env, detect_terminal_image_protocol, encode_iterm2_image,
    encode_kitty_png, kitty_delete_sequence,
};
pub use browser::{LibraryBrowser, ListCursor, PlaylistFocusPane};
pub use keymap::{
    DOCUMENTED_SHORTCUTS, RepeatMode, ShortcutDoc, TuiAction, dispatch_playback_action,
    resolve_key_action, resolve_key_action_with_config,
};
pub use layout::{DashboardLayout, FocusRegion, NavSection, render_dashboard};
pub use now_playing::{
    AudioStatistics, NowPlayingInfo, compute_progress_ratio, seek_target_from_column,
};
pub use search::{SearchResultItem, SearchViewState};
pub use terminal::{TuiTerminal, install_panic_restore_hook, restore_terminal_state};
pub use theme::TuiTheme;

/// Default event polling interval for the TUI rendering loop.
pub const DEFAULT_TICK_RATE: Duration = Duration::from_millis(250);

/// Number of rows moved by a page-up / page-down key in list views.
pub const QUEUE_PAGE_STEP: usize = 10;

/// Direction of a list navigation request resolved from a keyboard shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavDirection {
    /// Move selection up by one row.
    Up,
    /// Move selection down by one row.
    Down,
    /// Move selection up by one page.
    PageUp,
    /// Move selection down by one page.
    PageDown,
    /// Jump to the first row.
    First,
    /// Jump to the last row.
    Last,
}

/// Direction a queue entry is moved by `J` / `K`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueMoveDirection {
    /// Move the entry one position earlier in the queue.
    Up,
    /// Move the entry one position later in the queue.
    Down,
}

/// Errors produced by the terminal user interface subsystem.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TuiError {
    /// Interactive TUI requires an attached terminal (TTY).
    #[error("interactive terminal UI requires a TTY")]
    NotATerminal,

    /// Underlying terminal I/O or rendering failure.
    #[error("terminal UI error: {0}")]
    Io(#[from] io::Error),
}

/// High-level input event processed by the TUI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiInputEvent {
    /// Keyboard press event.
    Key(KeyEvent),
    /// Terminal resized to `(columns, rows)`.
    Resize(u16, u16),
    /// Mouse click or scroll event.
    Mouse(MouseEvent),
    /// Periodic tick for clock/status updates.
    Tick,
}

/// Mode for an active inline playlist name prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistPromptMode {
    /// Creating a new empty playlist (`N`).
    Create,
    /// Renaming an existing playlist (`R`).
    Rename(i64),
    /// Saving the active playback queue as a new playlist (`w`).
    SaveQueue,
}

/// Inline text-input state for playlist creation, renaming, and queue saving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistPrompt {
    /// Operation to perform on Enter.
    pub mode: PlaylistPromptMode,
    /// Current user-entered playlist name.
    pub buffer: String,
}

/// Core state tracked by the TUI rendering loop.
#[derive(Debug, Clone, PartialEq)]
pub struct TuiState {
    /// Whether the loop should terminate cleanly.
    pub should_quit: bool,
    /// Whether the UI has pending visual changes requiring a redraw.
    pub needs_redraw: bool,
    /// Current terminal dimensions `(width, height)` observed by the UI.
    pub terminal_size: (u16, u16),
    /// Total frames rendered so far.
    pub rendered_frames: u64,
    /// Currently selected navigation section in the sidebar.
    pub active_section: NavSection,
    /// Currently focused dashboard region.
    pub focus: FocusRegion,
    /// Interactive music library browser state.
    pub library: LibraryBrowser,
    /// Interactive search query and result state.
    pub search: SearchViewState,
    /// Latest centralized playback snapshot synchronized from `PlaybackController`.
    pub playback: PlaybackSnapshot,
    /// Latest playback queue contents synchronized from `PlaybackController`.
    pub queue: QueueSnapshot,
    /// Whether the `?` keyboard shortcuts help overlay is visible.
    pub show_help: bool,
    /// Whether queue shuffle is enabled.
    pub shuffle_enabled: bool,
    /// Active repeat mode (`Off`, `All`, `One`).
    pub repeat_mode: RepeatMode,
    /// Whether a text input widget (e.g. search box) currently captures character keys.
    pub text_input_active: bool,
    /// Loaded application configuration (themes, keybindings, playback defaults).
    pub config: AppConfig,
    /// Resolved Ratatui color palette derived from `config.theme`.
    pub theme: TuiTheme,
    /// Cached terminal album artwork state and protocol cleanup tracking.
    pub artwork: TerminalArtworkState,
    /// Off-callback FFT spectrum analyzer for real-time visualization.
    pub visualizer: SpectrumAnalyzer,
    /// Latest normalized frequency band magnitudes (`0.0..=1.0`).
    pub visualizer_bands: Vec<f32>,
    /// Selection cursor for the Queue section.
    queue_cursor: ListCursor,
    /// Focused band index (`0..EQ_BAND_COUNT`) in the Settings equalizer editor.
    pub selected_eq_band: usize,
    /// Optional status text describing an active or completed background library scan.
    pub scan_status: Option<String>,
    /// Active inline playlist name prompt (create / rename / save queue).
    pub playlist_prompt: Option<PlaylistPrompt>,
    /// Transient feedback message shown in the Playlists footer bar.
    pub playlist_status: Option<String>,
    /// Optional filesystem path where TUI preference changes are persisted.
    config_path: Option<PathBuf>,
}

impl Default for TuiState {
    fn default() -> Self {
        Self::new()
    }
}

impl TuiState {
    /// Creates a new [`TuiState`] with `needs_redraw` enabled.
    pub fn new() -> Self {
        let config = AppConfig::default();
        let theme = TuiTheme::from_config(&config.theme);
        let vis_cfg = config.playback.visualizer;
        Self {
            should_quit: false,
            needs_redraw: true,
            terminal_size: (0, 0),
            rendered_frames: 0,
            active_section: NavSection::default(),
            focus: FocusRegion::default(),
            library: LibraryBrowser::default(),
            search: SearchViewState::default(),
            playback: PlaybackController::new().snapshot(),
            queue: QueueSnapshot::default(),
            show_help: false,
            shuffle_enabled: false,
            repeat_mode: RepeatMode::default(),
            text_input_active: false,
            config,
            theme,
            artwork: TerminalArtworkState::default(),
            visualizer: SpectrumAnalyzer::new(vis_cfg.fft_size, vis_cfg.band_count),
            visualizer_bands: vec![0.0; vis_cfg.band_count],
            queue_cursor: ListCursor::default(),
            selected_eq_band: 0,
            scan_status: None,
            playlist_prompt: None,
            playlist_status: None,
            config_path: None,
        }
    }

    /// Cycles ReplayGain mode (`Off -> Track -> Album -> Off`) and persists config.
    pub fn cycle_replay_gain_mode(&mut self) {
        self.config.playback.replay_gain.mode = match self.config.playback.replay_gain.mode {
            ReplayGainMode::Off => ReplayGainMode::Track,
            ReplayGainMode::Track => ReplayGainMode::Album,
            ReplayGainMode::Album => ReplayGainMode::Off,
        };
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist ReplayGain mode");
        }
    }

    /// Toggles ReplayGain anti-clipping protection and persists config.
    pub fn toggle_replay_gain_clip_guard(&mut self) {
        self.config.playback.replay_gain.prevent_clipping =
            !self.config.playback.replay_gain.prevent_clipping;
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist ReplayGain clip guard");
        }
    }

    /// Steps ReplayGain preamp gain in dB (`-12.0..=+12.0`) and persists config.
    pub fn step_replay_gain_preamp(&mut self, delta_db: f32) {
        let next = (self.config.playback.replay_gain.preamp_db + delta_db)
            .clamp(MIN_PREAMP_DB, MAX_PREAMP_DB);
        self.config.playback.replay_gain.preamp_db = (next * 2.0).round() / 2.0;
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist ReplayGain preamp");
        }
    }

    /// Toggles the 10-band equalizer enabled/disabled and persists config.
    pub fn toggle_equalizer_enabled(&mut self) {
        self.config.playback.equalizer.enabled = !self.config.playback.equalizer.enabled;
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist equalizer enabled flag");
        }
    }

    /// Cycles the active equalizer preset while preserving enabled state and persists config.
    pub fn cycle_equalizer_preset(&mut self) {
        let next = self.config.playback.equalizer.preset.next();
        self.config.playback.equalizer =
            EqualizerConfig::from_preset(next, self.config.playback.equalizer.enabled);
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist equalizer preset");
        }
    }

    /// Moves equalizer band focus (`0..EQ_BAND_COUNT`).
    pub fn select_eq_band(&mut self, delta: isize) {
        let count = EQ_BAND_COUNT as isize;
        let next = (self.selected_eq_band as isize + delta).rem_euclid(count);
        self.selected_eq_band = next as usize;
        self.needs_redraw = true;
    }

    /// Steps the focused equalizer band gain (`-12.0..=+12.0 dB`) and persists config.
    pub fn step_selected_eq_band(&mut self, delta_db: f32) {
        let current = self.config.playback.equalizer.band_gains_db[self.selected_eq_band];
        let next = ((current + delta_db).clamp(MIN_EQ_GAIN_DB, MAX_EQ_GAIN_DB) * 2.0).round() / 2.0;
        if self
            .config
            .playback
            .equalizer
            .set_band_gain(self.selected_eq_band, next)
            .is_ok()
        {
            self.needs_redraw = true;
            if let Err(err) = self.persist_config() {
                tracing::warn!(error = %err, "failed to persist equalizer band gain");
            }
        }
    }

    /// Associates a configuration file path so TUI preference changes persist on disk.
    pub fn with_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    /// Persists the current [`AppConfig`] if a config path is configured.
    pub fn persist_config(&self) -> Result<(), ConfigError> {
        if let Some(path) = &self.config_path {
            self.config.save(path)?;
        }
        Ok(())
    }

    /// Creates a [`TuiState`] initialized from an [`AppConfig`].
    pub fn from_config(config: AppConfig) -> Self {
        let mut state = Self::new();
        state.apply_config(config);
        state
    }

    /// Applies a new [`AppConfig`] and updates the resolved [`TuiTheme`].
    pub fn apply_config(&mut self, config: AppConfig) {
        self.theme = TuiTheme::from_config(&config.theme);
        self.visualizer = SpectrumAnalyzer::new(
            config.playback.visualizer.fft_size,
            config.playback.visualizer.band_count,
        );
        self.visualizer_bands = vec![0.0; config.playback.visualizer.band_count];
        self.config = config;
        self.needs_redraw = true;
    }

    /// Updates FFT spectrum bands from the lock-free audio tap when active and visible.
    ///
    /// Skips FFT computation when visualization is disabled, playback is not active,
    /// or the user is viewing a section without a visualizer to minimize CPU usage.
    pub fn update_visualizer(&mut self, tap: &AudioSampleTap) {
        let cfg = &self.config.playback.visualizer;
        if !cfg.enabled
            || self.playback.state != PlaybackState::Playing
            || self.active_section != NavSection::Home
        {
            if self.visualizer_bands.iter().any(|&v| v > 0.0) {
                self.visualizer.clear();
                self.visualizer_bands.fill(0.0);
                self.needs_redraw = true;
            }
            return;
        }
        let bands = self.visualizer.analyze_from_tap(tap, cfg);
        self.visualizer_bands.clear();
        self.visualizer_bands.extend_from_slice(bands);
        self.needs_redraw = true;
    }

    /// Cycles to the next built-in theme preset, updates [`TuiTheme`], and
    /// persists preferences when a config path is attached.
    pub fn cycle_theme_preset(&mut self) {
        let next_preset = self.config.theme.preset.next();
        self.config.theme = ThemeConfig::from_preset(next_preset);
        self.theme = TuiTheme::from_config(&self.config.theme);
        self.needs_redraw = true;
        if let Err(err) = self.persist_config() {
            tracing::warn!(error = %err, "failed to persist updated theme preference");
        }
    }

    /// Creates a [`TuiState`] preloaded with tracks, albums, artists, favorites,
    /// and recent history from `db`.
    pub fn from_database(db: &LibraryDatabase) -> Result<Self, LibraryError> {
        let mut state = Self::new();
        state.refresh_library(db)?;
        Ok(state)
    }

    /// Reloads library browser data from `db` and marks the UI for redraw.
    pub fn refresh_library(&mut self, db: &LibraryDatabase) -> Result<(), LibraryError> {
        self.library.load_from_database(db)?;
        if !self.search.query.trim().is_empty() {
            self.search.execute_database_search(db)?;
        }
        self.needs_redraw = true;
        Ok(())
    }

    /// Executes an indexed search against `db` for the current query.
    pub fn execute_search(&mut self, db: &LibraryDatabase) -> Result<(), LibraryError> {
        self.search.execute_database_search(db)?;
        self.needs_redraw = true;
        Ok(())
    }

    /// Synchronizes centralized playback state and marks `needs_redraw` only
    /// when visible playback fields changed.
    pub fn sync_playback(&mut self, snapshot: PlaybackSnapshot) {
        let changed = self.playback.revision != snapshot.revision
            || self.playback.state != snapshot.state
            || self.playback.position.as_secs() != snapshot.position.as_secs()
            || self.playback.volume_percent != snapshot.volume_percent
            || self.playback.muted != snapshot.muted
            || self.playback.last_error != snapshot.last_error;
        self.playback = snapshot;
        let art_changed = self.artwork.sync_for_track(self.playback.track.as_ref());
        if changed || art_changed {
            self.needs_redraw = true;
        }
    }

    /// Builds a formatted [`NowPlayingInfo`] view model from the current snapshot.
    pub fn now_playing(&self) -> NowPlayingInfo {
        NowPlayingInfo::from_snapshot(&self.playback)
    }

    /// Synchronizes playback queue contents, clamping the queue cursor and
    /// marking the UI for redraw only when the queue actually changed.
    pub fn sync_queue(&mut self, snapshot: QueueSnapshot) {
        let changed = self.queue != snapshot;
        self.queue = snapshot;
        self.queue_cursor.clamp(self.queue.len());
        if changed {
            self.needs_redraw = true;
        }
    }

    /// Returns the number of tracks in the playback queue.
    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Returns the selected queue position, or `None` when the queue is empty.
    pub fn selected_queue_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            None
        } else {
            Some(self.queue_cursor.index(self.queue.len()))
        }
    }

    /// Returns the track path selected in the active library section, if any.
    ///
    /// Only sections backed by individual tracks can enqueue a single item.
    pub fn selected_library_track_path(&self) -> Option<PathBuf> {
        if self.active_section == NavSection::Search {
            return self
                .search
                .selected_track()
                .map(|t| PathBuf::from(&t.source_path));
        }
        self.library.selected_track_path(self.active_section)
    }

    /// Applies a resolved [`TuiAction`] to `controller`, keeping UI state and the
    /// playback queue in sync afterward.
    ///
    /// Queue and playback mutations are best-effort: invalid transitions (for
    /// example seeking while stopped, or clearing the queue mid-playback) are
    /// reported to the caller instead of aborting the render loop.
    pub fn dispatch_controller_action(
        &mut self,
        action: TuiAction,
        controller: &PlaybackController,
    ) -> Result<(), AudioError> {
        let result = match action {
            TuiAction::QueueAddSelected if self.active_section == NavSection::Playlists => {
                if self.library.playlist_pane == PlaylistFocusPane::Tracks {
                    match self.selected_library_track_path() {
                        Some(path) => controller.enqueue(path).map(|_| ()),
                        None => Ok(()),
                    }
                } else {
                    Ok(())
                }
            }
            TuiAction::QueueAddSelected => match self.selected_library_track_path() {
                Some(path) => controller.enqueue(path).map(|_| ()),
                None => Ok(()),
            },
            TuiAction::QueueRemoveSelected if self.active_section == NavSection::Playlists => {
                Ok(())
            }
            TuiAction::QueueRemoveSelected => match self.selected_queue_index() {
                Some(index) => controller.remove_from_queue(index).map(|_| ()),
                None => Ok(()),
            },
            TuiAction::CycleReplayGainMode
            | TuiAction::ToggleReplayGainClipGuard
            | TuiAction::ReplayGainPreampDown
            | TuiAction::ReplayGainPreampUp => controller
                .set_replay_gain_config(self.config.playback.replay_gain)
                .map(|_| ()),
            TuiAction::ToggleEqualizer
            | TuiAction::CycleEqualizerPreset
            | TuiAction::EqualizerBandDown
            | TuiAction::EqualizerBandUp => controller
                .set_equalizer_config(self.config.playback.equalizer)
                .map(|_| ()),
            TuiAction::EqualizerPrevBand | TuiAction::EqualizerNextBand => Ok(()),
            TuiAction::QueueMoveUp if self.active_section == NavSection::Playlists => Ok(()),
            TuiAction::QueueMoveUp => {
                self.move_selected_queue_entry(controller, QueueMoveDirection::Up)
            }
            TuiAction::QueueMoveDown if self.active_section == NavSection::Playlists => Ok(()),
            TuiAction::QueueMoveDown => {
                self.move_selected_queue_entry(controller, QueueMoveDirection::Down)
            }
            TuiAction::QueueClear if self.active_section == NavSection::Playlists => Ok(()),
            TuiAction::QueueClear => {
                if self.queue.is_empty() {
                    Ok(())
                } else {
                    controller.clear_queue()
                }
            }
            TuiAction::SelectOrPlay if self.active_section == NavSection::Queue => {
                match self.selected_queue_index() {
                    Some(index) => controller.jump_to_queue_index(index).map(|_| ()),
                    None => Ok(()),
                }
            }
            other => {
                dispatch_playback_action(other, controller);
                Ok(())
            }
        };

        self.sync_playback(controller.snapshot());
        self.sync_queue(controller.queue_snapshot());
        result
    }

    /// Moves the selected queue entry one position, keeping the cursor on it.
    fn move_selected_queue_entry(
        &mut self,
        controller: &PlaybackController,
        direction: QueueMoveDirection,
    ) -> Result<(), AudioError> {
        let Some(index) = self.selected_queue_index() else {
            return Ok(());
        };
        let target = match direction {
            QueueMoveDirection::Up => index.checked_sub(1),
            QueueMoveDirection::Down => index.checked_add(1).filter(|&i| i < self.queue.len()),
        };
        let Some(target) = target else {
            return Ok(());
        };

        controller.move_in_queue(index, target)?;
        self.queue_cursor = ListCursor::at(target);
        Ok(())
    }

    /// Processes a single [`TuiInputEvent`], updates UI state, and returns the
    /// resolved [`TuiAction`] for optional controller dispatch.
    pub fn handle_event(&mut self, event: TuiInputEvent) -> TuiAction {
        match event {
            TuiInputEvent::Key(key) => {
                let action = resolve_key_action_with_config(
                    key,
                    self.focus,
                    self.show_help,
                    self.text_input_active,
                    &self.config.keybindings,
                );
                self.apply_action(action);
                action
            }
            TuiInputEvent::Resize(cols, rows) => {
                self.terminal_size = (cols, rows);
                self.artwork.handle_resize(None);
                self.needs_redraw = true;
                TuiAction::Noop
            }
            TuiInputEvent::Mouse(mouse) => {
                let _ = self.handle_mouse_event(mouse);
                TuiAction::Noop
            }
            TuiInputEvent::Tick => TuiAction::Noop,
        }
    }

    /// Handles a mouse click or scroll event and returns an optional seek target
    /// when the user clicks inside the playback progress bar.
    pub fn handle_mouse_event(&mut self, mouse: MouseEvent) -> Option<Duration> {
        if !self.config.tui.mouse_enabled || self.show_help || self.terminal_size.0 == 0 {
            return None;
        }

        let area = ratatui::layout::Rect::new(0, 0, self.terminal_size.0, self.terminal_size.1);
        let layout = DashboardLayout::compute(area);
        let col = mouse.column;
        let row = mouse.row;

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(sidebar) = layout.sidebar
                    && rect_contains(sidebar, col, row)
                {
                    self.focus = FocusRegion::Sidebar;
                    let inner_y = row.saturating_sub(sidebar.y + 1) as usize;
                    if let Some(section) = NavSection::ALL.get(inner_y).copied() {
                        self.active_section = section;
                        self.sync_queue_cursor_to_active_track();
                    }
                    self.needs_redraw = true;
                    return None;
                }

                if rect_contains(layout.playback_bar, col, row) {
                    self.focus = FocusRegion::PlaybackBar;
                    self.needs_redraw = true;
                    let np = self.now_playing();
                    if let Some(bar) = layout::progress_bar_rect(layout.playback_bar, &np)
                        && rect_contains(bar, col, row)
                        && let Some(dur) = self.playback.duration
                    {
                        return now_playing::seek_target_from_column(col, bar.x, bar.width, dur);
                    }
                    return None;
                }

                if rect_contains(layout.main_content, col, row) {
                    self.focus = FocusRegion::MainContent;
                    let inner_y = row.saturating_sub(layout.main_content.y + 1) as usize;
                    self.select_visible_row(inner_y, layout.main_content.height.saturating_sub(2));
                    self.needs_redraw = true;
                    return None;
                }
            }
            MouseEventKind::ScrollUp => {
                if let Some(sidebar) = layout.sidebar
                    && rect_contains(sidebar, col, row)
                {
                    self.active_section = self.active_section.previous();
                    self.sync_queue_cursor_to_active_track();
                    self.needs_redraw = true;
                } else if rect_contains(layout.main_content, col, row) {
                    self.navigate_list(NavDirection::Up);
                    self.needs_redraw = true;
                }
            }
            MouseEventKind::ScrollDown => {
                if let Some(sidebar) = layout.sidebar
                    && rect_contains(sidebar, col, row)
                {
                    self.active_section = self.active_section.next();
                    self.sync_queue_cursor_to_active_track();
                    self.needs_redraw = true;
                } else if rect_contains(layout.main_content, col, row) {
                    self.navigate_list(NavDirection::Down);
                    self.needs_redraw = true;
                }
            }
            _ => {}
        }

        None
    }

    fn select_visible_row(&mut self, visible_row: usize, viewport_height: u16) {
        let viewport = usize::from(viewport_height).max(1);
        match self.active_section {
            NavSection::Queue => {
                let len = self.queue.len();
                let selected = (len > 0).then(|| self.queue_cursor.index(len));
                let (window, _) = layout::visible_list_window(len, selected, viewport);
                let target = window.start + visible_row;
                if target < len {
                    self.queue_cursor.select(target, len);
                }
            }
            NavSection::Search => {
                let len = self.search.len();
                let selected = self.search.selected_index();
                let (window, _) = layout::visible_list_window(len, selected, viewport);
                let target = window.start + visible_row;
                if target < len {
                    self.search.select_index(target);
                }
            }
            section => {
                let len = self.library.section_len(section);
                let selected = self.library.selected_index(section);
                let (window, _) = layout::visible_list_window(len, selected, viewport);
                let target = window.start + visible_row;
                if target < len {
                    self.library.select_index(section, target);
                }
            }
        }
    }

    fn apply_action(&mut self, action: TuiAction) {
        match action {
            TuiAction::Quit => self.should_quit = true,
            TuiAction::ToggleHelp => {
                self.show_help = !self.show_help;
                self.needs_redraw = true;
            }
            TuiAction::CloseHelp => {
                self.show_help = false;
                self.needs_redraw = true;
            }
            TuiAction::CycleFocus => {
                self.focus = self.focus.next();
                self.needs_redraw = true;
            }
            TuiAction::FocusSidebar => {
                self.focus = FocusRegion::Sidebar;
                self.needs_redraw = true;
            }
            TuiAction::FocusMainContent => {
                self.focus = FocusRegion::MainContent;
                self.needs_redraw = true;
            }
            TuiAction::SidebarUp => {
                self.active_section = self.active_section.previous();
                self.sync_queue_cursor_to_active_track();
                self.needs_redraw = true;
            }
            TuiAction::SidebarDown => {
                self.active_section = self.active_section.next();
                self.sync_queue_cursor_to_active_track();
                self.needs_redraw = true;
            }
            TuiAction::ListUp => {
                self.navigate_list(NavDirection::Up);
                self.needs_redraw = true;
            }
            TuiAction::ListDown => {
                self.navigate_list(NavDirection::Down);
                self.needs_redraw = true;
            }
            TuiAction::ListPageUp => {
                self.navigate_list(NavDirection::PageUp);
                self.needs_redraw = true;
            }
            TuiAction::ListPageDown => {
                self.navigate_list(NavDirection::PageDown);
                self.needs_redraw = true;
            }
            TuiAction::ListFirst => {
                self.navigate_list(NavDirection::First);
                self.needs_redraw = true;
            }
            TuiAction::ListLast => {
                self.navigate_list(NavDirection::Last);
                self.needs_redraw = true;
            }
            TuiAction::ToggleShuffle => {
                self.shuffle_enabled = !self.shuffle_enabled;
                self.needs_redraw = true;
            }
            TuiAction::CycleRepeat => {
                self.repeat_mode = self.repeat_mode.next();
                self.needs_redraw = true;
            }
            TuiAction::OpenSearch => {
                self.active_section = NavSection::Search;
                self.focus = FocusRegion::MainContent;
                self.text_input_active = true;
                self.needs_redraw = true;
            }
            TuiAction::OpenLibrary => {
                self.active_section = NavSection::Library;
                self.focus = FocusRegion::MainContent;
                self.text_input_active = false;
                self.needs_redraw = true;
            }
            TuiAction::SearchInputChar(ch) => {
                if let Some(prompt) = self.playlist_prompt.as_mut() {
                    prompt.buffer.push(ch);
                } else {
                    self.search.push_char(ch);
                    self.search.execute_in_memory_search(&self.library);
                }
                self.needs_redraw = true;
            }
            TuiAction::SearchInputBackspace => {
                if let Some(prompt) = self.playlist_prompt.as_mut() {
                    if prompt.buffer.pop().is_some() {
                        self.needs_redraw = true;
                    }
                } else if self.search.pop_char() {
                    self.search.execute_in_memory_search(&self.library);
                    self.needs_redraw = true;
                }
            }
            TuiAction::SearchExitInput => {
                self.text_input_active = false;
                self.playlist_prompt = None;
                self.needs_redraw = true;
            }
            TuiAction::TextInputSubmit => {
                self.text_input_active = false;
                self.needs_redraw = true;
            }
            TuiAction::PlaylistCreatePrompt => {
                self.active_section = NavSection::Playlists;
                self.focus = FocusRegion::MainContent;
                self.library.playlist_pane = PlaylistFocusPane::Playlists;
                self.playlist_prompt = Some(PlaylistPrompt {
                    mode: PlaylistPromptMode::Create,
                    buffer: String::new(),
                });
                self.playlist_status = None;
                self.text_input_active = true;
                self.needs_redraw = true;
            }
            TuiAction::PlaylistRenamePrompt => {
                if let Some(pl) = self.library.selected_playlist() {
                    let id = pl.id;
                    let name = pl.name.clone();
                    self.active_section = NavSection::Playlists;
                    self.focus = FocusRegion::MainContent;
                    self.library.playlist_pane = PlaylistFocusPane::Playlists;
                    self.playlist_prompt = Some(PlaylistPrompt {
                        mode: PlaylistPromptMode::Rename(id),
                        buffer: name,
                    });
                    self.playlist_status = None;
                    self.text_input_active = true;
                    self.needs_redraw = true;
                }
            }
            TuiAction::PlaylistSaveQueue => {
                if self.queue.is_empty() {
                    self.playlist_status = Some("Queue is empty; nothing to save.".to_string());
                    self.needs_redraw = true;
                } else {
                    self.active_section = NavSection::Playlists;
                    self.focus = FocusRegion::MainContent;
                    self.library.playlist_pane = PlaylistFocusPane::Playlists;
                    self.playlist_prompt = Some(PlaylistPrompt {
                        mode: PlaylistPromptMode::SaveQueue,
                        buffer: String::new(),
                    });
                    self.playlist_status = None;
                    self.text_input_active = true;
                    self.needs_redraw = true;
                }
            }
            TuiAction::PlaylistSwitchPane => {
                if self.active_section == NavSection::Playlists {
                    self.library.switch_playlist_pane();
                    self.needs_redraw = true;
                }
            }
            TuiAction::CycleTheme => {
                self.cycle_theme_preset();
            }
            TuiAction::CycleReplayGainMode => self.cycle_replay_gain_mode(),
            TuiAction::ToggleReplayGainClipGuard => self.toggle_replay_gain_clip_guard(),
            TuiAction::ReplayGainPreampDown => self.step_replay_gain_preamp(-0.5),
            TuiAction::ReplayGainPreampUp => self.step_replay_gain_preamp(0.5),
            TuiAction::ToggleEqualizer => self.toggle_equalizer_enabled(),
            TuiAction::CycleEqualizerPreset => self.cycle_equalizer_preset(),
            TuiAction::EqualizerPrevBand => self.select_eq_band(-1),
            TuiAction::EqualizerNextBand => self.select_eq_band(1),
            TuiAction::EqualizerBandDown => self.step_selected_eq_band(-1.0),
            TuiAction::EqualizerBandUp => self.step_selected_eq_band(1.0),
            TuiAction::SelectOrPlay => {
                if self.active_section == NavSection::Settings
                    && self.focus == FocusRegion::MainContent
                {
                    self.cycle_theme_preset();
                }
            }
            TuiAction::PlaylistAddTrack
            | TuiAction::TogglePlayPause
            | TuiAction::NextTrack
            | TuiAction::PreviousTrack
            | TuiAction::SeekBackward
            | TuiAction::SeekForward
            | TuiAction::SeekPercent(_)
            | TuiAction::VolumeUp
            | TuiAction::VolumeDown
            | TuiAction::ToggleMute
            | TuiAction::ToggleFavorite
            | TuiAction::QueueAddSelected
            | TuiAction::QueueRemoveSelected
            | TuiAction::QueueMoveUp
            | TuiAction::QueueMoveDown
            | TuiAction::QueueClear
            | TuiAction::RescanLibrary
            | TuiAction::Noop => {}
        }
    }

    /// Executes playlist persistence, reordering, queue-bridge, and playback mutations
    /// against `db` and `controller`.
    pub fn apply_playlist_db_action(
        &mut self,
        action: TuiAction,
        db: &mut LibraryDatabase,
        controller: &PlaybackController,
    ) -> Result<(), LibraryError> {
        match action {
            TuiAction::TextInputSubmit => {
                if let Some(prompt) = self.playlist_prompt.take() {
                    match prompt.mode {
                        PlaylistPromptMode::Create => {
                            let created = db.create_playlist(&prompt.buffer)?;
                            self.library.load_from_database(db)?;
                            if let Some(pos) = self
                                .library
                                .playlists
                                .iter()
                                .position(|p| p.id == created.id)
                            {
                                self.library.select_index(NavSection::Playlists, pos);
                                self.library.reload_selected_playlist_tracks(db)?;
                            }
                            self.playlist_status =
                                Some(format!("Created playlist '{}'.", created.name));
                        }
                        PlaylistPromptMode::Rename(id) => {
                            if let Some(renamed) = db.rename_playlist(id, &prompt.buffer)? {
                                self.library.load_from_database(db)?;
                                self.playlist_status =
                                    Some(format!("Renamed playlist to '{}'.", renamed.name));
                            }
                        }
                        PlaylistPromptMode::SaveQueue => {
                            let queue = TrackQueue::new(self.queue.tracks.clone());
                            let saved = db.save_queue_as_playlist(&prompt.buffer, &queue)?;
                            self.library.load_from_database(db)?;
                            if let Some(pos) =
                                self.library.playlists.iter().position(|p| p.id == saved.id)
                            {
                                self.library.select_index(NavSection::Playlists, pos);
                                self.library.reload_selected_playlist_tracks(db)?;
                            }
                            self.playlist_status = Some(format!(
                                "Saved queue ({} tracks) to '{}'.",
                                saved.track_count, saved.name
                            ));
                        }
                    }
                    self.needs_redraw = true;
                }
            }
            TuiAction::PlaylistAddTrack => {
                let track_id = if self.active_section == NavSection::Search {
                    self.search.selected_track().map(|t| t.id)
                } else {
                    self.library.selected_track_id(self.active_section)
                };
                if let Some(track_id) = track_id {
                    let target_playlist = self
                        .library
                        .selected_playlist()
                        .or_else(|| self.library.playlists.first())
                        .cloned();
                    if let Some(pl) = target_playlist {
                        db.add_track_to_playlist(pl.id, track_id)?;
                        self.library.load_from_database(db)?;
                        self.playlist_status = Some(format!("Added track to '{}'.", pl.name));
                    } else {
                        self.playlist_status = Some(
                            "No playlist exists yet. Press 'N' in Playlists to create one."
                                .to_string(),
                        );
                    }
                    self.needs_redraw = true;
                }
            }
            TuiAction::QueueRemoveSelected if self.active_section == NavSection::Playlists => {
                match self.library.playlist_pane {
                    PlaylistFocusPane::Playlists => {
                        if let Some(pl) = self.library.selected_playlist().cloned() {
                            db.delete_playlist(pl.id)?;
                            self.library.load_from_database(db)?;
                            self.playlist_status = Some(format!("Deleted playlist '{}'.", pl.name));
                            self.needs_redraw = true;
                        }
                    }
                    PlaylistFocusPane::Tracks => {
                        if let (Some(pl), Some(pos)) = (
                            self.library.selected_playlist().cloned(),
                            self.library.selected_playlist_track_index(),
                        ) {
                            db.remove_track_from_playlist(pl.id, pos)?;
                            self.library.load_from_database(db)?;
                            self.playlist_status =
                                Some(format!("Removed track from '{}'.", pl.name));
                            self.needs_redraw = true;
                        }
                    }
                }
            }
            TuiAction::QueueMoveUp | TuiAction::QueueMoveDown
                if self.active_section == NavSection::Playlists
                    && self.library.playlist_pane == PlaylistFocusPane::Tracks =>
            {
                if let (Some(pl), Some(pos)) = (
                    self.library.selected_playlist().cloned(),
                    self.library.selected_playlist_track_index(),
                ) {
                    let target = if action == TuiAction::QueueMoveUp {
                        pos.checked_sub(1)
                    } else {
                        pos.checked_add(1)
                            .filter(|&i| i < self.library.playlist_tracks.len())
                    };
                    if let Some(target) = target {
                        db.reorder_playlist_track(pl.id, pos, target)?;
                        self.library.load_from_database(db)?;
                        self.library.select_index(NavSection::Playlists, target);
                        self.needs_redraw = true;
                    }
                }
            }
            TuiAction::QueueAddSelected
                if self.active_section == NavSection::Playlists
                    && self.library.playlist_pane == PlaylistFocusPane::Playlists =>
            {
                if let Some(pl) = self.library.selected_playlist().cloned() {
                    let loaded = db.load_playlist_tracks_for_queue(pl.id)?;
                    let count = loaded.paths.len();
                    for path in loaded.paths {
                        let _ = controller.enqueue(path);
                    }
                    self.sync_queue(controller.queue_snapshot());
                    self.playlist_status = Some(format!(
                        "Enqueued {count} track(s) from '{}'.",
                        loaded.playlist.name
                    ));
                    self.needs_redraw = true;
                }
            }
            TuiAction::SelectOrPlay if self.active_section == NavSection::Playlists => {
                if let Some(pl) = self.library.selected_playlist().cloned() {
                    let loaded = db.load_playlist_tracks_for_queue(pl.id)?;
                    if loaded.paths.is_empty() {
                        self.playlist_status = Some(format!(
                            "Playlist '{}' has no playable files on disk.",
                            loaded.playlist.name
                        ));
                    } else {
                        let start_idx = match self.library.playlist_pane {
                            PlaylistFocusPane::Playlists => 0,
                            PlaylistFocusPane::Tracks => self
                                .library
                                .selected_playlist_track_index()
                                .unwrap_or(0)
                                .min(loaded.paths.len() - 1),
                        };
                        let _ = controller.stop();
                        let _ = controller.clear_queue();
                        for path in &loaded.paths {
                            let _ = controller.enqueue(path.clone());
                        }
                        let _ = controller.jump_to_queue_index(start_idx);
                        self.sync_playback(controller.snapshot());
                        self.sync_queue(controller.queue_snapshot());
                        self.playlist_status = Some(format!(
                            "Loaded '{}' ({} playable tracks).",
                            loaded.playlist.name,
                            loaded.paths.len()
                        ));
                    }
                    self.needs_redraw = true;
                }
            }
            TuiAction::ListUp
            | TuiAction::ListDown
            | TuiAction::ListPageUp
            | TuiAction::ListPageDown
            | TuiAction::ListFirst
            | TuiAction::ListLast
                if self.active_section == NavSection::Playlists
                    && self.library.playlist_pane == PlaylistFocusPane::Playlists =>
            {
                self.library.reload_selected_playlist_tracks(db)?;
                self.needs_redraw = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// Routes list navigation to the active list view (`Queue`, `Search`, or `LibraryBrowser`).
    fn navigate_list(&mut self, direction: NavDirection) {
        if self.active_section == NavSection::Search {
            match direction {
                NavDirection::Up => self.search.select_previous(),
                NavDirection::Down => self.search.select_next(),
                NavDirection::PageUp => self.search.page_up(QUEUE_PAGE_STEP),
                NavDirection::PageDown => self.search.page_down(QUEUE_PAGE_STEP),
                NavDirection::First => self.search.select_first(),
                NavDirection::Last => self.search.select_last(),
            }
            return;
        }
        if self.active_section == NavSection::Queue {
            let len = self.queue.len();
            match direction {
                NavDirection::Up => self.queue_cursor.previous(len),
                NavDirection::Down => self.queue_cursor.next(len),
                NavDirection::PageUp => self.queue_cursor.page_up(len, QUEUE_PAGE_STEP),
                NavDirection::PageDown => self.queue_cursor.page_down(len, QUEUE_PAGE_STEP),
                NavDirection::First => self.queue_cursor.first(),
                NavDirection::Last => self.queue_cursor.last(len),
            }
            return;
        }

        match direction {
            NavDirection::Up => self.library.select_previous(self.active_section),
            NavDirection::Down => self.library.select_next(self.active_section),
            NavDirection::PageUp => self.library.page_up(self.active_section, QUEUE_PAGE_STEP),
            NavDirection::PageDown => self.library.page_down(self.active_section, QUEUE_PAGE_STEP),
            NavDirection::First => self.library.select_first(self.active_section),
            NavDirection::Last => self.library.select_last(self.active_section),
        }
    }

    /// Parks the queue cursor on the active track when the Queue section is opened.
    fn sync_queue_cursor_to_active_track(&mut self) {
        if self.active_section != NavSection::Queue {
            return;
        }
        if let Some(index) = self.queue.current_index.filter(|&i| i < self.queue.len()) {
            self.queue_cursor = ListCursor::at(index);
        }
    }
}

/// Launches the interactive terminal user interface on the current TTY and
/// guarantees terminal restoration upon exit or error.
pub fn run_tui(shutdown: Arc<AtomicBool>) -> Result<(), TuiError> {
    run_tui_with_controller(PlaybackController::new(), shutdown)
}

/// Launches the interactive terminal user interface connected to `controller`,
/// loading persisted preferences and saving TUI changes to the default config file.
pub fn run_tui_with_controller(
    controller: PlaybackController,
    shutdown: Arc<AtomicBool>,
) -> Result<(), TuiError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(TuiError::NotATerminal);
    }

    let config_path = AppConfig::default_config_path();
    let (config, _report) = AppConfig::load_or_default_with_report(&config_path, true, true);
    let _ = controller.set_volume_percent(config.playback.default_volume_percent);
    controller.set_output_device_preference(config.playback.output_device.clone());
    controller.set_output_backend(config.playback.output_backend);
    controller.set_output_mode(config.playback.output_mode);
    controller.set_resample_quality(config.playback.resample_quality);
    controller.set_auto_reconnect(config.playback.auto_reconnect);
    let _media_controls = crate::media_controls::MediaControlsHandle::start(
        &controller,
        config.playback.media_controls,
        Arc::clone(&shutdown),
    );
    let _ = controller.set_replay_gain_config(config.playback.replay_gain);
    let _ = controller.set_equalizer_config(config.playback.equalizer);

    let mut initial_state = TuiState::from_config(config).with_config_path(config_path);
    let db_path = LibraryDatabase::default_path();
    if let Ok(db) = LibraryDatabase::open(&db_path) {
        let _ = initial_state.refresh_library(&db);
    }
    let mouse_enabled = initial_state.config.tui.mouse_enabled;
    let mut terminal = TuiTerminal::enter_with_mouse(mouse_enabled)?;
    let result = run_tui_loop_with_state_and_db(
        &mut terminal,
        &controller,
        shutdown,
        DEFAULT_TICK_RATE,
        initial_state,
        db_path,
    );
    let restore_res = terminal.restore();

    result?;
    restore_res?;
    Ok(())
}

/// Executes the event-driven rendering loop against an initialized [`TuiTerminal`].
pub fn run_tui_loop<B: Backend>(
    terminal: &mut TuiTerminal<B>,
    shutdown: Arc<AtomicBool>,
    tick_rate: Duration,
) -> Result<TuiState, TuiError> {
    let controller = PlaybackController::new();
    run_tui_loop_with_controller(terminal, &controller, shutdown, tick_rate)
}

/// Executes the event-driven rendering loop synchronized with `controller`.
pub fn run_tui_loop_with_controller<B: Backend>(
    terminal: &mut TuiTerminal<B>,
    controller: &PlaybackController,
    shutdown: Arc<AtomicBool>,
    tick_rate: Duration,
) -> Result<TuiState, TuiError> {
    run_tui_loop_with_state(terminal, controller, shutdown, tick_rate, TuiState::new())
}

struct ActiveLibraryScan {
    handle: crate::library::BackgroundScanHandle,
    roots: Vec<PathBuf>,
    db_path: PathBuf,
    last_discovered: usize,
}

impl ActiveLibraryScan {
    fn start(roots: Vec<PathBuf>, verify_headers: bool, db_path: PathBuf) -> Self {
        let options = crate::library::ScanOptions {
            verify_headers,
            ..Default::default()
        };
        let handle = crate::library::spawn_directory_scan(roots.clone(), options);
        Self {
            handle,
            roots,
            db_path,
            last_discovered: 0,
        }
    }

    fn poll_progress(&mut self, state: &mut TuiState) -> bool {
        let discovered = self.handle.progress().discovered_tracks();
        if discovered != self.last_discovered || state.scan_status.is_none() {
            self.last_discovered = discovered;
            state.scan_status = Some(format!("Scanning ({discovered} tracks)..."));
            state.needs_redraw = true;
        }
        self.handle.is_finished()
    }

    fn finish(self, state: &mut TuiState) {
        match self.handle.join() {
            Ok(summary) if summary.cancelled => {
                state.scan_status = Some("Scan cancelled".to_string());
            }
            Ok(summary) => {
                match LibraryDatabase::open(&self.db_path).and_then(|mut db| {
                    let idx = crate::library::index_scan_summary(
                        &mut db,
                        &self.roots,
                        &summary,
                        &crate::library::IndexOptions::default(),
                    )?;
                    state.refresh_library(&db)?;
                    Ok(idx)
                }) {
                    Ok(idx) => {
                        state.scan_status = Some(format!(
                            "Scan complete (+{} / {} unchanged)",
                            idx.added_tracks, idx.unchanged_tracks
                        ));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to index background library scan");
                        state.scan_status = Some("Scan failed (DB error)".to_string());
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "background library scan failed");
                state.scan_status = Some("Scan failed".to_string());
            }
        }
        state.needs_redraw = true;
    }

    fn cancel(self) {
        self.handle.cancel();
    }
}

fn start_tui_scan_if_configured(
    state: &mut TuiState,
    db_path: &std::path::Path,
    explicit_request: bool,
) -> Option<ActiveLibraryScan> {
    if state.config.library.paths.is_empty() {
        if explicit_request {
            state.scan_status = Some("No [library].paths configured".to_string());
            state.needs_redraw = true;
        }
        return None;
    }
    state.scan_status = Some("Scanning (0 tracks)...".to_string());
    state.needs_redraw = true;
    Some(ActiveLibraryScan::start(
        state.config.library.paths.clone(),
        state.config.library.verify_headers,
        db_path.to_path_buf(),
    ))
}

fn run_tui_loop_with_state<B: Backend>(
    terminal: &mut TuiTerminal<B>,
    controller: &PlaybackController,
    shutdown: Arc<AtomicBool>,
    tick_rate: Duration,
    state: TuiState,
) -> Result<TuiState, TuiError> {
    run_tui_loop_with_state_and_db(
        terminal,
        controller,
        shutdown,
        tick_rate,
        state,
        LibraryDatabase::default_path(),
    )
}

fn run_tui_loop_with_state_and_db<B: Backend>(
    terminal: &mut TuiTerminal<B>,
    controller: &PlaybackController,
    shutdown: Arc<AtomicBool>,
    tick_rate: Duration,
    mut state: TuiState,
    db_path: PathBuf,
) -> Result<TuiState, TuiError> {
    let sample_tap = controller.sample_tap();
    sample_tap.set_enabled(state.config.playback.visualizer.enabled);
    state.sync_playback(controller.snapshot());
    state.sync_queue(controller.queue_snapshot());
    if let Ok(area) = terminal.inner().size() {
        state.terminal_size = (area.width, area.height);
    }

    let mut playlist_db = LibraryDatabase::open(&db_path).ok();
    if let Some(db) = playlist_db.as_ref() {
        let _ = state.library.load_from_database(db);
    }

    let mut active_scan = if state.config.library.scan_on_startup {
        start_tui_scan_if_configured(&mut state, &db_path, false)
    } else {
        None
    };

    let mut last_tick = Instant::now();

    while !state.should_quit && !shutdown.load(Ordering::Acquire) {
        if state.needs_redraw {
            terminal
                .inner_mut()
                .draw(|frame| render_frame(frame, &state))?;
            state.rendered_frames = state.rendered_frames.saturating_add(1);
            state.needs_redraw = false;
        }

        let timeout = tick_rate.saturating_sub(last_tick.elapsed());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) => {
                    let action = state.handle_event(TuiInputEvent::Key(key));
                    if action == TuiAction::RescanLibrary && active_scan.is_none() {
                        active_scan = start_tui_scan_if_configured(&mut state, &db_path, true);
                    }
                    if let Some(db) = playlist_db.as_mut()
                        && let Err(err) = state.apply_playlist_db_action(action, db, controller)
                    {
                        state.playlist_status = Some(err.to_string());
                        state.needs_redraw = true;
                    }
                    // Queue/playback rejections are non-fatal: the next tick
                    // re-synchronizes from the controller's authoritative state.
                    let _ = state.dispatch_controller_action(action, controller);
                }
                Event::Resize(cols, rows) => {
                    state.handle_event(TuiInputEvent::Resize(cols, rows));
                }
                Event::Mouse(mouse) => {
                    if let Some(seek_target) = state.handle_mouse_event(mouse) {
                        let _ = controller.seek(seek_target);
                    }
                }
                _ => {}
            }
        }

        if last_tick.elapsed() >= tick_rate {
            state.handle_event(TuiInputEvent::Tick);
            state.sync_playback(controller.snapshot());
            state.sync_queue(controller.queue_snapshot());
            state.update_visualizer(&sample_tap);
            if let Some(scan) = active_scan.as_mut()
                && scan.poll_progress(&mut state)
                && let Some(finished) = active_scan.take()
            {
                finished.finish(&mut state);
            }
            last_tick = Instant::now();
        }
    }

    if let Some(scan) = active_scan.take() {
        scan.cancel();
    }

    Ok(state)
}

/// Renders the Termwave dashboard layout into `frame`.
pub fn render_frame(frame: &mut Frame, state: &TuiState) {
    render_dashboard(frame, state);
}

fn rect_contains(rect: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use super::*;

    fn render_to_string(width: u16, height: u16, state: &TuiState) -> String {
        let backend = TestBackend::new(width, height);
        let mut tui_terminal = TuiTerminal::with_backend(backend).unwrap();
        tui_terminal
            .inner_mut()
            .draw(|frame| render_frame(frame, state))
            .unwrap();
        tui_terminal
            .inner()
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn renders_dashboard_header_sidebar_main_and_playback_bar() {
        let state = TuiState {
            terminal_size: (100, 30),
            ..TuiState::default()
        };

        let content = render_to_string(100, 30, &state);
        assert!(content.contains("TERMWAVE"));
        assert!(content.contains("Navigation"));
        assert!(content.contains("Library"));
        assert!(content.contains("Artists"));
        assert!(content.contains("Albums"));
        assert!(content.contains("Favorites"));
        assert!(content.contains("Now Playing"));
        assert!(content.contains("Stopped"));
    }

    #[test]
    fn supports_responsive_resizing_including_compact_viewports() {
        let wide = DashboardLayout::compute(Rect::new(0, 0, 120, 40));
        assert!(wide.sidebar.is_some());
        assert_eq!(wide.sidebar.unwrap().width, 22);
        assert_eq!(wide.header.height, 1);
        assert_eq!(wide.main_content.height, 34);
        assert_eq!(wide.playback_bar.height, 5);

        let medium = DashboardLayout::compute(Rect::new(0, 0, 60, 14));
        assert!(medium.sidebar.is_some());
        assert_eq!(medium.sidebar.unwrap().width, 17);
        assert_eq!(medium.playback_bar.height, 4);

        // Ultra-compact viewport collapses sidebar without panicking
        let narrow = DashboardLayout::compute(Rect::new(0, 0, 36, 10));
        assert!(narrow.sidebar.is_none());
        assert_eq!(narrow.header.height, 1);

        let state = TuiState {
            terminal_size: (36, 10),
            ..TuiState::default()
        };
        let compact_render = render_to_string(36, 10, &state);
        assert!(compact_render.contains("TERMWAVE"));
    }

    #[test]
    fn navigates_sidebar_sections_and_cycles_focus() {
        let mut state = TuiState::default();
        assert_eq!(state.focus, FocusRegion::Sidebar);
        assert_eq!(state.active_section, NavSection::Library);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.active_section, NavSection::Artists);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Up,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.active_section, NavSection::Library);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.focus, FocusRegion::MainContent);
    }

    #[test]
    fn renders_database_library_views_and_supports_keyboard_navigation() {
        use crate::library::{LibraryDatabase, NewTrackRecord};

        let db = LibraryDatabase::open_in_memory().unwrap();
        let artist = db.upsert_artist("Miles Davis").unwrap();
        let album = db
            .upsert_album("Kind of Blue", Some(artist.id), Some(1959), None)
            .unwrap();
        db.upsert_track(&NewTrackRecord {
            source_path: "/music/so_what.flac".to_string(),
            title: Some("So What".to_string()),
            artist: Some("Miles Davis".to_string()),
            album: Some("Kind of Blue".to_string()),
            album_artist: None,
            artist_id: Some(artist.id),
            album_id: Some(album.id),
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

        let mut state = TuiState::from_database(&db).unwrap();
        state.terminal_size = (100, 30);

        // Library tracks render
        let library_render = render_to_string(100, 30, &state);
        assert!(library_render.contains("So What"));
        assert!(library_render.contains("Miles Davis"));
        assert!(library_render.contains("09:22"));

        // Enter focuses MainContent; Esc returns focus to Sidebar
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.focus, FocusRegion::MainContent);
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.focus, FocusRegion::Sidebar);
        assert!(!state.should_quit);

        // Switch to Albums and render
        state.active_section = NavSection::Albums;
        let albums_render = render_to_string(100, 30, &state);
        assert!(albums_render.contains("Kind of Blue"));
        assert!(albums_render.contains("1959"));

        // Switch to Artists and render
        state.active_section = NavSection::Artists;
        let artists_render = render_to_string(100, 30, &state);
        assert!(artists_render.contains("Miles Davis"));
        assert!(artists_render.contains("1 track(s)"));
    }

    #[test]
    fn handles_resize_quit_keys_and_avoids_redundant_redraws() {
        let mut state = TuiState::default();
        assert!(state.needs_redraw);
        state.needs_redraw = false;

        // Tick alone should not force redundant redraws when idle
        state.handle_event(TuiInputEvent::Tick);
        assert!(!state.needs_redraw);

        // Resize triggers redraw and updates dimensions
        state.handle_event(TuiInputEvent::Resize(120, 40));
        assert!(state.needs_redraw);
        assert_eq!(state.terminal_size, (120, 40));

        // Non-press key events (Release/Repeat) should not trigger quit
        let release_q = KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        state.handle_event(TuiInputEvent::Key(release_q));
        assert!(!state.should_quit);

        // Pressing 'q' sets should_quit
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )));
        assert!(state.should_quit);

        // Ctrl+C also sets should_quit
        let mut state2 = TuiState::default();
        state2.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(state2.should_quit);
    }

    #[test]
    fn terminal_guard_restore_is_idempotent() {
        let backend = TestBackend::new(40, 12);
        let mut tui_terminal = TuiTerminal::with_backend(backend).unwrap();
        tui_terminal.restore().unwrap();
        // Calling restore multiple times or dropping afterward must succeed cleanly
        tui_terminal.restore().unwrap();
    }

    #[test]
    fn toggles_help_overlay_shuffle_repeat_and_quick_jumps() {
        let mut state = TuiState::new();
        state.terminal_size = (100, 30);

        // Toggle help overlay with '?'
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('?'),
            KeyModifiers::NONE,
        )));
        assert!(state.show_help);
        let help_render = render_to_string(100, 30, &state);
        assert!(help_render.contains("Keyboard Shortcuts"));
        assert!(help_render.contains("Play / Pause"));

        // Pressing 'q' while help is open closes help without quitting
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )));
        assert!(!state.show_help);
        assert!(!state.should_quit);

        // Toggle shuffle and repeat
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        )));
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        )));
        assert!(state.shuffle_enabled);
        assert_eq!(state.repeat_mode, RepeatMode::All);

        // Quick jump to Search ('/'), exit input mode ('Esc'), and jump to Library ('l')
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
        )));
        assert_eq!(state.active_section, NavSection::Search);
        assert_eq!(state.focus, FocusRegion::MainContent);
        assert!(state.text_input_active);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(!state.text_input_active);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('l'),
            KeyModifiers::NONE,
        )));
        assert_eq!(state.active_section, NavSection::Library);
        assert_eq!(state.focus, FocusRegion::MainContent);
    }

    #[test]
    fn drives_queue_add_remove_reorder_and_clear_through_the_tui() {
        use crate::audio::PlaybackController;

        let db = LibraryDatabase::open_in_memory().unwrap();
        for (index, name) in ["one.flac", "two.flac", "three.flac"].iter().enumerate() {
            db.upsert_track(&crate::library::NewTrackRecord {
                source_path: format!("/music/{name}"),
                title: Some(name.trim_end_matches(".flac").to_string()),
                artist: Some("Artist".to_string()),
                album: Some("Album".to_string()),
                album_artist: None,
                artist_id: None,
                album_id: None,
                genre: None,
                duration_ms: Some(180_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 1000,
                track_number: Some(index as u32 + 1),
                disc_number: Some(1),
                last_modified: Some(1),
                ..Default::default()
            })
            .unwrap();
        }

        let mut state = TuiState::from_database(&db).unwrap();
        state.terminal_size = (100, 30);
        state.focus = FocusRegion::MainContent;
        let controller = PlaybackController::new();

        // 'a' appends the selected library track and the queue view reflects it.
        state
            .dispatch_controller_action(TuiAction::QueueAddSelected, &controller)
            .unwrap();
        assert_eq!(state.queue_len(), 1);
        assert_eq!(
            state.selected_library_track_path(),
            Some(std::path::PathBuf::from("/music/one.flac"))
        );

        // Move the library selection and append two more tracks.
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )));
        state
            .dispatch_controller_action(TuiAction::QueueAddSelected, &controller)
            .unwrap();
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )));
        state
            .dispatch_controller_action(TuiAction::QueueAddSelected, &controller)
            .unwrap();
        assert_eq!(state.queue_len(), 3);
        assert_eq!(controller.track_count(), 3);

        // The Queue section renders queued entries with the active track marked.
        state.active_section = NavSection::Queue;
        state.focus = FocusRegion::MainContent;
        let rendered = render_to_string(100, 30, &state);
        assert!(rendered.contains("one.flac"));
        assert!(rendered.contains("three.flac"));
        assert!(rendered.contains("[playing]"));
        assert!(rendered.contains("Queue (1/3)"));

        // Up/Down in the Queue section moves the queue cursor, not the library.
        let library_index_before = state.library.selected_index(NavSection::Library);
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )));
        assert_eq!(state.selected_queue_index(), Some(1));
        assert_eq!(
            state.library.selected_index(NavSection::Library),
            library_index_before
        );

        // 'J' moves the selected entry down and the cursor follows it.
        state
            .dispatch_controller_action(TuiAction::QueueMoveDown, &controller)
            .unwrap();
        assert_eq!(state.selected_queue_index(), Some(2));
        assert_eq!(
            controller.queue_snapshot().tracks,
            vec![
                std::path::PathBuf::from("/music/one.flac"),
                std::path::PathBuf::from("/music/three.flac"),
                std::path::PathBuf::from("/music/two.flac"),
            ]
        );

        // 'K' moves it back up.
        state
            .dispatch_controller_action(TuiAction::QueueMoveUp, &controller)
            .unwrap();
        assert_eq!(state.selected_queue_index(), Some(1));
        assert_eq!(
            controller.queue_snapshot().tracks[1],
            std::path::PathBuf::from("/music/two.flac")
        );

        // 'd' removes the selected entry.
        state
            .dispatch_controller_action(TuiAction::QueueRemoveSelected, &controller)
            .unwrap();
        assert_eq!(state.queue_len(), 2);
        assert_eq!(controller.track_count(), 2);

        // Removing the active entry while stopped is allowed.
        state.queue_cursor = ListCursor::at(0);
        state
            .dispatch_controller_action(TuiAction::QueueRemoveSelected, &controller)
            .unwrap();
        assert_eq!(state.queue_len(), 1);

        // 'c' clears the remaining queue and the empty-state hint renders.
        state
            .dispatch_controller_action(TuiAction::QueueClear, &controller)
            .unwrap();
        assert!(state.queue.is_empty());
        assert_eq!(controller.track_count(), 0);
        let cleared = render_to_string(100, 30, &state);
        assert!(cleared.contains("Playback queue is empty."));
    }

    #[test]
    fn queue_actions_are_noops_when_nothing_is_selected_or_queued() {
        let mut state = TuiState::new();
        let controller = PlaybackController::new();

        // No library track and no queue: every queue action is a silent no-op.
        for action in [
            TuiAction::QueueAddSelected,
            TuiAction::QueueRemoveSelected,
            TuiAction::QueueMoveUp,
            TuiAction::QueueMoveDown,
            TuiAction::QueueClear,
            TuiAction::SelectOrPlay,
        ] {
            assert!(
                state
                    .dispatch_controller_action(action, &controller)
                    .is_ok(),
                "unexpected error for {action:?}"
            );
        }
        assert!(state.queue.is_empty());
        assert_eq!(state.selected_queue_index(), None);

        // Queue mutations rejected by the controller surface as errors without
        // corrupting UI state.
        controller.enqueue("a.flac").unwrap();
        controller.enqueue("b.flac").unwrap();
        state.sync_queue(controller.queue_snapshot());
        controller.set_state_for_test(crate::audio::PlaybackState::Playing);
        let err = state
            .dispatch_controller_action(TuiAction::QueueClear, &controller)
            .unwrap_err();
        assert!(matches!(err, crate::audio::AudioError::InvalidState(_)));
        assert_eq!(state.queue_len(), 2);
    }

    #[test]
    fn sync_playback_throttles_subsecond_redraws_and_renders_progress_bar() {
        let mut state = TuiState::new();
        state.terminal_size = (100, 30);
        state.needs_redraw = false;

        let mut snap = PlaybackController::new().snapshot();
        snap.position = Duration::from_millis(10_200);
        snap.duration = Some(Duration::from_secs(100));
        state.sync_playback(snap.clone());
        assert!(state.needs_redraw);
        state.needs_redraw = false;

        // Sub-second advance within same displayed second (10s) must NOT force redraw
        snap.position = Duration::from_millis(10_850);
        state.sync_playback(snap.clone());
        assert!(!state.needs_redraw);

        // Crossing into second 11 triggers redraw
        snap.position = Duration::from_millis(11_050);
        state.sync_playback(snap);
        assert!(state.needs_redraw);

        let rendered = render_to_string(100, 30, &state);
        assert!(rendered.contains("00:11"));
        assert!(rendered.contains("01:40"));
    }

    #[test]
    fn interactive_search_filters_renders_and_supports_keyboard_selection() {
        use crate::library::{LibraryDatabase, NewTrackRecord};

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

        let mut state = TuiState::from_database(&db).unwrap();
        state.terminal_size = (100, 30);

        // Press '/' to open Search in typing mode
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
        )));
        assert_eq!(state.active_section, NavSection::Search);
        assert_eq!(state.focus, FocusRegion::MainContent);
        assert!(state.text_input_active);

        // Type "billie"
        for ch in "billie".chars() {
            state.handle_event(TuiInputEvent::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
        }
        assert_eq!(state.search.query, "billie");
        assert_eq!(state.search.len(), 1);

        let rendered = render_to_string(100, 30, &state);
        assert!(rendered.contains("billie"));
        assert!(rendered.contains("Billie Jean"));
        assert!(rendered.contains("[Track]"));

        // Esc exits typing mode while keeping focus on results
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(!state.text_input_active);
        assert_eq!(state.focus, FocusRegion::MainContent);

        // Selected track path resolves for enqueueing
        assert_eq!(
            state.selected_library_track_path(),
            Some(PathBuf::from("/music/billie_jean.flac"))
        );
    }

    #[test]
    fn renders_settings_cycles_theme_presets_and_uses_custom_keybindings() {
        use crate::config::ThemePreset;

        let mut cfg = AppConfig::default();
        cfg.keybindings.quit = "x".into();
        let mut state = TuiState::from_config(cfg);
        state.terminal_size = (100, 30);
        state.active_section = NavSection::Settings;
        state.focus = FocusRegion::MainContent;

        let rendered = render_to_string(100, 30, &state);
        assert!(rendered.contains("Themes & Preferences"));
        assert!(rendered.contains("Midnight"));

        // Pressing 't' cycles theme preset to Ocean
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));
        assert_eq!(state.config.theme.preset, ThemePreset::Ocean);
        let ocean_render = render_to_string(100, 30, &state);
        assert!(ocean_render.contains("Ocean"));

        // Custom quit key 'x' triggers Quit while old 'q' does not
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )));
        assert!(!state.should_quit);
        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )));
        assert!(state.should_quit);
    }

    #[test]
    fn renders_home_artwork_placeholder_and_handles_compact_resize() {
        let mut state = TuiState::new();
        state.terminal_size = (100, 30);
        state.active_section = NavSection::Home;

        let wide_render = render_to_string(100, 30, &state);
        assert!(wide_render.contains("Artwork"));
        assert!(wide_render.contains("No Artwork"));

        // Compact viewport omits side artwork pane cleanly without panicking
        let compact_render = render_to_string(50, 14, &state);
        assert!(compact_render.contains("Library Overview"));
    }

    #[test]
    fn renders_large_library_and_queue_via_viewport_window_smoothly() {
        use crate::library::{AlbumRecord, ArtistRecord, TrackRecord};

        let mut state = TuiState::new();
        state.terminal_size = (100, 24);
        state.library.tracks = (0..5_000)
            .map(|i| TrackRecord {
                id: i + 1,
                source_path: format!("music/artist_{}/track_{i:04}.flac", i % 500),
                title: Some(format!("Track {i:04}")),
                artist: Some(format!("Artist {}", i % 500)),
                album: Some(format!("Album {}", i % 1000)),
                album_artist: None,
                artist_id: Some((i % 500) + 1),
                album_id: Some((i % 1000) + 1),
                genre: None,
                duration_ms: Some(210_000),
                codec: "FLAC".into(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 10_000_000,
                track_number: Some(1),
                disc_number: Some(1),
                date_added: 0,
                last_modified: None,
                source_file_path: None,
                track_start_ms: None,
                track_end_ms: None,
            })
            .collect();
        state.library.albums = (0..1_000)
            .map(|i| AlbumRecord {
                id: i + 1,
                name: format!("Album {i:04}"),
                artist_id: Some((i % 500) + 1),
                release_year: Some(2020),
                artwork_ref: None,
            })
            .collect();
        state.library.artists = (0..500)
            .map(|i| ArtistRecord {
                id: i + 1,
                name: format!("Artist {i:04}"),
            })
            .collect();

        // Jump halfway down 5,000 tracks and render across Library, Albums, and Artists
        state.active_section = NavSection::Library;
        state.library.page_down(NavSection::Library, 2_500);
        let lib_frame = render_to_string(100, 24, &state);
        assert!(lib_frame.contains("Track 2500"));
        assert!(!lib_frame.contains("Track 0000"));

        state.active_section = NavSection::Albums;
        state.library.page_down(NavSection::Albums, 500);
        let album_frame = render_to_string(100, 24, &state);
        assert!(album_frame.contains("Album 0500"));

        state.active_section = NavSection::Artists;
        state.library.page_down(NavSection::Artists, 250);
        let artist_frame = render_to_string(100, 24, &state);
        assert!(artist_frame.contains("Artist 0250"));
    }

    #[test]
    fn persists_theme_changes_when_config_path_is_attached() {
        use crate::config::ThemePreset;

        let temp_dir = std::env::temp_dir().join("termwave_phase54_tui_persist");
        let _ = std::fs::remove_dir_all(&temp_dir);
        let cfg_path = temp_dir.join("config.toml");

        let mut state = TuiState::new().with_config_path(&cfg_path);
        assert_eq!(state.config.theme.preset, ThemePreset::Midnight);

        state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
        )));
        assert_eq!(state.config.theme.preset, ThemePreset::Ocean);
        assert!(cfg_path.exists());

        let reloaded = AppConfig::load(&cfg_path).expect("reload persisted TUI config");
        assert_eq!(reloaded.theme.preset, ThemePreset::Ocean);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn background_tui_scan_indexes_tracks_and_updates_browser() {
        let dir = std::env::temp_dir().join(format!(
            "termwave_tui_bg_scan_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let music_dir = dir.join("music");
        std::fs::create_dir_all(&music_dir).unwrap();
        let db_path = dir.join("library.db");

        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("sine_16bit_44100_stereo.flac");
        std::fs::copy(&fixture, music_dir.join("bg_track.flac")).unwrap();

        let mut cfg = AppConfig::default();
        cfg.library.paths = vec![music_dir];
        let mut state = TuiState::from_config(cfg);

        assert_eq!(
            state.handle_event(TuiInputEvent::Key(KeyEvent::new(
                KeyCode::Char('u'),
                KeyModifiers::NONE
            ))),
            TuiAction::RescanLibrary
        );

        let mut scan = start_tui_scan_if_configured(&mut state, &db_path, true)
            .expect("scan should start when paths configured");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !scan.poll_progress(&mut state) {
            assert!(std::time::Instant::now() < deadline, "scan timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        scan.finish(&mut state);

        assert_eq!(state.library.tracks.len(), 1);
        assert!(
            state
                .scan_status
                .as_deref()
                .is_some_and(|s| s.contains("Scan complete"))
        );

        let header = render_to_string(120, 24, &state);
        assert!(header.contains("Scan complete"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_replay_gain_controls_update_controller_ui_and_persist() {
        let temp_dir = std::env::temp_dir().join(format!(
            "termwave_tui_rg_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg_path = temp_dir.join("config.toml");

        let controller = PlaybackController::new();
        let mut state = TuiState::new().with_config_path(&cfg_path);
        state.active_section = NavSection::Settings;

        let a1 = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a1, TuiAction::CycleReplayGainMode);
        state.dispatch_controller_action(a1, &controller).unwrap();
        assert_eq!(controller.replay_gain_config().mode, ReplayGainMode::Track);

        let a2 = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a2, TuiAction::ToggleReplayGainClipGuard);
        state.dispatch_controller_action(a2, &controller).unwrap();
        assert!(!controller.replay_gain_config().prevent_clipping);

        let a3 = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('}'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a3, TuiAction::ReplayGainPreampUp);
        state.dispatch_controller_action(a3, &controller).unwrap();
        assert!((controller.replay_gain_config().preamp_db - 0.5).abs() < f32::EPSILON);

        let rendered = render_to_string(120, 30, &state);
        assert!(rendered.contains("ReplayGain:"));
        assert!(rendered.contains("Track"));
        assert!(rendered.contains("+0.5 dB"));

        let reloaded = AppConfig::load(&cfg_path).expect("reload ReplayGain config");
        assert_eq!(reloaded.playback.replay_gain.mode, ReplayGainMode::Track);
        assert!(!reloaded.playback.replay_gain.prevent_clipping);
        assert!((reloaded.playback.replay_gain.preamp_db - 0.5).abs() < f32::EPSILON);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn interactive_equalizer_controls_update_controller_ui_and_persist() {
        use crate::audio::EqualizerPreset;

        let temp_dir = std::env::temp_dir().join(format!(
            "termwave_tui_eq_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg_path = temp_dir.join("config.toml");

        let controller = PlaybackController::new();
        let mut state = TuiState::new().with_config_path(&cfg_path);
        assert!(state.config.playback.equalizer.is_neutral());
        state.active_section = NavSection::Settings;

        let a_toggle = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('e'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a_toggle, TuiAction::ToggleEqualizer);
        state
            .dispatch_controller_action(a_toggle, &controller)
            .unwrap();
        assert!(controller.equalizer_config().enabled);

        let a_preset = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a_preset, TuiAction::CycleEqualizerPreset);
        state
            .dispatch_controller_action(a_preset, &controller)
            .unwrap();
        assert_eq!(controller.equalizer_config().preset, EqualizerPreset::Rock);

        let a_next = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('.'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a_next, TuiAction::EqualizerNextBand);
        assert_eq!(state.selected_eq_band, 1);

        let a_up = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('>'),
            KeyModifiers::NONE,
        )));
        assert_eq!(a_up, TuiAction::EqualizerBandUp);
        state.dispatch_controller_action(a_up, &controller).unwrap();
        assert_eq!(
            controller.equalizer_config().preset,
            EqualizerPreset::Custom
        );

        let rendered = render_to_string(120, 30, &state);
        assert!(rendered.contains("Equalizer:"));
        assert!(rendered.contains("Enabled"));
        assert!(rendered.contains("Custom"));

        let reloaded = AppConfig::load(&cfg_path).expect("reload EQ config");
        assert!(reloaded.playback.equalizer.enabled);
        assert_eq!(reloaded.playback.equalizer.preset, EqualizerPreset::Custom);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn mouse_click_routes_sidebar_seek_and_respects_disabled_setting() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        let mut state = TuiState {
            terminal_size: (100, 30),
            ..TuiState::default()
        };
        state.playback.duration = Some(Duration::from_secs(100));

        let area = Rect::new(0, 0, 100, 30);
        let layout = DashboardLayout::compute(area);
        let sidebar = layout.sidebar.expect("wide layout has sidebar");
        // Click 2nd item ("Library") inside sidebar
        let seek_none = state.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sidebar.x + 2,
            row: sidebar.y + 2,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(seek_none, None);
        assert_eq!(state.focus, FocusRegion::Sidebar);
        assert_eq!(state.active_section, NavSection::Library);

        // Click midpoint of progress bar -> ~50s seek target
        let np = state.now_playing();
        let bar = layout::progress_bar_rect(layout.playback_bar, &np).unwrap();
        let target = state
            .handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: bar.x + bar.width / 2,
                row: bar.y,
                modifiers: KeyModifiers::NONE,
            })
            .expect("progress bar click should produce seek target");
        assert!(target >= Duration::from_secs(45) && target <= Duration::from_secs(55));

        // Disabled mouse setting suppresses all mouse events
        state.config.tui.mouse_enabled = false;
        let suppressed = state.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: bar.x + bar.width / 2,
            row: bar.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(suppressed, None);
    }

    #[test]
    fn playlists_split_view_renders_and_supports_db_workflow_without_conflicts() {
        use crate::library::NewTrackRecord;

        let mut db = LibraryDatabase::open_in_memory().unwrap();
        let t1 = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/one.flac".to_string(),
                title: Some("Track One".to_string()),
                artist: Some("Artist A".to_string()),
                album: Some("Album X".to_string()),
                album_artist: None,
                artist_id: None,
                album_id: None,
                genre: None,
                duration_ms: Some(180_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 4096,
                track_number: Some(1),
                disc_number: Some(1),
                last_modified: Some(100),
                ..Default::default()
            })
            .unwrap();
        let t2 = db
            .upsert_track(&NewTrackRecord {
                source_path: "/music/two.flac".to_string(),
                title: Some("Track Two".to_string()),
                artist: Some("Artist B".to_string()),
                album: Some("Album X".to_string()),
                album_artist: None,
                artist_id: None,
                album_id: None,
                genre: None,
                duration_ms: Some(210_000),
                codec: "FLAC".to_string(),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                file_size: 4096,
                track_number: Some(2),
                disc_number: Some(1),
                last_modified: Some(100),
                ..Default::default()
            })
            .unwrap();

        let controller = PlaybackController::new();
        let mut state = TuiState {
            terminal_size: (110, 32),
            ..TuiState::default()
        };
        state.library.load_from_database(&db).unwrap();

        // Create playlist via 'z' prompt + Enter
        let action = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('z'),
            KeyModifiers::NONE,
        )));
        assert_eq!(action, TuiAction::PlaylistCreatePrompt);
        assert!(state.text_input_active);
        for ch in "Chill Mix".chars() {
            let act = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
            let _ = state.apply_playlist_db_action(act, &mut db, &controller);
        }
        let submit = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(submit, TuiAction::TextInputSubmit);
        state
            .apply_playlist_db_action(submit, &mut db, &controller)
            .unwrap();
        assert!(!state.text_input_active);
        assert_eq!(state.library.playlists.len(), 1);
        assert_eq!(state.library.playlists[0].name, "Chill Mix");

        // Switch to Library, add both tracks via 'b'
        state.active_section = NavSection::Library;
        state.library.select_index(NavSection::Library, 0);
        let add_act = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        )));
        assert_eq!(add_act, TuiAction::PlaylistAddTrack);
        state
            .apply_playlist_db_action(add_act, &mut db, &controller)
            .unwrap();
        state.library.select_index(NavSection::Library, 1);
        state
            .apply_playlist_db_action(TuiAction::PlaylistAddTrack, &mut db, &controller)
            .unwrap();

        // Render Playlists split view
        state.active_section = NavSection::Playlists;
        let rendered = render_to_string(110, 32, &state);
        assert!(rendered.contains("Saved Playlists"));
        assert!(rendered.contains("Chill Mix"));
        assert!(rendered.contains("Tracks — Chill Mix"));
        assert!(rendered.contains("Track One"));
        assert!(rendered.contains("Track Two"));

        // Switch to Tracks pane ('o'), move Track Two up ('K'), verify order & remove ('d')
        let switch = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::NONE,
        )));
        assert_eq!(switch, TuiAction::PlaylistSwitchPane);
        assert_eq!(state.library.playlist_pane, PlaylistFocusPane::Tracks);

        state.library.select_index(NavSection::Playlists, 1);
        state
            .apply_playlist_db_action(TuiAction::QueueMoveUp, &mut db, &controller)
            .unwrap();
        assert_eq!(state.library.playlist_tracks[0].track.id, t2.id);
        assert_eq!(state.library.playlist_tracks[1].track.id, t1.id);

        // Rename via 'i'
        state.library.playlist_pane = PlaylistFocusPane::Playlists;
        let rename_prompt = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Char('i'),
            KeyModifiers::NONE,
        )));
        assert_eq!(rename_prompt, TuiAction::PlaylistRenamePrompt);
        for _ in 0.."Chill Mix".len() {
            state.handle_event(TuiInputEvent::Key(KeyEvent::new(
                KeyCode::Backspace,
                KeyModifiers::NONE,
            )));
        }
        for ch in "Evening".chars() {
            state.handle_event(TuiInputEvent::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
        }
        let submit_rename = state.handle_event(TuiInputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        state
            .apply_playlist_db_action(submit_rename, &mut db, &controller)
            .unwrap();
        assert_eq!(state.library.playlists[0].name, "Evening");

        // Delete playlist via 'd'
        state
            .apply_playlist_db_action(TuiAction::QueueRemoveSelected, &mut db, &controller)
            .unwrap();
        assert!(state.library.playlists.is_empty());
    }
}
