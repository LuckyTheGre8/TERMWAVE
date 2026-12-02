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
    EqualizerConfig, OutputBackend, OutputMode, ReplayGainConfig, StreamBufferConfig,
    VisualizerConfig,
};
use crate::logging::LoggingConfig;

/// Errors produced when loading, validating, or persisting configuration.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Configuration contains an invalid value or conflicting keybinding.
    #[error("invalid configuration: {0}")]
    Invalid(String),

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
    /// User-customized colors.
    Custom,
}

impl ThemePreset {
    /// Ordered list of built-in selectable presets.
    pub const BUILTIN: [Self; 5] = [
        Self::Midnight,
        Self::Ocean,
        Self::Amber,
        Self::Forest,
        Self::Monochrome,
    ];

    /// Cycles to the next built-in preset.
    pub fn next(self) -> Self {
        match self {
            Self::Midnight => Self::Ocean,
            Self::Ocean => Self::Amber,
            Self::Amber => Self::Forest,
            Self::Forest => Self::Monochrome,
            Self::Monochrome | Self::Custom => Self::Midnight,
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
}

/// Parses a named terminal color or `#RRGGBB` hex color string.
pub fn parse_color_spec(raw: &str) -> Result<ColorSpec, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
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
    pub toggle_help: String,
    pub quit: String,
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

/// Top-level Termwave application configuration.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Terminal UI theme and color settings.
    pub theme: ThemeConfig,
    /// Customizable global keyboard shortcuts.
    pub keybindings: KeybindingsConfig,
    /// Playback defaults.
    pub playback: PlaybackConfig,
    /// Structured logging and diagnostic settings.
    pub logging: LoggingConfig,
}

impl AppConfig {
    /// Validates all configuration sections.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.theme.validate()?;
        self.keybindings.validate()?;
        self.playback.validate()?;
        self.logging.validate().map_err(ConfigError::Invalid)?;
        Ok(())
    }

    /// Loads configuration from `path`, returning sensible defaults if the file
    /// does not exist yet.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let config: Self = toml::from_str(&raw).map_err(|e| ConfigError::Parse(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Validates and persists configuration as pretty TOML at `path`.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        self.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let encoded =
            toml::to_string_pretty(self).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        fs::write(path, encoded)?;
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
}
