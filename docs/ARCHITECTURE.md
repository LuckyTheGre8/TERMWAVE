# Termwave Architecture

Termwave separates presentation, playback, metadata/CUE extraction, library/playlist persistence, OS media controls, logging, and configuration into independent Rust modules under `#![forbid(unsafe_code)]` so local playback remains reliable, offline-capable, and extensible.

## Crate Layout

```text
src/
├── main.rs                    # Thin binary entry point (propagates anyhow::Result)
├── lib.rs                     # Library root exposing top-level module boundaries
├── cli.rs                     # Clap CLI (play, info, scan, playlist, tui, devices, diagnostics, config)
├── logging.rs                 # Tracing initialization, secret/path redaction, DiagnosticReport
├── config.rs                  # Versioned AppConfig (v3), v0/v1/v2->v3 migration, atomic TOML persistence
├── error.rs                   # Unified TermwaveError and crate Result<T> alias
├── media_controls/            # Optional OS media integration boundary
│   ├── mod.rs                 # MediaControlsHandle & MediaControlCommand synchronization
│   ├── mpris.rs               # Linux D-Bus MPRIS2 (org.mpris.MediaPlayer2.termwave via zbus)
│   └── smtc.rs                # Windows SMTC integration (via windows Media.Playback)
├── audio/                     # Audio engine boundary
│   ├── mod.rs                 # PlaybackState lifecycle, AudioError, and module exports
│   ├── source.rs              # AudioSource trait, LocalFileSource, MemoryAudioSource, NonSeekableSource
│   ├── buffer.rs              # Bounded ring buffer (StreamBuffer / BufferedStreamSource)
│   ├── http/                  # Modular HTTP/HTTPS source, Config, TransferReader, RecoveryPolicy
│   ├── network.rs             # WebDAV (PROPFIND/Basic Auth) & SMB/UNC/mountpoint NetworkFileSource
│   ├── validation.rs          # Magic-byte & container validation across all supported codecs
│   ├── decoder.rs             # Source-agnostic Symphonia AudioDecoder (FLAC/WAV/AIFF/ALAC/MP3/OGG/AAC)
│   ├── preload.rs             # Off-thread PreloadedTrack decoder preparation
│   ├── seek.rs                # SeekCoordinator & PlaybackSpan (CUE virtual track boundaries)
│   ├── queue.rs               # TrackQueue, history stacks, shuffle/repeat, boundary guards
│   ├── volume.rs              # Volume normalization, mute state, and clipping prevention
│   ├── replay_gain.rs         # Optional ReplayGain track/album scaling + preamp + clipping guard
│   ├── equalizer.rs           # Optional 10-band ISO RBJ biquad equalizer processor
│   ├── resampler.rs           # Opt-in Rubato polyphase resampler with fixed scratch buffers
│   ├── visualizer.rs          # Lock-free AudioSampleTap & zero-alloc radix-2 FFT SpectrumAnalyzer
│   ├── channel_source.rs      # Real-time DSP source & gapless promotion with recycled Vec<f32> chunks
│   ├── worker.rs              # Dedicated decoder worker thread & chunk recycling loop
│   ├── playback.rs            # PlaybackController state machine, hotplug recovery, playback runners
│   └── output/                # Encapsulated AudioOutputBackend boundary
│       ├── mod.rs             # AudioOutputBackend trait, OutputDeviceInfo, bit_perfect_verified
│       ├── cpal_backend.rs    # Rodio/CPAL shared output & default enumeration
│       ├── wasapi_exclusive.rs# Windows WASAPI exclusive (StreamMode::EventsExclusive) + fallback
│       └── alsa_exclusive.rs  # Linux ALSA hw:X,Y probing, PipeWire clock locking & JACK fallback
├── metadata/                  # Tag, CUE sheet, and artwork extraction boundary
│   ├── mod.rs                 # Lofty multi-codec metadata + ReplayGain parsing
│   ├── artwork.rs             # Container pre-scan size guards (fLaC/ID3v2/covr/OggS) & image header parsing
│   └── cue.rs                 # Bounded CUE sheet parser (BOM, TRACK, INDEX 00/01, traversal guards)
├── library/                   # Scanning, SQLite persistence, playlists, search, favorites, history
│   ├── mod.rs                 # Library exports and high-level orchestration
│   ├── scanner.rs             # Walkdir recursive & non-blocking background multi-codec/CUE scanning
│   ├── db.rs                  # SQLite Schema v7 (WAL, FTS5, covering indexes, playlists, CUE spans)
│   ├── indexer.rs             # Transactional library indexing, CUE track indexing, move/orphan handling
│   ├── playlists.rs           # Saved playlist repository & TrackQueue round-trip serialization
│   ├── m3u.rs                 # Bounded M3U/M3U8 parser/serializer with traversal & NUL warnings
│   ├── search.rs              # FTS5 & COLLATE NOCASE partial search across tracks, artists, albums
│   ├── favorites.rs           # Persistent favorites with missing-file pruning
│   ├── history.rs             # Write-throttled playback history batching & recently-played queries
│   └── network.rs             # WebDAV PROPFIND & NAS root discovery/indexing
└── tui/                       # Ratatui + Crossterm terminal user interface
    ├── mod.rs                 # Event loop, mouse/key dispatch, controller synchronization
    ├── terminal.rs            # Raw mode, alternate screen, mouse capture, panic-safe restore
    ├── layout.rs              # Responsive dashboard, Home/Library/Playlists/Visualizer/Settings views
    ├── browser.rs             # O(1)-cached LibraryBrowser & virtual track display
    ├── now_playing.rs         # NowPlayingInfo, audio stats, ReplayGain/EQ/Resampler/Exclusive status
    ├── keymap.rs              # Configurable keybindings & conflict-free contextual shortcuts
    ├── search.rs              # Interactive `/` library search overlay
    ├── theme.rs               # Color presets & custom hex/named TUI themes
    └── artwork.rs             # Kitty, Ghostty, iTerm2, multiplexer guard & TextPlaceholder artwork
```

## Module Responsibilities and Boundaries

### `cli` (`src/cli.rs`)
- Parses arguments and subcommands using `clap`: `play`, `info` (`--json` & URL redaction), `scan` (`--verify-headers`, `--no-prune`, `--force`, `--db`), `playlist` (`list`, `create`, `rename`, `delete`, `import`, `export`), `tui`, `devices`, `diagnostics`, and `config` (`path`, `show`, `init`, `reset`).
- Applies persisted `AppConfig` v3 defaults and delegates execution to core subsystems (`audio`, `library`, `metadata`, `tui`, `logging`, `config`) without owning decoding or SQL logic.

### `audio` (`src/audio/`)
- Layered architecture:
  `PlaybackController -> TrackQueue / PreloadedTrack -> AudioSource -> AudioDecoder -> ChannelAudioSource (ReplayGain -> Equalizer -> AudioResampler -> Clipping Guard -> AudioSampleTap) -> AudioOutputBackend`.
- **Multi-Codec Decoding (`decoder.rs`):** Supports FLAC, WAV, AIFF, ALAC, MP3, OGG Vorbis, and AAC-LC via Symphonia, decoupled from filesystem paths via `AudioSource` (`LocalFileSource`, `HttpStreamSource`, `NetworkFileSource`, `MemoryAudioSource`). Lossy formats honestly leave `bits_per_sample = None`.
- **Virtual Spans & Seeking (`seek.rs`):** `PlaybackSpan` supports bounded CUE album track playback (`start_offset` .. `end_offset`) and relative seeking within backing container files without copying audio data.
- **Output Backends & Bit-Perfect Reporting (`output/`):** `AudioOutputBackend` separates cross-platform `cpal_backend.rs` shared playback from `wasapi_exclusive.rs` (Windows `StreamMode::EventsExclusive`, `5.1`/`7.1` speaker masks, sleep/wake `DeviceLost` recovery) and `alsa_exclusive.rs` (Linux ALSA `hw:X,Y` & PipeWire clock locking). `OutputDeviceInfo::bit_perfect_verified` is `true` only when unmixed exclusive delivery, matched sample rates, and neutral DSP are verified.
- **Resampling & Hotplug (`resampler.rs`, `playback.rs`):** Opt-in `AudioResampler` uses pre-allocated `rubato` scratch buffers cleanly off the real-time sink callback. `DeviceLost` pauses playback preserving queue/position and supports manual or `auto_reconnect` recovery.

### `metadata` (`src/metadata/`) & `library` (`src/library/`)
- **Metadata & Bounded Artwork (`metadata/`):** `Lofty` tag extraction plus pre-scan size enforcement (`check_container_picture_sizes`) for `fLaC` `PICTURE` & huge `VORBIS_COMMENT` blocks, `ID3v2` `APIC`/`PIC`, ISO BMFF `covr`, and `OggS` lacing packets. `cue.rs` enforces file size/line caps, monotonic `INDEX` timestamps, NUL rejection, and relative `FILE` directory traversal rejection.
- **SQLite Schema v7 (`library/db.rs`):** Bundled SQLite with WAL mode, `PRAGMA temp_store = MEMORY`, `PRAGMA cache_size = -16384`, FTS5 `tracks_fts`, covering indexes for playlists and CUE spans (`idx_tracks_source_file_span`, `idx_playlist_tracks_playlist_track`), playlists repository (`playlists.rs`), and `.m3u`/`.m3u8` parser/serializer (`m3u.rs`) with path-traversal and NUL warnings.

### `tui` (`src/tui/`) & `media_controls` (`src/media_controls/`)
- **TUI (`tui/`):** Ratatui + Crossterm dashboard supporting keyboard navigation, configurable `[keybindings]`, interactive ReplayGain (`y`/`v`/`{`/`}`), 10-band EQ (`e`/`x`/`,`/`.`/`<`/`>`), background scan trigger (`u`), optional mouse click-to-seek & scroll (`[tui].mouse_enabled`), Ghostty/Kitty/iTerm2 artwork with `tmux`/`screen` multiplexer guard, and raw-mode/mouse-safe `restore_terminal_state()`.
- **OS Media Controls (`media_controls/`):** Background worker bridging `PlaybackController` snapshots and external OS commands (`Play`, `Pause`, `Next`, `Previous`, `Stop`, `Seek`) over D-Bus MPRIS2 (`zbus` on Linux) and SMTC (`windows` crate on Windows).

### `config` (`src/config.rs`) & `logging` (`src/logging.rs`)
- **`config.rs`:** `CURRENT_CONFIG_VERSION = 3` (`AppConfig`, `[tui]`, `[playback]`, `[library]`, `[keybindings]`, `[theme]`, `[logging]`), atomic TOML writes, `.invalid.bak` recovery, and automatic `v0`/`v1`/`v2` -> `v3` migration.
- **`logging.rs`:** `tracing` + `tracing-subscriber`, URL credential / Bearer / Basic / query-token / home-path redaction (`redact_sensitive_text`), and sanitized `DiagnosticReport`.

## Error-Handling Conventions

1. **Domain errors (`thiserror`):** Each subsystem defines a `#[non_exhaustive]` error enum (`AudioError`, `MetadataError`, `LibraryError`, `ConfigError`, `LoggingError`, `TuiError`).
2. **Library boundary (`TermwaveError`):** `src/error.rs` unifies subsystem errors via `#[from]` conversions.
3. **CLI boundary (`anyhow`):** `cli::run()` and `main()` attach user-facing context while preserving typed errors in tests and library code.
