//! Application configuration boundary.
//!
//! Responsible for loading, validating, and persisting TOML user preferences
//! (themes, colors, keyboard shortcuts, and playback defaults) with sensible
//! cross-platform defaults.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::audio::{
    EqualizerConfig, OutputBackend, OutputMode, ReplayGainConfig, ResampleQuality,
    StreamBufferConfig, VisualizerConfig,
};
use crate::logging::LoggingConfig;

/// Current configuration schema version written by this release of Termwave.
pub const CURRENT_CONFIG_VERSION: u32 = 3;

/// Returns the current schema version for serde default initialization.
const fn default_config_version() -> u32 {
    CURRENT_CONFIG_VERSION
}

/// Errors produced when loading, migrating, validating, or persisting configuration.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Configuration contains an invalid value or conflicting keybinding.
    #[error("invalid configuration: {0}")]
    Invalid(String),

    /// Configuration schema version is newer than this binary supports.
    #[error("unsupported configuration version {found} (max supported: {max_supported})")]
    UnsupportedVersion {
        /// Version number found in the config file.
        found: u32,
        /// Highest version supported by this release.
        max_supported: u32,
    },

    /// Failed to parse TOML configuration data.
    #[error("configuration parse error: {0}")]
    Parse(String),

    /// Failed to serialize TOML configuration data.
    #[error("configuration serialize error: {0}")]
    Serialize(String),

    /// Underlying I/O error while reading or writing configuration.
    #[error("configuration I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Built-in terminal color theme presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    /// Crisp cyan on dark terminal background (default).
    #[default]
    Midnight,
    /// Deep blue/teal palette.
    Ocean,
    /// Warm amber/gold palette.
    Amber,
    /// Calm emerald/green palette.
    Forest,
    /// High-contrast grayscale palette.
    Monochrome,
    /// Soft pastel dark palette inspired by Catppuccin Mocha.
    Catppuccin,
    /// Arctic bluish palette inspired by Nord.
    Nord,
    /// Vibrant indigo/cyan dark palette inspired by Tokyo Night.
    TokyoNight,
    /// Warm retro earthy palette inspired by Gruvbox Dark.
    Gruvbox,
    /// User-customized colors.
    Custom,
}

impl ThemePreset {
    /// Ordered list of built-in selectable presets.
    pub const BUILTIN: [Self; 9] = [
        Self::Midnight,
        Self::Ocean,
        Self::Amber,
        Self::Forest,
        Self::Monochrome,
        Self::Catppuccin,
        Self::Nord,
        Self::TokyoNight,
        Self::Gruvbox,
    ];

    /// Cycles to the next built-in preset.
    pub fn next(self) -> Self {
        match self {
            Self::Midnight => Self::Ocean,
            Self::Ocean => Self::Amber,
            Self::Amber => Self::Forest,
            Self::Forest => Self::Monochrome,
            Self::Monochrome => Self::Catppuccin,
            Self::Catppuccin => Self::Nord,
            Self::Nord => Self::TokyoNight,
            Self::TokyoNight => Self::Gruvbox,
            Self::Gruvbox | Self::Custom => Self::Midnight,
        }
    }
}

impl fmt::Display for ThemePreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Midnight => "Midnight",
            Self::Ocean => "Ocean",
            Self::Amber => "Amber",
            Self::Forest => "Forest",
            Self::Monochrome => "Monochrome",
            Self::Catppuccin => "Catppuccin Mocha",
            Self::Nord => "Nord",
            Self::TokyoNight => "Tokyo Night",
            Self::Gruvbox => "Gruvbox Dark",
            Self::Custom => "Custom",
        };
        f.write_str(label)
    }
}

/// Parsed color specification (named terminal color or `#RRGGBB` hex RGB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpec {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    White,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    Rgb(u8, u8, u8),
    Reset,
}

/// Parses a named terminal color or `#RRGGBB` hex color string.
pub fn parse_color_spec(raw: &str) -> Result<ColorSpec, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "reset" | "default" => Ok(ColorSpec::Reset),
        "black" => Ok(ColorSpec::Black),
        "red" => Ok(ColorSpec::Red),
        "green" => Ok(ColorSpec::Green),
        "yellow" => Ok(ColorSpec::Yellow),
        "blue" => Ok(ColorSpec::Blue),
        "magenta" => Ok(ColorSpec::Magenta),
        "cyan" => Ok(ColorSpec::Cyan),
        "gray" | "grey" => Ok(ColorSpec::Gray),
        "dark_gray" | "dark_grey" | "darkgray" => Ok(ColorSpec::DarkGray),
        "white" => Ok(ColorSpec::White),
        "light_red" | "lightred" => Ok(ColorSpec::LightRed),
        "light_green" | "lightgreen" => Ok(ColorSpec::LightGreen),
        "light_yellow" | "lightyellow" => Ok(ColorSpec::LightYellow),
        "light_blue" | "lightblue" => Ok(ColorSpec::LightBlue),
        "light_magenta" | "lightmagenta" => Ok(ColorSpec::LightMagenta),
        "light_cyan" | "lightcyan" => Ok(ColorSpec::LightCyan),
        _ => {
            if let Some(hex) = normalized.strip_prefix('#')
                && hex.len() == 6
            {
                let r = u8::from_str_radix(&hex[0..2], 16)
                    .map_err(|_| ConfigError::Invalid(format!("invalid hex color '{raw}'")))?;
                let g = u8::from_str_radix(&hex[2..4], 16)
                    .map_err(|_| ConfigError::Invalid(format!("invalid hex color '{raw}'")))?;
                let b = u8::from_str_radix(&hex[4..6], 16)
                    .map_err(|_| ConfigError::Invalid(format!("invalid hex color '{raw}'")))?;
                return Ok(ColorSpec::Rgb(r, g, b));
            }
            Err(ConfigError::Invalid(format!(
                "unsupported color '{raw}' (expected named color or #RRGGBB)"
            )))
        }
    }
}

/// Customizable terminal theme and color settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    /// Selected theme preset.
    pub preset: ThemePreset,
    /// Primary accent color.
    pub accent: String,
    /// Primary foreground text color.
    pub text: String,
    /// Secondary/dimmed text color.
    pub muted: String,
    /// Foreground color for active list selection.
    pub highlight_fg: String,
    /// Background color for active list selection.
    pub highlight_bg: String,
    /// Border color for focused panels.
    pub border_focused: String,
    /// Border color for unfocused panels.
    pub border_unfocused: String,
    /// Color for `Playing` state badge.
    pub playing: String,
    /// Color for `Paused` / `Stopped` state badge.
    pub paused: String,
    /// Color for error messages.
    pub error: String,
    /// Primary surface background color (`reset` or `#RRGGBB`).
    pub surface: String,
    /// Alternating row/card surface background color.
    pub surface_alt: String,
    /// Pill badge background color.
    pub badge_bg: String,
    /// Pill badge foreground text color.
    pub badge_fg: String,
    /// Secondary accent color for breadcrumbs and sub-headers.
    pub accent_secondary: String,
    /// Filled portion color of seek/progress bars.
    pub progress_filled: String,
    /// Unfilled track color of seek/progress bars.
    pub progress_track: String,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self::from_preset(ThemePreset::Midnight)
    }
}

impl ThemeConfig {
    /// Builds a [`ThemeConfig`] initialized with a built-in [`ThemePreset`].
    pub fn from_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::Midnight | ThemePreset::Custom => Self {
                preset,
                accent: "cyan".into(),
                text: "white".into(),
                muted: "dark_gray".into(),
                highlight_fg: "black".into(),
                highlight_bg: "cyan".into(),
                border_focused: "cyan".into(),
                border_unfocused: "dark_gray".into(),
                playing: "green".into(),
                paused: "yellow".into(),
                error: "red".into(),
                surface: "reset".into(),
                surface_alt: "#141820".into(),
                badge_bg: "#1b2638".into(),
                badge_fg: "light_cyan".into(),
                accent_secondary: "light_blue".into(),
                progress_filled: "cyan".into(),
                progress_track: "dark_gray".into(),
            },
            ThemePreset::Ocean => Self {
                preset,
                accent: "light_blue".into(),
                text: "white".into(),
                muted: "gray".into(),
                highlight_fg: "black".into(),
                highlight_bg: "light_cyan".into(),
                border_focused: "light_blue".into(),
                border_unfocused: "dark_gray".into(),
                playing: "light_green".into(),
                paused: "yellow".into(),
                error: "light_red".into(),
                surface: "reset".into(),
                surface_alt: "#0f1e2e".into(),
                badge_bg: "#173047".into(),
                badge_fg: "light_cyan".into(),
                accent_secondary: "cyan".into(),
                progress_filled: "light_blue".into(),
                progress_track: "dark_gray".into(),
            },
            ThemePreset::Amber => Self {
                preset,
                accent: "yellow".into(),
                text: "white".into(),
                muted: "gray".into(),
                highlight_fg: "black".into(),
                highlight_bg: "yellow".into(),
                border_focused: "yellow".into(),
                border_unfocused: "dark_gray".into(),
                playing: "light_green".into(),
                paused: "light_yellow".into(),
                error: "light_red".into(),
                surface: "reset".into(),
                surface_alt: "#1f1910".into(),
                badge_bg: "#332613".into(),
                badge_fg: "light_yellow".into(),
                accent_secondary: "#ffb454".into(),
                progress_filled: "yellow".into(),
                progress_track: "dark_gray".into(),
            },
            ThemePreset::Forest => Self {
                preset,
                accent: "green".into(),
                text: "white".into(),
                muted: "gray".into(),
                highlight_fg: "black".into(),
                highlight_bg: "light_green".into(),
                border_focused: "green".into(),
                border_unfocused: "dark_gray".into(),
                playing: "light_cyan".into(),
                paused: "yellow".into(),
                error: "red".into(),
                surface: "reset".into(),
                surface_alt: "#121f17".into(),
                badge_bg: "#1b3324".into(),
                badge_fg: "light_green".into(),
                accent_secondary: "light_cyan".into(),
                progress_filled: "green".into(),
                progress_track: "dark_gray".into(),
            },
            ThemePreset::Monochrome => Self {
                preset,
                accent: "white".into(),
                text: "white".into(),
                muted: "dark_gray".into(),
                highlight_fg: "black".into(),
                highlight_bg: "white".into(),
                border_focused: "white".into(),
                border_unfocused: "dark_gray".into(),
                playing: "white".into(),
                paused: "gray".into(),
                error: "light_red".into(),
                surface: "reset".into(),
                surface_alt: "#1a1a1a".into(),
                badge_bg: "#2b2b2b".into(),
                badge_fg: "white".into(),
                accent_secondary: "gray".into(),
                progress_filled: "white".into(),
                progress_track: "dark_gray".into(),
            },
            ThemePreset::Catppuccin => Self {
                preset,
                accent: "#cba6f7".into(),
                text: "#cdd6f4".into(),
                muted: "#6c7086".into(),
                highlight_fg: "#1e1e2e".into(),
                highlight_bg: "#cba6f7".into(),
                border_focused: "#89b4fa".into(),
                border_unfocused: "#45475a".into(),
                playing: "#a6e3a1".into(),
                paused: "#f9e2af".into(),
                error: "#f38ba8".into(),
                surface: "reset".into(),
                surface_alt: "#24273a".into(),
                badge_bg: "#313244".into(),
                badge_fg: "#89dceb".into(),
                accent_secondary: "#f5c2e7".into(),
                progress_filled: "#89b4fa".into(),
                progress_track: "#45475a".into(),
            },
            ThemePreset::Nord => Self {
                preset,
                accent: "#88c0d0".into(),
                text: "#eceff4".into(),
                muted: "#7b88a1".into(),
                highlight_fg: "#2e3440".into(),
                highlight_bg: "#88c0d0".into(),
                border_focused: "#81a1c1".into(),
                border_unfocused: "#4c566a".into(),
                playing: "#a3be8c".into(),
                paused: "#ebcb8b".into(),
                error: "#bf616a".into(),
                surface: "reset".into(),
                surface_alt: "#3b4252".into(),
                badge_bg: "#434c5e".into(),
                badge_fg: "#8fbcbb".into(),
                accent_secondary: "#b48ead".into(),
                progress_filled: "#88c0d0".into(),
                progress_track: "#4c566a".into(),
            },
            ThemePreset::TokyoNight => Self {
                preset,
                accent: "#7aa2f7".into(),
                text: "#c0caf5".into(),
                muted: "#565f89".into(),
                highlight_fg: "#1a1b26".into(),
                highlight_bg: "#7aa2f7".into(),
                border_focused: "#7dcfff".into(),
                border_unfocused: "#3b4261".into(),
                playing: "#9ece6a".into(),
                paused: "#e0af68".into(),
                error: "#f7768e".into(),
                surface: "reset".into(),
                surface_alt: "#24283b".into(),
                badge_bg: "#292e42".into(),
                badge_fg: "#7dcfff".into(),
                accent_secondary: "#bb9af7".into(),
                progress_filled: "#7dcfff".into(),
                progress_track: "#3b4261".into(),
            },
            ThemePreset::Gruvbox => Self {
                preset,
                accent: "#fabd2f".into(),
                text: "#ebdbb2".into(),
                muted: "#928374".into(),
                highlight_fg: "#282828".into(),
                highlight_bg: "#fabd2f".into(),
                border_focused: "#fe8019".into(),
                border_unfocused: "#504945".into(),
                playing: "#b8bb26".into(),
                paused: "#fe8019".into(),
                error: "#fb4934".into(),
                surface: "reset".into(),
                surface_alt: "#32302f".into(),
                badge_bg: "#3c3836".into(),
                badge_fg: "#8ec07c".into(),
                accent_secondary: "#d3869b".into(),
                progress_filled: "#fe8019".into(),
                progress_track: "#504945".into(),
            },
        }
    }

    /// Validates all color specifications in this theme.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for field in [
            &self.accent,
            &self.text,
            &self.muted,
            &self.highlight_fg,
            &self.highlight_bg,
            &self.border_focused,
            &self.border_unfocused,
            &self.playing,
            &self.paused,
            &self.error,
            &self.surface,
            &self.surface_alt,
            &self.badge_bg,
            &self.badge_fg,
            &self.accent_secondary,
            &self.progress_filled,
            &self.progress_track,
        ] {
            parse_color_spec(field)?;
        }
        Ok(())
    }
}

/// Configurable global keyboard shortcuts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    pub play_pause: String,
    pub next_track: String,
    pub previous_track: String,
    pub volume_up: String,
    pub volume_down: String,
    pub toggle_mute: String,
    pub seek_backward: String,
    pub seek_forward: String,
    pub toggle_shuffle: String,
    pub cycle_repeat: String,
    pub open_search: String,
    pub open_library: String,
    pub toggle_favorite: String,
    #[serde(default = "default_rescan_library_key")]
    pub rescan_library: String,
    pub toggle_help: String,
    pub quit: String,
}

fn default_rescan_library_key() -> String {
    "u".into()
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            play_pause: " ".into(),
            next_track: "n".into(),
            previous_track: "p".into(),
            volume_up: "+".into(),
            volume_down: "-".into(),
            toggle_mute: "m".into(),
            seek_backward: "[".into(),
            seek_forward: "]".into(),
            toggle_shuffle: "s".into(),
            cycle_repeat: "r".into(),
            open_search: "/".into(),
            open_library: "l".into(),
            toggle_favorite: "f".into(),
            rescan_library: default_rescan_library_key(),
            toggle_help: "?".into(),
            quit: "q".into(),
        }
    }
}

impl KeybindingsConfig {
    /// Validates that each global keybinding is a single non-empty character and
    /// that no two actions share the same key.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let bindings = [
            ("play_pause", &self.play_pause),
            ("next_track", &self.next_track),
            ("previous_track", &self.previous_track),
            ("volume_up", &self.volume_up),
            ("volume_down", &self.volume_down),
            ("toggle_mute", &self.toggle_mute),
            ("seek_backward", &self.seek_backward),
            ("seek_forward", &self.seek_forward),
            ("toggle_shuffle", &self.toggle_shuffle),
            ("cycle_repeat", &self.cycle_repeat),
            ("open_search", &self.open_search),
            ("open_library", &self.open_library),
            ("toggle_favorite", &self.toggle_favorite),
            ("rescan_library", &self.rescan_library),
            ("toggle_help", &self.toggle_help),
            ("quit", &self.quit),
        ];

        let mut seen = HashSet::with_capacity(bindings.len());
        for (name, key) in bindings {
            let mut chars = key.chars();
            let Some(ch) = chars.next() else {
                return Err(ConfigError::Invalid(format!(
                    "keybinding '{name}' cannot be empty"
                )));
            };
            if chars.next().is_some() {
                return Err(ConfigError::Invalid(format!(
                    "keybinding '{name}' must be a single character, got '{key}'"
                )));
            }
            let normalized = ch.to_ascii_lowercase();
            if !seen.insert(normalized) {
                return Err(ConfigError::Invalid(format!(
                    "duplicate keybinding '{key}' assigned to '{name}'"
                )));
            }
        }
        Ok(())
    }
}

/// Playback preference defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    /// Initial playback volume percentage (`0..=100`).
    pub default_volume_percent: u8,
    /// Seek step size in seconds (`1..=300`).
    pub seek_step_secs: u64,
    /// Preferred audio output device name (`None` = system default).
    pub output_device: Option<String>,
    /// Preferred audio output backend (`Auto` by default).
    pub output_backend: OutputBackend,
    /// Preferred audio output mode (`Shared` by default).
    pub output_mode: OutputMode,
    /// Opt-in software polyphase resampler profile (`Off` by default).
    pub resample_quality: ResampleQuality,
    /// Automatically attempt resume when a disconnected audio device returns (`false` by default).
    pub auto_reconnect: bool,
    /// Enable OS media transport controls (Linux MPRIS D-Bus / Windows SMTC; `true` by default).
    #[serde(default = "default_true")]
    pub media_controls: bool,
    /// ReplayGain normalization preferences (`Off` by default).
    pub replay_gain: ReplayGainConfig,
    /// 10-band equalizer configuration (disabled and flat by default).
    pub equalizer: EqualizerConfig,
    /// Real-time FFT spectrum visualizer configuration.
    pub visualizer: VisualizerConfig,
    /// Streaming audio ring buffer configuration.
    pub stream_buffer: StreamBufferConfig,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            default_volume_percent: 100,
            seek_step_secs: 5,
            output_device: None,
            output_backend: OutputBackend::Auto,
            output_mode: OutputMode::Shared,
            resample_quality: ResampleQuality::Off,
            auto_reconnect: false,
            media_controls: true,
            replay_gain: ReplayGainConfig::default(),
            equalizer: EqualizerConfig::default(),
            visualizer: VisualizerConfig::default(),
            stream_buffer: StreamBufferConfig::default(),
        }
    }
}

impl PlaybackConfig {
    /// Validates playback preference ranges.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.default_volume_percent > 100 {
            return Err(ConfigError::Invalid(format!(
                "default_volume_percent {} must be between 0 and 100",
                self.default_volume_percent
            )));
        }
        if !(1..=300).contains(&self.seek_step_secs) {
            return Err(ConfigError::Invalid(format!(
                "seek_step_secs {} must be between 1 and 300",
                self.seek_step_secs
            )));
        }
        if let Some(dev) = &self.output_device
            && dev.trim().is_empty()
        {
            return Err(ConfigError::Invalid(
                "output_device cannot be empty or whitespace-only".to_string(),
            ));
        }
        self.replay_gain
            .validated()
            .map_err(|err| ConfigError::Invalid(err.to_string()))?;
        self.equalizer
            .validated()
            .map_err(|err| ConfigError::Invalid(err.to_string()))?;
        self.visualizer
            .validated()
            .map_err(|err| ConfigError::Invalid(err.to_string()))?;
        self.stream_buffer
            .validate()
            .map_err(|err| ConfigError::Invalid(err.to_string()))?;
        Ok(())
    }
}

/// Persistent user library paths and scanning preferences.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    /// Directories included in the user's local music library.
    pub paths: Vec<PathBuf>,
    /// Optional directory used for importing/exporting `.m3u`/`.m3u8` playlists.
    #[serde(default)]
    pub playlist_dir: Option<PathBuf>,
    /// Whether to scan configured library directories automatically on startup.
    pub scan_on_startup: bool,
    /// Whether directory scans verify `"fLaC"` magic headers on each track.
    pub verify_headers: bool,
}

impl LibraryConfig {
    /// Validates configured library paths.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for path in &self.paths {
            if path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "library.paths entries cannot be empty or whitespace-only".to_string(),
                ));
            }
        }
        if let Some(dir) = &self.playlist_dir
            && (dir.as_os_str().is_empty() || dir.to_string_lossy().trim().is_empty())
        {
            return Err(ConfigError::Invalid(
                "library.playlist_dir cannot be empty or whitespace-only".to_string(),
            ));
        }
        Ok(())
    }
}

/// Outcome describing how configuration was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoadStatus {
    /// Loaded cleanly at [`CURRENT_CONFIG_VERSION`].
    Loaded,
    /// No config file existed on disk; default configuration was used.
    DefaultUsed,
    /// Config file was migrated from an older schema version.
    Migrated {
        /// Previous schema version (`0` = unversioned legacy TOML).
        from_version: u32,
        /// Human-readable descriptions of migrated keys/sections.
        notes: Vec<String>,
    },
    /// Existing config file was invalid/corrupt and safely fell back to defaults.
    RecoveredFromInvalid {
        /// Diagnostic reason explaining why the file could not be loaded.
        reason: String,
        /// Backup path if the invalid file was preserved as `.invalid.bak`.
        backup_path: Option<PathBuf>,
    },
}

/// Metadata returned when loading configuration with fallback and migration reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoadReport {
    /// Config file path inspected.
    pub path: PathBuf,
    /// Load/migration/recovery status.
    pub status: ConfigLoadStatus,
}

fn default_true() -> bool {
    true
}

/// Terminal UI interaction preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    /// Whether optional mouse click-to-seek and scroll navigation are enabled.
    #[serde(default = "default_true")]
    pub mouse_enabled: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            mouse_enabled: true,
        }
    }
}

/// Top-level Termwave application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Schema version of this configuration file.
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    /// Terminal UI theme and color settings.
    pub theme: ThemeConfig,
    /// Terminal UI interaction settings.
    #[serde(default)]
    pub tui: TuiConfig,
    /// Customizable global keyboard shortcuts.
    pub keybindings: KeybindingsConfig,
    /// Playback defaults.
    pub playback: PlaybackConfig,
    /// Music library preferences.
    pub library: LibraryConfig,
    /// Structured logging and diagnostic settings.
    pub logging: LoggingConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            theme: ThemeConfig::default(),
            tui: TuiConfig::default(),
            keybindings: KeybindingsConfig::default(),
            playback: PlaybackConfig::default(),
            library: LibraryConfig::default(),
            logging: LoggingConfig::default(),
        }
    }
}

impl AppConfig {
    /// Validates all configuration sections.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.config_version > CURRENT_CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                found: self.config_version,
                max_supported: CURRENT_CONFIG_VERSION,
            });
        }
        self.theme.validate()?;
        self.keybindings.validate()?;
        self.playback.validate()?;
        self.library.validate()?;
        self.logging.validate().map_err(ConfigError::Invalid)?;
        Ok(())
    }

    /// Parses, migrates (from v0/v1 schemas if needed), and validates TOML text.
    ///
    /// Returns the resolved [`AppConfig`], detected source schema version, and migration notes.
    pub fn from_toml_str_migrated(raw: &str) -> Result<(Self, u32, Vec<String>), ConfigError> {
        let value: toml::Value =
            toml::from_str(raw).map_err(|e| ConfigError::Parse(e.to_string()))?;
        migrate_toml_value(value)
    }

    /// Strictly loads, migrates in memory, and validates configuration from `path`.
    ///
    /// Returns [`AppConfig::default`] when `path` does not exist yet. Returns an
    /// error if the existing file contains malformed TOML, unsupported schema version,
    /// or invalid field values.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let (config, _, _) = Self::from_toml_str_migrated(&raw)?;
        Ok(config)
    }

    /// Loads configuration from `path`, handling migration and recovering cleanly to defaults
    /// if the file is corrupted or invalid.
    ///
    /// When `persist_migration` is `true` and an older config schema was upgraded cleanly, the
    /// migrated config is saved back to `path` (backing up `.v<N>.bak` first). When
    /// `backup_invalid` is `true` and an existing config fails parsing or validation, it is
    /// copied to `<filename>.invalid.bak` before returning [`AppConfig::default`].
    pub fn load_or_default_with_report(
        path: impl AsRef<Path>,
        persist_migration: bool,
        backup_invalid: bool,
    ) -> (Self, ConfigLoadReport) {
        let path = path.as_ref().to_path_buf();
        if !path.exists() {
            return (
                Self::default(),
                ConfigLoadReport {
                    path,
                    status: ConfigLoadStatus::DefaultUsed,
                },
            );
        }

        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                let reason = err.to_string();
                tracing::warn!(
                    path = %crate::logging::sanitize_path_for_log(&path),
                    error = %reason,
                    "failed to read config file; falling back to defaults"
                );
                return (
                    Self::default(),
                    ConfigLoadReport {
                        path,
                        status: ConfigLoadStatus::RecoveredFromInvalid {
                            reason,
                            backup_path: None,
                        },
                    },
                );
            }
        };

        match Self::from_toml_str_migrated(&raw) {
            Ok((config, from_version, notes)) => {
                let status = if from_version < CURRENT_CONFIG_VERSION {
                    tracing::info!(
                        path = %crate::logging::sanitize_path_for_log(&path),
                        from_version,
                        to_version = CURRENT_CONFIG_VERSION,
                        migrations = notes.len(),
                        "migrated user configuration schema"
                    );
                    if persist_migration {
                        let backup_name = format!(
                            "{}.v{from_version}.bak",
                            path.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("config.toml")
                        );
                        let backup_path = path.with_file_name(backup_name);
                        if !backup_path.exists() {
                            let _ = fs::copy(&path, &backup_path);
                        }
                        if let Err(err) = config.save(&path) {
                            tracing::warn!(
                                path = %crate::logging::sanitize_path_for_log(&path),
                                error = %err,
                                "failed to persist migrated configuration"
                            );
                        }
                    }
                    ConfigLoadStatus::Migrated {
                        from_version,
                        notes,
                    }
                } else {
                    ConfigLoadStatus::Loaded
                };
                (config, ConfigLoadReport { path, status })
            }
            Err(err) => {
                let reason = err.to_string();
                let backup_path = if backup_invalid {
                    let backup_name = format!(
                        "{}.invalid.bak",
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("config.toml")
                    );
                    let candidate = path.with_file_name(backup_name);
                    fs::copy(&path, &candidate).ok().map(|_| candidate)
                } else {
                    None
                };
                tracing::warn!(
                    path = %crate::logging::sanitize_path_for_log(&path),
                    error = %reason,
                    "invalid configuration detected; using defaults"
                );
                (
                    Self::default(),
                    ConfigLoadReport {
                        path,
                        status: ConfigLoadStatus::RecoveredFromInvalid {
                            reason,
                            backup_path,
                        },
                    },
                )
            }
        }
    }

    /// Validates and persists configuration atomically as pretty TOML at `path`.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let mut to_save = self.clone();
        if to_save.config_version < CURRENT_CONFIG_VERSION {
            to_save.config_version = CURRENT_CONFIG_VERSION;
        }
        to_save.validate()?;

        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let encoded =
            toml::to_string_pretty(&to_save).map_err(|e| ConfigError::Serialize(e.to_string()))?;

        // Write to a sibling temp file first so crashes never leave a truncated config.toml.
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, encoded)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            // Clean fallback for filesystems where rename over existing target needs replace/remove.
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Io(err));
        }
        Ok(())
    }

    /// Returns the platform-appropriate default configuration file path.
    pub fn default_config_path() -> PathBuf {
        resolve_config_path(
            std::env::var_os("APPDATA").as_deref(),
            std::env::var_os("USERPROFILE").as_deref(),
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            cfg!(target_os = "windows"),
        )
    }
}

/// Migrates a parsed TOML configuration tree from legacy unversioned (v0) or v1 schemas
/// up to [`CURRENT_CONFIG_VERSION`], validates it, and returns migration notes.
pub fn migrate_toml_value(
    mut value: toml::Value,
) -> Result<(AppConfig, u32, Vec<String>), ConfigError> {
    let table = value.as_table_mut().ok_or_else(|| {
        ConfigError::Parse("top-level TOML configuration must be a table".to_string())
    })?;

    let source_version = match table.get("config_version") {
        None => 0_u32,
        Some(toml::Value::Integer(v)) if *v >= 0 => u32::try_from(*v).unwrap_or(u32::MAX),
        Some(other) => {
            return Err(ConfigError::Invalid(format!(
                "config_version must be a non-negative integer, got {other}"
            )));
        }
    };

    if source_version > CURRENT_CONFIG_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: source_version,
            max_supported: CURRENT_CONFIG_VERSION,
        });
    }

    let mut notes = Vec::new();

    if source_version < CURRENT_CONFIG_VERSION {
        // v0 -> current: rename legacy top-level [audio] section into [playback]
        if let Some(legacy_audio) = table.remove("audio")
            && let Some(audio_tbl) = legacy_audio.as_table()
        {
            let playback_tbl = table
                .entry("playback")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if let Some(target) = playback_tbl.as_table_mut() {
                for (k, v) in audio_tbl {
                    target.entry(k.clone()).or_insert_with(|| v.clone());
                }
                notes.push("migrated legacy [audio] section to [playback]".to_string());
            }
        }

        // v0 -> current: rename legacy top-level [log] section into [logging]
        if let Some(legacy_log) = table.remove("log")
            && let Some(log_tbl) = legacy_log.as_table()
        {
            let logging_tbl = table
                .entry("logging")
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if let Some(target) = logging_tbl.as_table_mut() {
                for (k, v) in log_tbl {
                    target.entry(k.clone()).or_insert_with(|| v.clone());
                }
                notes.push("migrated legacy [log] section to [logging]".to_string());
            }
        }

        // Migrate deprecated keys inside [theme]
        if let Some(toml::Value::Table(theme_tbl)) = table.get_mut("theme")
            && let Some(name_val) = theme_tbl.remove("name")
            && !theme_tbl.contains_key("preset")
        {
            theme_tbl.insert("preset".to_string(), name_val);
            notes.push("migrated legacy theme.name to theme.preset".to_string());
        }

        // Migrate deprecated keys inside [playback]
        if let Some(toml::Value::Table(pb_tbl)) = table.get_mut("playback") {
            for (old_key, new_key) in [
                ("volume_percent", "default_volume_percent"),
                ("device", "output_device"),
                ("backend", "output_backend"),
                ("mode", "output_mode"),
            ] {
                if let Some(old_val) = pb_tbl.remove(old_key)
                    && !pb_tbl.contains_key(new_key)
                {
                    pb_tbl.insert(new_key.to_string(), old_val);
                    notes.push(format!("migrated playback.{old_key} to playback.{new_key}"));
                }
            }
            if let Some(buf_size) = pb_tbl.remove("buffer_size_bytes") {
                let sb_tbl = pb_tbl
                    .entry("stream_buffer")
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                if let Some(target) = sb_tbl.as_table_mut()
                    && !target.contains_key("capacity_bytes")
                {
                    target.insert("capacity_bytes".to_string(), buf_size);
                    notes.push(
                        "migrated playback.buffer_size_bytes to playback.stream_buffer.capacity_bytes"
                            .to_string(),
                    );
                }
            }
        }

        // Migrate deprecated [keybindings].rescan -> [keybindings].rescan_library
        if let Some(toml::Value::Table(kb_tbl)) = table.get_mut("keybindings")
            && let Some(rescan_key) = kb_tbl.remove("rescan")
            && !kb_tbl.contains_key("rescan_library")
        {
            kb_tbl.insert("rescan_library".to_string(), rescan_key);
            notes.push("migrated keybindings.rescan to keybindings.rescan_library".to_string());
        }

        // Migrate deprecated [library].directories -> [library].paths and legacy playlist dir aliases
        if let Some(toml::Value::Table(lib_tbl)) = table.get_mut("library") {
            if let Some(dirs) = lib_tbl.remove("directories")
                && !lib_tbl.contains_key("paths")
            {
                lib_tbl.insert("paths".to_string(), dirs);
                notes.push("migrated library.directories to library.paths".to_string());
            }
            for legacy_key in ["playlist_directory", "playlists_dir"] {
                if let Some(pdir) = lib_tbl.remove(legacy_key)
                    && !lib_tbl.contains_key("playlist_dir")
                {
                    lib_tbl.insert("playlist_dir".to_string(), pdir);
                    notes.push(format!(
                        "migrated library.{legacy_key} to library.playlist_dir"
                    ));
                }
            }
        }

        if source_version == 0 {
            notes.push(format!(
                "upgraded unversioned configuration to config_version {CURRENT_CONFIG_VERSION}"
            ));
        } else {
            notes.push(format!(
                "upgraded configuration from config_version {source_version} to {CURRENT_CONFIG_VERSION}"
            ));
        }
        table.insert(
            "config_version".to_string(),
            toml::Value::Integer(i64::from(CURRENT_CONFIG_VERSION)),
        );
    }

    let config: AppConfig = value
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e.to_string()))?;
    config.validate()?;
    Ok((config, source_version, notes))
}

fn non_empty_env(val: Option<&std::ffi::OsStr>) -> Option<&std::ffi::OsStr> {
    val.filter(|v| !v.is_empty() && !v.to_string_lossy().trim().is_empty())
}

fn resolve_config_path(
    appdata: Option<&std::ffi::OsStr>,
    userprofile: Option<&std::ffi::OsStr>,
    xdg_config_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    is_windows: bool,
) -> PathBuf {
    if is_windows {
        if let Some(dir) = non_empty_env(appdata) {
            return PathBuf::from(dir).join("termwave").join("config.toml");
        }
        if let Some(profile) = non_empty_env(userprofile) {
            return PathBuf::from(profile)
                .join(".config")
                .join("termwave")
                .join("config.toml");
        }
        return PathBuf::from("termwave.toml");
    }

    if let Some(xdg) = non_empty_env(xdg_config_home) {
        return PathBuf::from(xdg).join("termwave").join("config.toml");
    }
    if let Some(home_dir) = non_empty_env(home) {
        return PathBuf::from(home_dir)
            .join(".config")
            .join("termwave")
            .join("config.toml");
    }

    PathBuf::from("termwave.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_defaults_when_missing_and_persists_toml_roundtrip() {
        let temp_dir = std::env::temp_dir().join("termwave_phase32_config");
        let _ = fs::remove_dir_all(&temp_dir);
        let config_path = temp_dir.join("nested").join("config.toml");

        // Missing file returns sensible defaults
        let loaded_missing = AppConfig::load(&config_path).unwrap();
        assert_eq!(loaded_missing, AppConfig::default());
        assert!(loaded_missing.playback.media_controls);

        // Customize theme, hex color, keybinding, and playback defaults
        let custom = AppConfig {
            theme: ThemeConfig {
                preset: ThemePreset::Custom,
                accent: "#00ffcc".to_string(),
                ..ThemeConfig::from_preset(ThemePreset::Ocean)
            },
            keybindings: KeybindingsConfig {
                quit: "x".to_string(),
                ..KeybindingsConfig::default()
            },
            playback: PlaybackConfig {
                default_volume_percent: 80,
                seek_step_secs: 10,
                ..PlaybackConfig::default()
            },
            ..AppConfig::default()
        };

        custom.save(&config_path).unwrap();
        let reloaded = AppConfig::load(&config_path).unwrap();
        assert_eq!(reloaded, custom);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn rejects_invalid_colors_duplicate_keybindings_and_bad_ranges() {
        let mut cfg = AppConfig::default();
        cfg.theme.accent = "not_a_color".into();
        assert!(matches!(cfg.validate(), Err(ConfigError::Invalid(_))));

        let mut cfg2 = AppConfig::default();
        cfg2.keybindings.next_track = "p".into(); // duplicates previous_track
        assert!(matches!(cfg2.validate(), Err(ConfigError::Invalid(_))));

        let mut cfg3 = AppConfig::default();
        cfg3.playback.default_volume_percent = 120;
        assert!(matches!(cfg3.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn resolves_windows_and_linux_config_paths_and_ignores_empty_env_vars() {
        use std::ffi::OsStr;

        // Windows resolution: prefers non-empty APPDATA, falls back to USERPROFILE, then local file.
        assert_eq!(
            resolve_config_path(
                Some(OsStr::new(r"C:\Users\alice\AppData\Roaming")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
                true,
            ),
            PathBuf::from(r"C:\Users\alice\AppData\Roaming")
                .join("termwave")
                .join("config.toml")
        );
        assert_eq!(
            resolve_config_path(
                Some(OsStr::new("")),
                Some(OsStr::new(r"C:\Users\alice")),
                None,
                None,
                true,
            ),
            PathBuf::from(r"C:\Users\alice")
                .join(".config")
                .join("termwave")
                .join("config.toml")
        );
        assert_eq!(
            resolve_config_path(None, None, None, None, true),
            PathBuf::from("termwave.toml")
        );

        // Linux / Unix resolution: prefers non-empty XDG_CONFIG_HOME, falls back to HOME/.config.
        assert_eq!(
            resolve_config_path(
                None,
                None,
                Some(OsStr::new("/home/alice/.xdg")),
                Some(OsStr::new("/home/alice")),
                false,
            ),
            PathBuf::from("/home/alice/.xdg")
                .join("termwave")
                .join("config.toml")
        );
        assert_eq!(
            resolve_config_path(
                None,
                None,
                Some(OsStr::new("   ")),
                Some(OsStr::new("/home/alice")),
                false,
            ),
            PathBuf::from("/home/alice")
                .join(".config")
                .join("termwave")
                .join("config.toml")
        );
        assert_eq!(
            resolve_config_path(None, None, None, None, false),
            PathBuf::from("termwave.toml")
        );
    }

    #[test]
    fn persists_and_validates_logging_configuration() {
        let temp_dir = std::env::temp_dir().join("termwave_phase53_logging_config");
        let _ = fs::remove_dir_all(&temp_dir);
        let config_path = temp_dir.join("config.toml");

        let mut cfg = AppConfig::default();
        cfg.logging.level = crate::logging::LogLevel::Debug;
        cfg.logging.log_file = Some(temp_dir.join("termwave.log"));
        cfg.logging.include_targets = false;
        cfg.save(&config_path).unwrap();

        let reloaded = AppConfig::load(&config_path).unwrap();
        assert_eq!(reloaded.logging, cfg.logging);

        let mut bad = AppConfig::default();
        bad.logging.log_file = Some(PathBuf::from("   "));
        assert!(matches!(bad.validate(), Err(ConfigError::Invalid(_))));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn migrates_legacy_unversioned_and_v1_configs_to_current_schema() {
        let temp_dir = std::env::temp_dir().join("termwave_phase54_migration");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("config.toml");

        let legacy_toml = r#"
[theme]
name = "amber"

[audio]
volume_percent = 72
device = "USB DAC"
backend = "wasapi"
mode = "exclusive"
buffer_size_bytes = 262144

[log]
level = "info"

[library]
directories = ["/srv/flac"]
scan_on_startup = true
"#;
        fs::write(&path, legacy_toml).unwrap();

        let (migrated, report) = AppConfig::load_or_default_with_report(&path, true, true);
        assert_eq!(migrated.config_version, CURRENT_CONFIG_VERSION);
        assert_eq!(migrated.theme.preset, ThemePreset::Amber);
        assert_eq!(migrated.playback.default_volume_percent, 72);
        assert_eq!(migrated.playback.output_device.as_deref(), Some("USB DAC"));
        assert_eq!(migrated.playback.output_backend, OutputBackend::Wasapi);
        assert_eq!(migrated.playback.output_mode, OutputMode::Exclusive);
        assert_eq!(migrated.playback.stream_buffer.capacity_bytes, 262_144);
        assert_eq!(migrated.logging.level, crate::logging::LogLevel::Info);
        assert_eq!(migrated.library.paths, vec![PathBuf::from("/srv/flac")]);
        assert!(migrated.library.scan_on_startup);
        assert!(matches!(
            report.status,
            ConfigLoadStatus::Migrated {
                from_version: 0,
                ..
            }
        ));

        // Backup of legacy v0 config is preserved alongside the upgraded config
        let backup = temp_dir.join("config.toml.v0.bak");
        assert!(backup.exists());

        // Subsequent load sees CURRENT_CONFIG_VERSION with no re-migration needed
        let (reloaded, second_report) = AppConfig::load_or_default_with_report(&path, true, true);
        assert_eq!(reloaded, migrated);
        assert_eq!(second_report.status, ConfigLoadStatus::Loaded);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn migrates_v1_and_v2_configs_deterministically_to_v3_with_backups() {
        let temp_dir = std::env::temp_dir().join("termwave_phase96_v3_migration");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        // v1 config using legacy [keybindings].rescan & [library].playlists_dir
        let v1_path = temp_dir.join("v1.toml");
        let v1_toml = r#"
config_version = 1

[keybindings]
rescan = "g"

[library]
paths = ["/srv/music"]
playlists_dir = "/srv/playlists"
"#;
        fs::write(&v1_path, v1_toml).unwrap();
        let (v1_cfg, v1_report) = AppConfig::load_or_default_with_report(&v1_path, true, true);
        assert_eq!(v1_cfg.config_version, 3);
        assert_eq!(v1_cfg.keybindings.rescan_library, "g");
        assert_eq!(
            v1_cfg.library.playlist_dir,
            Some(PathBuf::from("/srv/playlists"))
        );
        assert!(v1_cfg.tui.mouse_enabled);
        assert_eq!(v1_cfg.playback.resample_quality, ResampleQuality::Off);
        assert!(v1_cfg.playback.media_controls);
        assert!(temp_dir.join("v1.toml.v1.bak").exists());
        assert!(matches!(
            v1_report.status,
            ConfigLoadStatus::Migrated {
                from_version: 1,
                ..
            }
        ));

        // v2 config missing v3 fields upgrades cleanly to v3 while keeping custom values
        let v2_path = temp_dir.join("v2.toml");
        let v2_toml = r#"
config_version = 2

[tui]
mouse_enabled = false

[playback]
default_volume_percent = 90
output_mode = "exclusive"

[library]
paths = ["/media/lossless"]
playlist_dir = "/media/playlists"
"#;
        fs::write(&v2_path, v2_toml).unwrap();
        let (v2_cfg, v2_report) = AppConfig::load_or_default_with_report(&v2_path, true, true);
        assert_eq!(v2_cfg.config_version, 3);
        assert!(!v2_cfg.tui.mouse_enabled);
        assert_eq!(v2_cfg.playback.default_volume_percent, 90);
        assert_eq!(v2_cfg.playback.output_mode, OutputMode::Exclusive);
        assert_eq!(v2_cfg.playback.resample_quality, ResampleQuality::Off);
        assert!(v2_cfg.playback.media_controls);
        assert_eq!(
            v2_cfg.library.playlist_dir,
            Some(PathBuf::from("/media/playlists"))
        );
        assert!(temp_dir.join("v2.toml.v2.bak").exists());
        assert!(matches!(
            v2_report.status,
            ConfigLoadStatus::Migrated {
                from_version: 2,
                ..
            }
        ));

        // Rejects empty/whitespace library.playlist_dir during validation
        let mut invalid = AppConfig::default();
        invalid.library.playlist_dir = Some(PathBuf::from("   "));
        assert!(matches!(invalid.validate(), Err(ConfigError::Invalid(_))));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn recovers_gracefully_from_corrupt_invalid_and_future_version_configs() {
        let temp_dir = std::env::temp_dir().join("termwave_phase54_recovery");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        // 1. Malformed TOML syntax
        let corrupt_path = temp_dir.join("corrupt.toml");
        fs::write(&corrupt_path, "[playback\nbroken = ===").unwrap();
        assert!(matches!(
            AppConfig::load(&corrupt_path),
            Err(ConfigError::Parse(_))
        ));
        let (fallback, report) = AppConfig::load_or_default_with_report(&corrupt_path, false, true);
        assert_eq!(fallback, AppConfig::default());
        assert!(matches!(
            report.status,
            ConfigLoadStatus::RecoveredFromInvalid {
                backup_path: Some(_),
                ..
            }
        ));
        assert!(temp_dir.join("corrupt.toml.invalid.bak").exists());

        // 2. Semantic validation failure
        let bad_val_path = temp_dir.join("bad_val.toml");
        fs::write(&bad_val_path, "[playback]\ndefault_volume_percent = 250\n").unwrap();
        assert!(matches!(
            AppConfig::load(&bad_val_path),
            Err(ConfigError::Invalid(_))
        ));
        let (fallback2, report2) =
            AppConfig::load_or_default_with_report(&bad_val_path, false, false);
        assert_eq!(fallback2, AppConfig::default());
        assert!(matches!(
            report2.status,
            ConfigLoadStatus::RecoveredFromInvalid {
                backup_path: None,
                ..
            }
        ));

        // 3. Future unknown config_version
        let future_path = temp_dir.join("future.toml");
        fs::write(&future_path, "config_version = 999\n").unwrap();
        assert!(matches!(
            AppConfig::load(&future_path),
            Err(ConfigError::UnsupportedVersion {
                found: 999,
                max_supported: CURRENT_CONFIG_VERSION
            })
        ));
        let (fallback3, report3) =
            AppConfig::load_or_default_with_report(&future_path, false, false);
        assert_eq!(fallback3, AppConfig::default());
        assert!(matches!(
            report3.status,
            ConfigLoadStatus::RecoveredFromInvalid { .. }
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn validates_library_paths_and_saves_atomically_without_leaving_temp_files() {
        let temp_dir = std::env::temp_dir().join("termwave_phase54_atomic");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let path = temp_dir.join("config.toml");

        let mut bad = AppConfig::default();
        bad.library.paths.push(PathBuf::from("   "));
        assert!(matches!(bad.save(&path), Err(ConfigError::Invalid(_))));
        assert!(!path.exists());

        let mut cfg = AppConfig::default();
        cfg.library.paths.push(PathBuf::from("/music/lossless"));
        cfg.save(&path).unwrap();
        cfg.theme = ThemeConfig::from_preset(ThemePreset::Forest);
        cfg.save(&path).unwrap();

        let reloaded = AppConfig::load(&path).unwrap();
        assert_eq!(reloaded.theme.preset, ThemePreset::Forest);
        assert_eq!(
            reloaded.library.paths,
            vec![PathBuf::from("/music/lossless")]
        );

        // Ensure no leftover .tmp files remain in directory
        let entries: Vec<_> = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.toml".to_string()]);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn deserializes_v3_theme_without_new_surface_tokens_using_defaults() {
        let partial_v3 = r#"
version = 3

[theme]
preset = "midnight"
accent = "cyan"
"#;
        let parsed: AppConfig = toml::from_str(partial_v3).unwrap();
        parsed.validate().unwrap();
        assert_eq!(parsed.theme.surface, "reset");
        assert_eq!(parsed.theme.progress_filled, "cyan");
        assert_eq!(parsed.theme.progress_track, "dark_gray");
        assert!(!parsed.theme.badge_bg.is_empty());
    }
}
