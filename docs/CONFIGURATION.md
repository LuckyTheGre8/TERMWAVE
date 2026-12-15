# Configuration Persistence & Migration Guide

Termwave stores user preferences in a versioned TOML configuration file (`CURRENT_CONFIG_VERSION = 3`) with atomic writes, invalid-config recovery, and automatic schema migration.

## 1. Configuration File Locations
- **Windows:** `%APPDATA%\termwave\config.toml` (falling back to `%USERPROFILE%\.config\termwave\config.toml`, then `termwave.toml`).
- **Linux / Unix:** `$XDG_CONFIG_HOME/termwave/config.toml` (falling back to `$HOME/.config/termwave/config.toml`, then `termwave.toml`).
- Inspect or manage config files from the CLI:
  - `termwave config path` — print active config location.
  - `termwave config show` — print effective configuration (auto-migrating older schemas if needed).
  - `termwave config init` — create a default `config.toml` if missing.
  - `termwave config reset` — overwrite with default settings.

## 2. Stored User Preferences (`config_version = 3`)
`AppConfig` persists:
- `version = 3` (`CURRENT_CONFIG_VERSION = 3`)
- `[theme]` — preset (`midnight`, `ocean`, `amber`, `forest`, `monochrome`, `custom`) and individual named or `#RRGGBB` colors. Cycling themes in the TUI (`t` or `Enter` in Settings) persists automatically.
- `[keybindings]` — global keyboard shortcuts (including `rescan_library`, validated for single-character uniqueness across all bindings).
- `[playback]` — `default_volume_percent`, `seek_step_secs`, `output_device`, `output_backend` (`auto`, `wasapi`, `alsa`, `jack`), `output_mode` (`shared`, `exclusive`), `resample_quality` (`off`, `fast`, `medium`, `high`, `audiophile`), `auto_reconnect` (`bool`), `media_controls` (`bool`, Linux MPRIS2 / Windows SMTC toggle), `replay_gain`, `equalizer`, `visualizer`, and `stream_buffer`.
- `[library]` — `paths`, `playlist_dir` (`Option<PathBuf>`, validated non-empty), `scan_on_startup`, `verify_headers`.
- `[tui]` — `mouse_enabled` (`bool`, default `true` for click-to-seek and wheel scrolling).
- `[logging]` — `level`, `log_file`, `include_targets`.

## 3. Invalid Configuration Handling
- Strict `AppConfig::load(path)` reports typed `ConfigError::Parse`, `ConfigError::Invalid`, or `ConfigError::UnsupportedVersion` errors.
- Runtime startup (`AppConfig::load_or_default_with_report`) logs a warning, preserves any corrupted file as `<filename>.invalid.bak`, and starts safely with `AppConfig::default()`.

## 4. Schema Migration (v0 / v1 / v2 -> v3)
`migrate_toml_value` upgrades legacy unversioned (`v0`), `v1`, and `v2` TOML files transparently to `version = 3` (saving a `.v<N>.bak` backup before rewriting):
- **v0 / v1 -> v3:**
  - Legacy `[audio]` -> `[playback]` and `[log]` -> `[logging]`.
  - `playback.volume_percent` -> `playback.default_volume_percent`, `device` -> `output_device`, `backend` -> `output_backend`, `mode` -> `output_mode`, `buffer_size_bytes` -> `stream_buffer.capacity_bytes`.
  - `theme.name` -> `theme.preset`.
  - `library.directories` -> `library.paths`.
- **v1 / v2 -> v3:**
  - `[keybindings].rescan` -> `[keybindings].rescan_library`.
  - `[library].playlist_directory` or `[library].playlists_dir` -> `[library].playlist_dir`.
  - Applies safe `v3` defaults (`tui.mouse_enabled = true`, `playback.resample_quality = "off"`, `playback.auto_reconnect = false`, `playback.media_controls = true`) when absent.
