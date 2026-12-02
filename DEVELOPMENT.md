# Termwave Development Log & Feature Inventory

**Last Updated:** 2026-12-02  
**Current Roadmap Position:** Phase 57 / 57 (Stage 7: Reliability, Performance and Release — Complete)  
**Latest Commit:** Phase 57 (`chore: prepare v1.0.0 release`, tagged `v1.0.0`)

---

## 1. Executive Summary

Termwave is a lightweight, cross-platform (Windows & Linux), offline-first, lossless-first terminal Hi-Fi music player written in Rust (Edition 2024, MSRV 1.87).

### Completed Milestones
- **Milestone 1 — Working Local FLAC Player** (Stage 1, Phases 01–08): Complete
- **Milestone 2 — Functional Audio Engine** (Stage 2, Phases 09–15): Complete
- **Milestone 3 — Persistent Music Library** (Stage 3, Phases 16–23): Complete
- **Milestone 4 — Full Interactive Terminal Music Player** (Stage 4, Phases 24–33): Complete
- **Milestone 5 — Advanced Hi-Fi Audio Player** (Stage 5, Phases 34–41): Complete
- **Milestone 6 — Local and Network Music Playback** (Stage 6, Phases 42–48): Complete
- **Milestone 7 — Termwave v1.0** (Stage 7, Phases 49–57): Complete

### Verification Baseline
- `cargo fmt --check`: Passing
- `cargo clippy --all-targets -- -D warnings`: 0 warnings
- `cargo test`: **270 tests passing** (219 unit tests, 16 `flac_decoding` integration tests, 35 `playback_pipeline` integration tests)
- `cargo doc --no-deps`: Clean
- `cargo build` & `cargo build --release`: Clean

---

## 2. Phase-by-Phase Development History

### Stage 1 — Project Foundation and Core Playback (Milestone 1)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **01** | Project initialization | `bd899e3` `chore: initialize termwave project` | Rust 2024 package setup, `Cargo.toml`, `.gitignore`, initial `README.md`. |
| **02** | Modular architecture | `8ed9133` `refactor: establish modular application architecture` | Separated `cli`, `audio`, `metadata`, `library`, `config`, and `error` (`TermwaveError` via `thiserror`, CLI `anyhow`) documented in `docs/ARCHITECTURE.md`. |
| **03** | CLI interface | `3ac4f29` `feat: add initial CLI interface` | Integrated `clap` (`--help`, `--version`, `play <file>...`, and subcommand scaffolding). |
| **04** | File validation | `2b128e2` `feat: add audio file validation` | Implemented `src/audio/validation.rs`: existence, regular-file, non-zero size, permission/Windows lock checks, `.flac` extension & `"fLaC"` magic header checks. |
| **05** | FLAC decoding | `6cc1285` `feat: add FLAC decoding support` | Integrated `symphonia` (`src/audio/decoder.rs`) supporting 16/24-bit and 44.1–192 kHz mono/stereo FLAC streams plus `tests/flac_decoding.rs`. |
| **06** | Audio output initialization | `7e69ad2` `feat: initialize system audio output` | Encapsulated `rodio` / `cpal` (`src/audio/output.rs`) with default device detection, missing-device errors, and cross-platform WASAPI/ALSA handling. |
| **07** | Basic playback | `5cc0814` `feat: implement local FLAC playback` | Connected decoder worker thread and bounded ring-buffer channel to `AudioOutput` (`src/audio/playback.rs`) with clean Ctrl+C shutdown and `tests/playback_pipeline.rs`. |
| **08** | Playback error handling | `7deb0d1` `fix: improve playback error handling` | Trapped corrupted frames, truncated streams, non-finite PCM samples, and asynchronous CPAL device loss (`AudioError::DeviceLost`). |

### Stage 2 — Playback Engine (Milestone 2)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **09** | Play and pause | `b3ed178` `feat: add playback controls` | Added `PlaybackController` (`pause`, `resume`, `toggle_pause`) with validated `PlaybackState` transitions (`InvalidState` guards) and interactive stdin controls. |
| **10** | Stop functionality | `6da63d6` `feat: add playback stop control` | Added `stop()` releasing player/sink/decoder resources, resetting position, and aborting cleanly during `Loading`. |
| **11** | Track navigation | `990f206` `feat: add track navigation` | Added `TrackQueue` (`src/audio/queue.rs`) with `next_track()`, `previous_track()`, visited back-history stack, and playlist boundary enforcement. |
| **12** | Volume management | `894e36d` `feat: add volume management` | Added `VolumeState` (`src/audio/volume.rs`) with `[0.0, 1.0]` unity-capped gain, `0..=100%` control, mute preservation, and `prevent_clipping` sample clamping. |
| **13** | Seeking | `46cb207` `feat: add playback seeking` | Added `SeekCapabilities` and off-audio-thread `SeekCoordinator` supporting forward, backward, and absolute seeking during `Playing` and `Paused` states. |
| **14** | Playback state tracking | `57574bf` `feat: add playback state tracking` | Added centralized `PlaybackSnapshot`, monotonic `revision()`, bounded `subscribe()` channels, `wait_for_update()`, `last_error()`, and paused-time exclusion from elapsed position. |
| **15** | Gapless playback groundwork | `5089248` `feat: prepare gapless playback support` | Added `TrackQueue::peek_next()`, background `PreloadedTrack::preload()`, `AudioOutput` stream reuse across tracks, and preserved volume/mute/session state across transitions. |

### Stage 3 — Metadata and Music Library (Milestone 3)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **16** | Metadata extraction | `76c508e` `feat: extract audio metadata` | Integrated `lofty` (`src/metadata/`) extracting Vorbis comments (`title`, `artist`, `album`, `album_artist`, `track`, `disc`, `genre`, `year`, `date`), stream properties, and missing/malformed tag fallbacks. |
| **17** | Embedded artwork | `32cac39` `feat: support embedded album artwork` | Added `src/metadata/artwork.rs`: front/back cover prioritization, magic-byte & MIME format detection (`PNG`/`JPEG`/`GIF`/`WebP`/`BMP`/`TIFF`), header dimension parsing, FLAC `PICTURE` block pre-scan memory cap (8 MiB default), and terminal cell layout / textual placeholder preparation. |
| **18** | Directory scanning | `1c519c4` `feat: add recursive music library scanning` | Integrated `walkdir` (`src/library/scanner.rs`) with recursive traversal, `.flac` detection, hidden/empty/irrelevant file filtering, non-fatal `ScanWarning`s for inaccessible subdirs, and non-blocking `spawn_directory_scan` with `ScanProgress` & cooperative cancellation. |
| **19** | SQLite database | `a6be7ff` `feat: add persistent music library` | Integrated `rusqlite` (bundled SQLite) in `src/library/db.rs` with WAL mode, `PRAGMA foreign_keys = ON`, transactional `schema_migrations`, `artists`/`albums`/`tracks` tables, indexes, and typed CRUD/upsert APIs. |
| **20** | Library indexing | `9c1c73d` `feat: index scanned music files` | Added `src/library/indexer.rs`: transactional batch indexing, path normalization & deduplication, unchanged-file skipping (`file_size` + `last_modified`), changed-file metadata updates, move/rename in-place reconciliation, missing-file pruning, and orphan cleanup. |
| **21** | Music search | `ad4cc37` `feat: add library search` | Added Migration 2 (`COLLATE NOCASE` indexes + FTS5 `tracks_fts` with sync triggers) and `src/library/search.rs` (`search_tracks`, `search_artists`, `search_albums`, `search_library`) with partial matching, wildcard escaping, relevance ranking, and pagination. |
| **22** | Favorites | `d94ace2` `feat: add favorite tracks` | Added Migration 3 (`favorites` table with `ON DELETE CASCADE`) and `src/library/favorites.rs` (`add`, `remove`, `toggle`, `is_favorite`, `list_favorites`, `list_available_favorites`, `prune_missing_favorites`) with missing-file detection. |
| **23** | Playback history | `16e9f00` `feat: track playback history` | Added Migration 4 (`playback_history` table) and `src/library/history.rs` (`record_playback`, `recently_played`, `recently_played_unique_tracks`, plus write-throttled `HistoryRecorder` batching entries and filtering short skips). |

### Stage 4 — Terminal User Interface (In Progress)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **24** | TUI integration | `281f7d6` `feat: initialize terminal UI` | Integrated `ratatui` + `crossterm` (`src/tui/`), RAII `TuiTerminal` with raw-mode/alternate-screen/panic-hook restoration, event-driven `run_tui_loop` with dirty-redraw tracking, and wired `termwave tui`. |
| **25** | Main layout | `138852d` `feat: add terminal dashboard layout` | Added `src/tui/layout.rs`: responsive `DashboardLayout` (header, 10-section navigation sidebar, main content panel, bottom playback bar) adapting across wide, medium, and ultra-compact viewports. |
| **26** | Library browser | `597db5b` `feat: add interactive music library` | Added `src/tui/browser.rs` (`LibraryBrowser`, `ListCursor`) connecting SQLite queries (`tracks`, `albums`, `artists`, `favorites`, `recently_played`) to Ratatui stateful `List` widgets with per-section keyboard navigation. |
| **27** | Now-playing interface | `e3d7db5` `feat: add now playing interface` | Added `src/tui/now_playing.rs` (`NowPlayingInfo`) displaying live track, artist, album, playback state badge, volume, and source-vs-output audio properties with missing-metadata fallbacks. |
| **28** | Keyboard controls | `002143a` `feat: implement keyboard controls` | Added `src/tui/keymap.rs` (`resolve_key_action`, `dispatch_playback_action`, `DOCUMENTED_SHORTCUTS`) with conflict-free global & focus-scoped shortcuts, Shuffle/Repeat toggles, and the `?` Help overlay. |
| **29** | Playback progress | `f6e8439` `feat: add playback progress visualization` | Added Ratatui `LineGauge` progress bar with elapsed/total duration (`MM:SS` / `HH:MM:SS`), `0`–`9` percentage seeking + `seek_target_from_column`, and sub-second redraw throttling. |
| **30** | Playback queue | `9f1965e` `feat: add interactive playback queue` | Added `QueueSnapshot` synchronization on `PlaybackController`/`TrackQueue`, interactive `Queue` section display (active + upcoming tracks), and TUI actions to add (`a`), remove (`d`/`Del`), reorder (`K`/`J`), clear (`c`), and jump (`Enter`). |
| **31** | Search interface | `feat: add interactive library search` | Added `src/tui/search.rs` (`SearchViewState`, `SearchResultItem`), `/` interactive query input mode (`text_input_active`), category-badged results (`[Track]`, `[Artist]`, `[Album]`), and keyboard result navigation & enqueuing. |
| **32** | Themes and settings | `ff0ae4d` `feat: add customizable themes and settings` | Added `TuiTheme` and `SettingsView` (`src/tui/settings.rs` / `src/config/mod.rs`), persisted theme/shortcut preferences to TOML, and configurable keybindings via `resolve_key_action_with_config`. |
| **33** | Terminal artwork | `efbd5e7` `feat: render album artwork in terminal` | Added `src/tui/artwork.rs` (`TerminalImageProtocol` for Kitty, iTerm2, and text-placeholder fallback, escape-sequence encoding/cleanup, resize invalidation, track caching) and integrated the `Home` artwork pane in `src/tui/layout.rs`. |
| **34** | Codec and bit-depth information | `2c29ccd` `feat: display audio format information` | Added `channel_layout` & `format_channel_configuration` (`src/audio/decoder.rs`), separated `Source` vs `Decoded` (`32-bit float PCM (f32)`) vs `Output` in `NowPlayingInfo` (`src/tui/now_playing.rs`), `Home` layout (`src/tui/layout.rs`), and CLI playback banner (`src/cli.rs`). |
| **35** | Audio statistics | `fc0fbe7` `feat: add detailed audio statistics` | Added `format_file_size`, `estimate_bitrate_kbps`, and `format_sample_rate_khz` (`src/audio/decoder.rs`), `AudioStatistics` on `NowPlayingInfo` (`src/tui/now_playing.rs`), and `Stats:` display in `Home` (`src/tui/layout.rs`) and CLI track banner (`src/cli.rs`). |
| **36** | ReplayGain | `dfc3f08` `feat: add ReplayGain support` | Added `ReplayGainMetadata` tag parsing (`src/metadata/mod.rs`), `src/audio/replay_gain.rs` (`ReplayGainMode::Off`/`Track`/`Album`, preamp, peak clipping prevention), lock-free `AtomicU32` gain in `ChannelAudioSource`, `PlaybackConfig` persistence, and `RG:` status in `NowPlayingInfo`. |
| **37** | Equalizer | `b0a5769` `feat: add configurable equalizer` | Added 10-band ISO graphic equalizer (`src/audio/equalizer.rs`, `EqualizerConfig`, `EqualizerPreset`, `EqualizerProcessor` with RBJ peaking biquads, disabled/flat by default), real-time lock-free revision updates in `ChannelAudioSource`, `PlaybackConfig` persistence, and `EQ:` status in `NowPlayingInfo`. |
| **38** | Audio visualizer | `feat: add real-time spectrum visualizer` | Added `src/audio/visualizer.rs` (lock-free `AudioSampleTap` ring buffer, off-callback radix-2 FFT `SpectrumAnalyzer`, `VisualizerConfig` / `VisualizerStyle`), TUI `update_visualizer` throttling, `Home` spectrum bar rendering, and `PlaybackConfig` persistence. |
| **39** | Audio device selection | `181c429` `feat: support output device selection` | Added `enumerate_output_devices`, `AudioDeviceDescriptor`, `AudioOutput::open_device` / `open_device_with_error_sink`, and `is_device_still_available` (`src/audio/output.rs`); `PlaybackController` device preference & disconnection checks (`src/audio/playback.rs`), `PlaybackConfig::output_device` persistence, and `termwave devices` / `play --device` CLI support. |
| **40** | Exclusive output investigation | `6b32272` `feat: add platform-specific exclusive output support` | Added `OutputBackend`, `OutputMode` (`Shared` fallback), `OutputCapabilities` probing (`query_device_capabilities`, `available_output_backends`), `AudioOutput::open_configured`, resampling detection, `PlaybackConfig` persistence, and `docs/EXCLUSIVE_OUTPUT.md`. |
| **41** | Gapless playback | `feat: implement gapless track transitions` | Added `ChannelAudioSource` `source_finished` handoff, `try_prepare_gapless_next` / `append_gapless_source` / `promote_gapless_track` (`src/audio/playback.rs`), eliminated inter-track drain sleep, handled differing sample rates/channels, and added `gapless_transitions_across_matching_and_differing_flac_formats`. |

### Stage 6 — Streaming Infrastructure

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **42** | Generalize audio source architecture | `10076c8` `refactor: decouple playback from local files` | Added `src/audio/source.rs` (`AudioSource` trait, `SourceKind`, `SeekBehavior`, `SourceCapabilities`, `SourceLifecycleState`, `SourceDescriptor`, `LocalFileSource`, `MemoryAudioSource`, `NonSeekableSource`, `BoxedAudioSourceMediaBridge`), decoupled `FlacDecoder::from_audio_source` and `PreloadedTrack::from_local_source`, integrated into `play_single_queue_track` & `queue_gapless_next`, and verified seekable/non-seekable stream compliance. |
| **43** | Streaming buffer architecture | `e422e08` `feat: add streaming buffer architecture` | Added `src/audio/buffer.rs` (`StreamBuffer`, `StreamBufferProducer`, `StreamBufferConsumer`, `StreamBufferConfig`, `BufferStatus`, `BufferedStreamSource`), bounded ring buffering with backpressure, partial-read & `Interrupted` handling, prebuffer thresholds, underrun tracking/timeouts, background producer thread isolation, and `PlaybackConfig::stream_buffer` TOML persistence. |
| **44** | HTTP source | `938cfbf` `feat: add HTTP audio sources` | Integrated `reqwest` (`blocking` + `rustls` TLS) and added `src/audio/http.rs` (`HttpStreamSource`, `HttpClientConfig`, `HttpStreamMetadata`, `validate_http_url`) supporting HTTP/HTTPS streams, response status & timeout error mapping (`AudioError::InvalidUrl`/`HttpError`/`NetworkTimeout`/`TransferInterrupted`), interrupted transfer detection, and local mock HTTP server tests. |
| **45** | Remote FLAC decoding | `78ecfdf` `feat: support remote FLAC playback` | Connected `HttpStreamSource` to `FlacDecoder` & `PlaybackController` (`play_http_flac`, `play_http_flac_with_controller`, `HttpStreamSource::into_decoder_and_metadata`), added Symphonia stream-header `TrackMetadata` extraction & `MetadataAvailability` validation, enabled progressive decoding before complete download, routed HTTP/HTTPS URLs in `termwave play`, and tested with >1 MiB remote FLAC streams. |
| **46** | HTTP seeking | `1d87b70` `feat: support remote audio seeking` | Implemented HTTP `Range` support detection (`RangeSupport`, `Accept-Ranges: bytes`, `probe_range_support`), `206 Partial Content` range-based `Seek` on `HttpStreamSource` (including `Content-Range` verification & ignored-`Range` `200 OK` rejection), non-range stream fallback, and explicit seeking capability indicators (`SourceCapabilities::seek_indicator`, `NowPlayingInfo::seek_status_label`, CLI & TUI footer). |
| **47** | Network recovery | `84a2267` `feat: add streaming recovery` | Added `RecoveryPolicy` & `RecoverySnapshot` (`src/audio/http.rs`), mid-stream disconnect detection (`HttpTransferReader`) with bounded exponential backoff & HTTP `Range` resume, transient `429`/`5xx`/timeout connection retries, idle `read_timeout` & cancellable backoff preventing indefinite blocking, `PlaybackController::enter_buffering`/`exit_buffering` wiring to live ring-buffer underruns, and recovery tests. |
| **48** | NAS and network libraries | `d46d630` `feat: support network music libraries` | Added `NetworkFileSource` (`src/audio/network.rs`) and `src/library/network.rs` (`NetworkLibraryRoot`, `discover_network_library`, `index_network_library`, WebDAV `PROPFIND` XML traversal + Basic Auth, SMB/UNC `smb://` handling), remote FLAC header metadata indexing into SQLite, offline preservation of cached/local tracks, `play_network_flac` CLI/playback support, and `docs/NETWORK_LIBRARIES.md`. |

### Stage 7 — Reliability, Performance and Release

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **49** | Unit testing | `9134cf6` `test: expand audio engine test coverage` | Expanded unit test coverage across source handling (`source.rs`), file validation (`validation.rs`), metadata & artwork extraction (`metadata/mod.rs`, `metadata/artwork.rs`), queue history & reordering invariants (`queue.rs`), exhaustive 64-pair `PlaybackState` transition matrix & `PlaybackController` state/preference transitions (`audio/mod.rs`, `playback.rs`), and error variant coverage (`audio/mod.rs`, `error.rs`). |
| **50** | Integration testing | `2542da0` `test: add end-to-end playback tests` | Added end-to-end integration tests in `tests/playback_pipeline.rs` covering all shipped FLAC configurations (`16/44.1`, `24/48`, `24/96`, `24/192`), unsupported/spoofed files, local library scan -> SQLite index -> queue navigation (`jump`, `enqueue`, `remove`, `previous`), mid-stream HTTP disconnect + `Range` recovery, WebDAV & unreachable SMB network preservation, and stalled-stream shutdown latency. |
| **51** | Performance optimization | `326a41e` `perf: optimize audio processing` | Added non-blocking PCM chunk recycling between decoder worker and `ChannelAudioSource`, removed per-frame visualizer buffer `.clone()` + cached log bin bounds, buffered metadata/artwork I/O (`BufReader`), removed scanner `PathBuf` and indexer `TrackRecord` clones, cached `O(1)` browser album/artist counts, added viewport-windowed TUI list rendering and single `NowPlayingInfo` per frame, and verified load stability (`docs/PERFORMANCE.md`). |
| **52** | Cross-platform compatibility | `550f28f` `fix: improve Windows and Linux compatibility` | Fixed non-`Auto` backend selection in `AudioOutput::open_configured` (`WASAPI`/`ALSA`/`JACK`), stripped Windows `\\?\` / `\\?\UNC\` verbatim prefixes in library path normalization, guarded against empty `APPDATA`/`XDG_CONFIG_HOME`/`HOME` env vars (`resolve_config_path`), added backend selection, config path, `KeyEventKind::Release`/`Repeat`, and terminal compatibility tests, and documented dependencies in `docs/PLATFORM_DEPENDENCIES.md`. |
| **53** | Structured logging | `5171a20` `feat: add application logging` | Integrated `tracing` + `tracing-subscriber` (`src/logging.rs`), added `LogLevel`/`LoggingConfig` (`AppConfig`, `TERMWAVE_LOG`/`RUST_LOG`, `--log-level`, `--log-file`), instrumented audio initialization/fallback, decoding failures, and network failures, added URL/token/header/home-path redaction, added `termwave diagnostics` report command, and documented in `docs/LOGGING.md`. |
| **54** | Configuration persistence | `36be235` `feat: persist user preferences` | Added versioned `AppConfig` (`CURRENT_CONFIG_VERSION = 2`), `LibraryConfig`, atomic TOML `save()`, `migrate_toml_value()` (v0/v1 -> v2 schema/key migration with `.bak` backup), `load_or_default_with_report()` invalid-config recovery, `termwave config path|show|init|reset`, TUI/CLI preference persistence (`TuiState::persist_config`, `play` defaults), and `docs/CONFIGURATION.md`. |
| **55** | Documentation | `be4b5cc` `docs: complete project documentation` | Completed project documentation: rewrote `README.md` (installation, dependencies, keyboard shortcuts, audio architecture, supported formats, streaming capabilities, troubleshooting), added `CONTRIBUTING.md`, and updated `docs/ARCHITECTURE.md` to reflect the complete Phase 01–54 codebase. |
| **56** | Continuous integration | `5309c09` `ci: add automated build and test workflows` | Configured GitHub Actions workflow (`.github/workflows/ci.yml`) and PR checklist (`.github/PULL_REQUEST_TEMPLATE.md`) validating PRs and `main` pushes with `cargo fmt --all -- --check`, Linux/Windows `cargo clippy --locked --all-targets -- -D warnings`, Linux/Windows `cargo test --locked`, MSRV `1.87.0` + `cargo doc --locked --no-deps`, `Swatinem/rust-cache@v2` dependency caching, and release builds (`x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`). |
| **57** | Release preparation | `chore: prepare v1.0.0 release` (`v1.0.0`) | Finalized `1.0.0` version and `MIT OR Apache-2.0` licensing (`Cargo.toml`, `LICENSE-MIT`, `LICENSE-APACHE`), added `#![forbid(unsafe_code)]`, audited all 317 transitive dependency licenses (`docs/LICENSES.md`) and security controls (`SECURITY.md`), created `CHANGELOG.md` release notes and `.github/workflows/release.yml` binary packaging workflow, packaged & verified `dist/termwave-v1.0.0-windows-x86_64.zip` + release binary execution, and tagged `v1.0.0`. |

---

## 3. Feature Inventory by Subsystem

### Audio Engine (`src/audio/`)
- **Audio Source Abstraction (`source.rs`)**: `AudioSource` trait decoupling decoding and playback from direct filesystem assumptions; `SourceCapabilities` (seekable, content length, MIME type, stream title), `SeekBehavior`, `SourceLifecycleState`, `SourceDescriptor`, `LocalFileSource`, `MemoryAudioSource`, `NonSeekableSource`, and `BoxedAudioSourceMediaBridge` Symphonia bridge.
- **Streaming Buffer (`buffer.rs`)**: Thread-safe bounded ring buffer (`StreamBuffer` / `BufferedStreamSource`) with configurable capacity, prebuffering, partial-read handling, backpressure, and underrun telemetry.
- **HTTP/HTTPS Streaming (`http.rs`)**: `HttpStreamSource` powered by `reqwest` (`rustls` TLS) feeding `BufferedStreamSource` on a background thread with connection timeouts, HTTP status validation, and truncated-transfer detection.
- **FLAC Decoding (`decoder.rs`)**: Lossless 16-bit and 24-bit PCM decoding across 44.1 kHz, 48 kHz, 96 kHz, and 192 kHz (mono/stereo) via Symphonia; explicit `SeekCapabilities`.
- **File Validation (`validation.rs`)**: Pre-decode validation for missing files, directories, 0-byte files, permissions/locks, extensions, and `"fLaC"` magic bytes.
- **Output Backend (`output.rs`)**: `rodio` + `cpal` output stream initialization, device info reporting, and async device-disconnection detection.
- **Playback Pipeline (`playback.rs`)**: Non-blocking real-time audio callback fed by bounded channels; pause/resume/stop/seek/volume/mute; centralized `PlaybackController` snapshots & subscribers; background `PreloadedTrack` and stream reuse.
- **Queue & Volume (`queue.rs`, `volume.rs`)**: Multi-track queue navigation with history stack, lookahead, unity-capped volume, and anti-clipping sample clamping.

### Metadata & Artwork (`src/metadata/`)
- **Tag Extraction (`mod.rs`)**: Lofty-based Vorbis comment and stream property extraction with graceful fallback (`extract_metadata_or_default`).
- **Embedded Artwork (`artwork.rs`)**: Front/back cover selection, magic-byte & MIME detection, header pixel dimension parsing, FLAC `PICTURE` block size pre-scan guard, and terminal aspect-ratio layout + textual placeholder rendering.

### Persistent Music Library (`src/library/`)
- **Directory Scanner (`scanner.rs`)**: `walkdir` recursive traversal, `.flac` recognition, hidden/empty file filtering, non-fatal error warnings, and cancellable background scanning.
- **SQLite Database (`db.rs`)**: Bundled SQLite with WAL, foreign keys, and 4 versioned transactional migrations (`artists`, `albums`, `tracks`, `tracks_fts`, `favorites`, `playback_history`).
- **Indexer (`indexer.rs`)**: Deduplication, incremental rescanning, metadata updates, move/rename reconciliation preserving track IDs, deletion pruning, and orphan cleanup.
- **Search (`search.rs`)**: Indexed `COLLATE NOCASE` + FTS5 partial matching across tracks, artists, and albums with relevance sorting and pagination.
- **Favorites & History (`favorites.rs`, `history.rs`)**: Persistent favorites with missing-file handling; recently played & unique-track queries with write-throttled `HistoryRecorder` batching.

### Terminal User Interface (`src/tui/`) & CLI (`src/cli.rs`)
- **CLI (`cli.rs`)**: `termwave play [--volume N] [--mute] <FILE>...` with interactive stdin playback controls; `termwave tui` launcher; `--help` / `--version`.
- **Terminal Lifecycle (`terminal.rs`)**: Raw mode, alternate screen, cursor hiding, and idempotent `Drop` + panic-hook restoration.
- **Responsive Dashboard (`layout.rs`)**: Header, 10-section navigation sidebar, scrollable main library panel, 3-row playback bar with `LineGauge`, and centered `?` Help overlay.
- **Keyboard & Progress (`keymap.rs`, `now_playing.rs`, `browser.rs`)**: Conflict-free global/contextual shortcuts, `0`–`9` / `[` / `]` seeking, `NowPlayingInfo` with source-vs-output audio stats, and sub-second redraw throttling.

---

## 4. Core Dependencies (`Cargo.toml`)

| Crate | Version | Role |
|---|---|---|
| `anyhow` | `1.0` | Application/CLI error propagation |
| `clap` | `4.6` (`derive`) | CLI argument parsing |
| `crossterm` | `0.28` | Cross-platform terminal input & raw mode |
| `ctrlc` | `3.5` | Process Ctrl+C signal handling |
| `lofty` | `0.24.0` | Audio tag and embedded artwork parsing |
| `ratatui` | `0.29` | Terminal UI layout and widgets |
| `reqwest` | `0.13` (`blocking`, `rustls`) | HTTP and HTTPS audio stream retrieval |
| `rodio` | `0.23` (`playback`, `symphonia-flac`) | Audio playback output abstraction |
| `rusqlite` | `0.34` (`bundled`) | Embedded SQLite database |
| `symphonia` | `0.5` (`flac`) | Source-agnostic FLAC decoding |
| `thiserror` | `2.0` | Structured subsystem error enums |
| `walkdir` | `2.5` | Cross-platform recursive directory traversal |

---

## 5. Remaining Roadmap

- **Stages 1–5 (Phases 01–41)**: Complete (Milestones 1–5: Working local FLAC player, functional audio engine, persistent music library, terminal UI, advanced Hi-Fi audio features).
- **Stage 6 (Phases 42–57 — Streaming Infrastructure)**: Generalized audio sources (`42` - Complete), streaming buffer architecture (`43`), HTTP audio sources (`44`), remote FLAC decoding (`45`), progressive playback (`46`), network resilience (`47`), HTTP Range seeking (`48`), network music libraries (`49`), and streaming audio refinements (`50–57`).

---

## 6. Build & Verification Commands

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo doc --no-deps
cargo build --release
```
