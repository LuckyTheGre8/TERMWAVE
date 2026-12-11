//! Global and contextual keyboard shortcut resolution, focus management,
//! and documented keybindings for the Termwave TUI.

use std::fmt;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::audio::{DEFAULT_SEEK_STEP, PlaybackController};
use crate::config::KeybindingsConfig;

use super::layout::FocusRegion;

/// Repeat mode state cycled by the `r` keyboard shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    /// Play queue once without repeating.
    #[default]
    Off,
    /// Repeat the entire queue/playlist.
    All,
    /// Repeat the current track.
    One,
}

impl RepeatMode {
    /// Cycles `Off -> All -> One -> Off`.
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

impl fmt::Display for RepeatMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Off => "Off",
            Self::All => "All",
            Self::One => "One",
        };
        f.write_str(label)
    }
}

/// Logical action produced by resolving a keyboard shortcut in context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiAction {
    /// Exit the TUI cleanly.
    Quit,
    /// Toggle the keyboard shortcuts help overlay (`?`).
    ToggleHelp,
    /// Close the help overlay (`Esc` / `q` when help is open).
    CloseHelp,
    /// Cycle focus across dashboard regions (`Tab`).
    CycleFocus,
    /// Move focus back to the navigation sidebar.
    FocusSidebar,
    /// Move focus into the main content panel.
    FocusMainContent,
    /// Move sidebar selection up.
    SidebarUp,
    /// Move sidebar selection down.
    SidebarDown,
    /// Move main list selection up.
    ListUp,
    /// Move main list selection down.
    ListDown,
    /// Jump main list selection up by one page.
    ListPageUp,
    /// Jump main list selection down by one page.
    ListPageDown,
    /// Jump to first item in main list.
    ListFirst,
    /// Jump to last item in main list.
    ListLast,
    /// Select the focused item or trigger playback (`Enter`).
    SelectOrPlay,
    /// Toggle Play / Pause (`Space`).
    TogglePlayPause,
    /// Advance to next track (`n`).
    NextTrack,
    /// Return to previous track (`p`).
    PreviousTrack,
    /// Seek backward (`Left` in PlaybackBar or `[`).
    SeekBackward,
    /// Seek forward (`Right` in PlaybackBar or `]`).
    SeekForward,
    /// Seek to a percentage (`0..=90`) of total track duration (`0`..`9`).
    SeekPercent(u8),
    /// Increase playback volume (`Up` in PlaybackBar or `+`/`=`).
    VolumeUp,
    /// Decrease playback volume (`Down` in PlaybackBar or `-`).
    VolumeDown,
    /// Toggle mute (`m`).
    ToggleMute,
    /// Toggle shuffle mode (`s`).
    ToggleShuffle,
    /// Cycle repeat mode (`r`).
    CycleRepeat,
    /// Switch to Search section (`/`).
    OpenSearch,
    /// Switch to Library section (`l`).
    OpenLibrary,
    /// Toggle favorite status for the selected or active track (`f`).
    ToggleFavorite,
    /// Trigger a non-blocking library rescan (`u`).
    RescanLibrary,
    /// Append the selected library track to the playback queue (`a`).
    QueueAddSelected,
    /// Remove the selected entry from the playback queue (`d` / `Delete`).
    QueueRemoveSelected,
    /// Move the selected queue entry one position earlier (`K`).
    QueueMoveUp,
    /// Move the selected queue entry one position later (`J`).
    QueueMoveDown,
    /// Remove every entry from the playback queue (`c`).
    QueueClear,
    /// Append a typed character into the active search input.
    SearchInputChar(char),
    /// Delete the last character from the active search input.
    SearchInputBackspace,
    /// Exit active text input mode without submitting (`Esc`).
    SearchExitInput,
    /// Submit the active text input (`Enter`).
    TextInputSubmit,
    /// Prompt to create a new empty playlist (`N`).
    PlaylistCreatePrompt,
    /// Prompt to rename the selected playlist (`R`).
    PlaylistRenamePrompt,
    /// Prompt to save the active queue as a new playlist (`w`).
    PlaylistSaveQueue,
    /// Add the selected track to the active/selected playlist (`b`).
    PlaylistAddTrack,
    /// Switch between Playlists list and Tracks panes (`o`).
    PlaylistSwitchPane,
    /// Cycle the active UI theme preset (`t` or Enter in Settings).
    CycleTheme,
    /// Cycle ReplayGain mode (`Off -> Track -> Album -> Off`) (`y`).
    CycleReplayGainMode,
    /// Toggle ReplayGain anti-clipping guard (`v`).
    ToggleReplayGainClipGuard,
    /// Decrease ReplayGain preamp by 0.5 dB (`{`).
    ReplayGainPreampDown,
    /// Increase ReplayGain preamp by 0.5 dB (`}`).
    ReplayGainPreampUp,
    /// Toggle 10-band equalizer enabled/disabled (`e`).
    ToggleEqualizer,
    /// Cycle equalizer preset (`x`).
    CycleEqualizerPreset,
    /// Select previous equalizer frequency band (`,`).
    EqualizerPrevBand,
    /// Select next equalizer frequency band (`.`).
    EqualizerNextBand,
    /// Decrease selected equalizer band gain by 1.0 dB (`<`).
    EqualizerBandDown,
    /// Increase selected equalizer band gain by 1.0 dB (`>`).
    EqualizerBandUp,
    /// Key had no bound action in the current context.
    Noop,
}

/// A documented keyboard shortcut entry displayed in the `?` Help overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutDoc {
    /// Key label (e.g. `"Space"`, `"Up / Down"`).
    pub key: &'static str,
    /// Scope where the shortcut applies (`"Global"`, `"Sidebar"`, `"List"`, `"Playback"`).
    pub scope: &'static str,
    /// Human-readable description of the action.
    pub description: &'static str,
}

/// Authoritative list of documented keyboard shortcuts shown in the Help overlay.
pub const DOCUMENTED_SHORTCUTS: &[ShortcutDoc] = &[
    ShortcutDoc {
        key: "Space",
        scope: "Global",
        description: "Play / Pause",
    },
    ShortcutDoc {
        key: "n / p",
        scope: "Global",
        description: "Next / Previous track",
    },
    ShortcutDoc {
        key: "+ / - / m",
        scope: "Global",
        description: "Volume up / down / mute",
    },
    ShortcutDoc {
        key: "[ / ]",
        scope: "Global",
        description: "Seek backward / forward",
    },
    ShortcutDoc {
        key: "s / r",
        scope: "Global",
        description: "Toggle Shuffle / Cycle Repeat",
    },
    ShortcutDoc {
        key: "l / /",
        scope: "Global",
        description: "Jump to Library / Search",
    },
    ShortcutDoc {
        key: "f",
        scope: "Global",
        description: "Toggle Favorite",
    },
    ShortcutDoc {
        key: "u",
        scope: "Global",
        description: "Rescan library directories",
    },
    ShortcutDoc {
        key: "a",
        scope: "Global",
        description: "Add selected track to queue",
    },
    ShortcutDoc {
        key: "d / Del",
        scope: "Queue",
        description: "Remove selected queue item",
    },
    ShortcutDoc {
        key: "J / K",
        scope: "Queue",
        description: "Move queue item down / up",
    },
    ShortcutDoc {
        key: "c",
        scope: "Queue",
        description: "Clear queue (when stopped)",
    },
    ShortcutDoc {
        key: "z / i / o",
        scope: "Playlists",
        description: "New / Rename / Switch pane",
    },
    ShortcutDoc {
        key: "w / b",
        scope: "Playlists",
        description: "Save queue / Add track to playlist",
    },
    ShortcutDoc {
        key: "y / v / { }",
        scope: "Global",
        description: "ReplayGain mode / clip guard / preamp",
    },
    ShortcutDoc {
        key: "e / x / , . / < >",
        scope: "Global",
        description: "EQ toggle / preset / band / gain",
    },
    ShortcutDoc {
        key: "Tab",
        scope: "Global",
        description: "Cycle focus region",
    },
    ShortcutDoc {
        key: "?",
        scope: "Global",
        description: "Toggle Help overlay",
    },
    ShortcutDoc {
        key: "q / Ctrl+C",
        scope: "Global",
        description: "Quit Termwave",
    },
    ShortcutDoc {
        key: "Up / Down (k / j)",
        scope: "Sidebar / List",
        description: "Navigate items",
    },
    ShortcutDoc {
        key: "Enter / Right (l)",
        scope: "Sidebar",
        description: "Focus main panel",
    },
    ShortcutDoc {
        key: "Esc / Left (h)",
        scope: "Main",
        description: "Back to sidebar",
    },
    ShortcutDoc {
        key: "Left / Right",
        scope: "Playback Bar",
        description: "Seek backward / forward",
    },
    ShortcutDoc {
        key: "Up / Down",
        scope: "Playback Bar",
        description: "Increase / decrease volume",
    },
];

/// Resolves a [`KeyEvent`] into a conflict-free [`TuiAction`] using default keybindings.
pub fn resolve_key_action(
    key: KeyEvent,
    focus: FocusRegion,
    help_open: bool,
    text_input_active: bool,
) -> TuiAction {
    resolve_key_action_with_config(
        key,
        focus,
        help_open,
        text_input_active,
        &KeybindingsConfig::default(),
    )
}

/// Resolves a [`KeyEvent`] into a conflict-free [`TuiAction`] based on current
/// focus region, help overlay state, text-input capture mode, and custom [`KeybindingsConfig`].
pub fn resolve_key_action_with_config(
    key: KeyEvent,
    focus: FocusRegion,
    help_open: bool,
    text_input_active: bool,
    keybindings: &KeybindingsConfig,
) -> TuiAction {
    if key.kind != KeyEventKind::Press {
        return TuiAction::Noop;
    }

    // Ctrl+C always quits regardless of modal or text-input state.
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return TuiAction::Quit;
    }

    // Help overlay captures navigation/quit keys so 'q' or Esc closes Help first.
    if help_open {
        return match key.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Char('Q') => {
                TuiAction::CloseHelp
            }
            _ => TuiAction::Noop,
        };
    }

    // When a text input (such as Search) is active, capture typed characters
    // and avoid firing global letter shortcuts.
    if text_input_active {
        return match key.code {
            KeyCode::Esc => TuiAction::SearchExitInput,
            KeyCode::Tab => TuiAction::CycleFocus,
            KeyCode::Enter => TuiAction::TextInputSubmit,
            KeyCode::Backspace => TuiAction::SearchInputBackspace,
            KeyCode::Up => TuiAction::ListUp,
            KeyCode::Down => TuiAction::ListDown,
            KeyCode::PageUp => TuiAction::ListPageUp,
            KeyCode::PageDown => TuiAction::ListPageDown,
            KeyCode::Char(ch)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                TuiAction::SearchInputChar(ch)
            }
            _ => TuiAction::Noop,
        };
    }

    // Global shortcuts (unambiguous across all non-text-input focus regions).
    if let KeyCode::Char(ch) = key.code {
        if matches_binding(ch, &keybindings.quit) {
            return TuiAction::Quit;
        }
        if matches_binding(ch, &keybindings.toggle_help) {
            return TuiAction::ToggleHelp;
        }
        if matches_binding(ch, &keybindings.play_pause) {
            return TuiAction::TogglePlayPause;
        }
        if matches_binding(ch, &keybindings.next_track) {
            return TuiAction::NextTrack;
        }
        if matches_binding(ch, &keybindings.previous_track) {
            return TuiAction::PreviousTrack;
        }
        if matches_binding(ch, &keybindings.toggle_mute) {
            return TuiAction::ToggleMute;
        }
        if matches_binding(ch, &keybindings.volume_up) || ch == '=' {
            return TuiAction::VolumeUp;
        }
        if matches_binding(ch, &keybindings.volume_down) {
            return TuiAction::VolumeDown;
        }
        if matches_binding(ch, &keybindings.seek_backward) {
            return TuiAction::SeekBackward;
        }
        if matches_binding(ch, &keybindings.seek_forward) {
            return TuiAction::SeekForward;
        }
        if matches_binding(ch, &keybindings.toggle_shuffle) {
            return TuiAction::ToggleShuffle;
        }
        if matches_binding(ch, &keybindings.cycle_repeat) {
            return TuiAction::CycleRepeat;
        }
        if matches_binding(ch, &keybindings.open_search) {
            return TuiAction::OpenSearch;
        }
        if matches_binding(ch, &keybindings.toggle_favorite) {
            return TuiAction::ToggleFavorite;
        }
        if matches_binding(ch, &keybindings.rescan_library) {
            return TuiAction::RescanLibrary;
        }
        if matches_binding(ch, &keybindings.open_library) && focus != FocusRegion::Sidebar {
            return TuiAction::OpenLibrary;
        }
    }

    match key.code {
        KeyCode::Tab => return TuiAction::CycleFocus,
        KeyCode::Char(d @ '0'..='9') => {
            let pct = (d as u8 - b'0') * 10;
            return TuiAction::SeekPercent(pct);
        }
        KeyCode::Char('a') | KeyCode::Char('A') => return TuiAction::QueueAddSelected,
        KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Delete => {
            return TuiAction::QueueRemoveSelected;
        }
        KeyCode::Char('J') => return TuiAction::QueueMoveDown,
        KeyCode::Char('K') => return TuiAction::QueueMoveUp,
        KeyCode::Char('c') | KeyCode::Char('C') => return TuiAction::QueueClear,
        KeyCode::Char('z') | KeyCode::Char('Z') => return TuiAction::PlaylistCreatePrompt,
        KeyCode::Char('i') | KeyCode::Char('I') => return TuiAction::PlaylistRenamePrompt,
        KeyCode::Char('w') | KeyCode::Char('W') => return TuiAction::PlaylistSaveQueue,
        KeyCode::Char('b') | KeyCode::Char('B') => return TuiAction::PlaylistAddTrack,
        KeyCode::Char('o') | KeyCode::Char('O') => return TuiAction::PlaylistSwitchPane,
        KeyCode::Char('t') | KeyCode::Char('T') => return TuiAction::CycleTheme,
        KeyCode::Char('y') | KeyCode::Char('Y') => return TuiAction::CycleReplayGainMode,
        KeyCode::Char('v') => return TuiAction::ToggleReplayGainClipGuard,
        KeyCode::Char('{') => return TuiAction::ReplayGainPreampDown,
        KeyCode::Char('}') => return TuiAction::ReplayGainPreampUp,
        KeyCode::Char('e') | KeyCode::Char('E') => return TuiAction::ToggleEqualizer,
        KeyCode::Char('x') | KeyCode::Char('X') => return TuiAction::CycleEqualizerPreset,
        KeyCode::Char(',') => return TuiAction::EqualizerPrevBand,
        KeyCode::Char('.') => return TuiAction::EqualizerNextBand,
        KeyCode::Char('<') => return TuiAction::EqualizerBandDown,
        KeyCode::Char('>') => return TuiAction::EqualizerBandUp,
        _ => {}
    }

    // Contextual shortcuts scoped by the active FocusRegion.
    match focus {
        FocusRegion::Sidebar => match key.code {
            KeyCode::Esc => TuiAction::Quit,
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => TuiAction::FocusMainContent,
            KeyCode::Up | KeyCode::Char('k') => TuiAction::SidebarUp,
            KeyCode::Down | KeyCode::Char('j') => TuiAction::SidebarDown,
            _ => TuiAction::Noop,
        },
        FocusRegion::MainContent => match key.code {
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => TuiAction::FocusSidebar,
            KeyCode::Enter => TuiAction::SelectOrPlay,
            KeyCode::Up | KeyCode::Char('k') => TuiAction::ListUp,
            KeyCode::Down | KeyCode::Char('j') => TuiAction::ListDown,
            KeyCode::Char('K') => TuiAction::QueueMoveUp,
            KeyCode::Char('J') => TuiAction::QueueMoveDown,
            KeyCode::Char('a') | KeyCode::Char('A') => TuiAction::QueueAddSelected,
            KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Delete | KeyCode::Backspace => {
                TuiAction::QueueRemoveSelected
            }
            KeyCode::Char('c') | KeyCode::Char('C') => TuiAction::QueueClear,
            KeyCode::PageUp => TuiAction::ListPageUp,
            KeyCode::PageDown => TuiAction::ListPageDown,
            KeyCode::Home | KeyCode::Char('g') => TuiAction::ListFirst,
            KeyCode::End | KeyCode::Char('G') => TuiAction::ListLast,
            _ => TuiAction::Noop,
        },
        FocusRegion::PlaybackBar => match key.code {
            KeyCode::Esc => TuiAction::FocusSidebar,
            KeyCode::Enter => TuiAction::TogglePlayPause,
            KeyCode::Left => TuiAction::SeekBackward,
            KeyCode::Right => TuiAction::SeekForward,
            KeyCode::Up => TuiAction::VolumeUp,
            KeyCode::Down => TuiAction::VolumeDown,
            _ => TuiAction::Noop,
        },
    }
}

fn matches_binding(ch: char, binding: &str) -> bool {
    let mut chars = binding.chars();
    let Some(bound) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    ch.eq_ignore_ascii_case(&bound)
}

/// Applies playback-related [`TuiAction`]s to `controller` safely without
/// propagating non-fatal state errors (e.g. seeking while stopped).
pub fn dispatch_playback_action(action: TuiAction, controller: &PlaybackController) {
    match action {
        TuiAction::TogglePlayPause => {
            let _ = controller.toggle_pause();
        }
        TuiAction::NextTrack => {
            let _ = controller.next_track();
        }
        TuiAction::PreviousTrack => {
            let _ = controller.previous_track();
        }
        TuiAction::SeekBackward => {
            let _ = controller.seek_backward(DEFAULT_SEEK_STEP);
        }
        TuiAction::SeekForward => {
            let _ = controller.seek_forward(DEFAULT_SEEK_STEP);
        }
        TuiAction::SeekPercent(pct) => {
            let snap = controller.snapshot();
            if let Some(total) = snap.duration {
                let ratio = (f64::from(pct.min(100))) / 100.0;
                let target = std::time::Duration::from_secs_f64(total.as_secs_f64() * ratio);
                let _ = controller.seek(target);
            }
        }
        TuiAction::VolumeUp => {
            controller.increase_volume();
        }
        TuiAction::VolumeDown => {
            controller.decrease_volume();
        }
        TuiAction::ToggleMute => {
            controller.toggle_mute();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn resolves_global_and_contextual_shortcuts_without_conflicts() {
        // Space toggles play/pause globally
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char(' ')),
                FocusRegion::Sidebar,
                false,
                false
            ),
            TuiAction::TogglePlayPause
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char(' ')),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::TogglePlayPause
        );

        // Up/Down navigate in Sidebar/MainContent, but adjust volume in PlaybackBar
        assert_eq!(
            resolve_key_action(press(KeyCode::Up), FocusRegion::Sidebar, false, false),
            TuiAction::SidebarUp
        );
        assert_eq!(
            resolve_key_action(press(KeyCode::Up), FocusRegion::MainContent, false, false),
            TuiAction::ListUp
        );
        assert_eq!(
            resolve_key_action(press(KeyCode::Up), FocusRegion::PlaybackBar, false, false),
            TuiAction::VolumeUp
        );

        // Left/Right seek in PlaybackBar, but navigate focus in Sidebar/MainContent
        assert_eq!(
            resolve_key_action(press(KeyCode::Left), FocusRegion::PlaybackBar, false, false),
            TuiAction::SeekBackward
        );
        assert_eq!(
            resolve_key_action(press(KeyCode::Left), FocusRegion::MainContent, false, false),
            TuiAction::FocusSidebar
        );
    }

    #[test]
    fn help_overlay_and_text_input_prevent_shortcut_conflicts() {
        // When help is open, 'q' closes help instead of quitting
        assert_eq!(
            resolve_key_action(press(KeyCode::Char('q')), FocusRegion::Sidebar, true, false),
            TuiAction::CloseHelp
        );

        // When text input is active, letter/space shortcuts are captured as input
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('q')),
                FocusRegion::MainContent,
                false,
                true
            ),
            TuiAction::SearchInputChar('q')
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char(' ')),
                FocusRegion::MainContent,
                false,
                true
            ),
            TuiAction::SearchInputChar(' ')
        );
        // Ctrl+C still quits even during text input
        assert_eq!(
            resolve_key_action(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                FocusRegion::MainContent,
                false,
                true
            ),
            TuiAction::Quit
        );
    }

    #[test]
    fn resolves_queue_shortcuts_without_colliding_with_library_navigation() {
        // Lowercase j/k remain list navigation; uppercase J/K reorder the queue.
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('j')),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::ListDown
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('k')),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::ListUp
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('J')),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::QueueMoveDown
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('K')),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::QueueMoveUp
        );

        // Queue add/remove/clear resolve globally from any focus region.
        for focus in [
            FocusRegion::Sidebar,
            FocusRegion::MainContent,
            FocusRegion::PlaybackBar,
        ] {
            assert_eq!(
                resolve_key_action(press(KeyCode::Char('a')), focus, false, false),
                TuiAction::QueueAddSelected
            );
            assert_eq!(
                resolve_key_action(press(KeyCode::Char('d')), focus, false, false),
                TuiAction::QueueRemoveSelected
            );
            assert_eq!(
                resolve_key_action(press(KeyCode::Delete), focus, false, false),
                TuiAction::QueueRemoveSelected
            );
            assert_eq!(
                resolve_key_action(press(KeyCode::Char('c')), focus, false, false),
                TuiAction::QueueClear
            );
        }

        // Ctrl+C still quits rather than clearing the queue, and text input
        // suppresses the letter shortcuts.
        assert_eq!(
            resolve_key_action(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                FocusRegion::MainContent,
                false,
                false
            ),
            TuiAction::Quit
        );
        assert_eq!(
            resolve_key_action(
                press(KeyCode::Char('a')),
                FocusRegion::MainContent,
                false,
                true
            ),
            TuiAction::SearchInputChar('a')
        );

        // Every new queue shortcut is documented in the help overlay.
        for key in ["a", "d / Del", "J / K", "c"] {
            assert!(
                DOCUMENTED_SHORTCUTS.iter().any(|doc| doc.key == key),
                "missing help entry for '{key}'"
            );
        }
    }

    #[test]
    fn cycles_repeat_mode_and_dispatches_volume_to_controller() {
        assert_eq!(RepeatMode::Off.next(), RepeatMode::All);
        assert_eq!(RepeatMode::All.next(), RepeatMode::One);
        assert_eq!(RepeatMode::One.next(), RepeatMode::Off);

        let controller = PlaybackController::new();
        assert_eq!(controller.volume_percent(), 100);
        dispatch_playback_action(TuiAction::VolumeDown, &controller);
        assert!(controller.volume_percent() < 100);
        dispatch_playback_action(TuiAction::ToggleMute, &controller);
        assert!(controller.is_muted());
    }

    #[test]
    fn ignores_release_and_repeat_key_events_across_platforms() {
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let mut space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
            space.kind = kind;
            assert_eq!(
                resolve_key_action(space, FocusRegion::Sidebar, false, false),
                TuiAction::Noop
            );

            let mut ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
            ctrl_c.kind = kind;
            assert_eq!(
                resolve_key_action(ctrl_c, FocusRegion::MainContent, true, true),
                TuiAction::Noop
            );
        }
    }
}
