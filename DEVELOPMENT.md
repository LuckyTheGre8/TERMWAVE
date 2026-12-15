# Termwave Development Log & Feature Inventory

**Last Updated:** 2026-12-15  
**Current Roadmap Position:** Phase 103 / 103 (Stage 12: Integration, Docs, CI/CD & `v2.0.0` Release — Complete)  
**Latest Release Baseline:** Tagged `v2.0.0` (`Milestone 12`)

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
- **Milestone 8 — Architecture Polish, CLI Parity & TUI Ergonomics** (Stage 8, Phases 58–69): Complete
- **Milestone 9 — Playlists & CUE Sheet Support** (Stage 9, Phases 70–77): Complete
- **Milestone 10 — Multi-Codec Audio Engine** (Stage 10, Phases 78–86): Complete
- **Milestone 11 — Hardware Exclusive Audio, Resampling & OS Media Controls** (Stage 11, Phases 87–95): Complete
- **Milestone 12 — Integration, Docs, CI/CD & `v2.0.0` Release** (Stage 12, Phases 96–103): Complete

### Verification Baseline
- `cargo fmt --all -- --check`: Passing
- `cargo clippy --locked --all-targets -- -D warnings`: 0 warnings
- `cargo test --locked -- --test-threads=1`: **359 tests passing** (290 lib unit tests, 4 `cli_pipeline` integration tests, 16 `flac_decoding` integration tests, 49 `playback_pipeline` integration tests)
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps`: Clean
- `cargo build --locked --release`: Clean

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
| **57** | Release preparation | `6c490fb` `chore: prepare v1.0.0 release` (`v1.0.0`) | Finalized `1.0.0` version and `MIT OR Apache-2.0` licensing (`Cargo.toml`, `LICENSE-MIT`, `LICENSE-APACHE`), added `#![forbid(unsafe_code)]`, audited all 317 transitive dependency licenses (`docs/LICENSES.md`) and security controls (`SECURITY.md`), created `CHANGELOG.md` release notes and `.github/workflows/release.yml` binary packaging workflow, packaged & verified `dist/termwave-v1.0.0-windows-x86_64.zip` + release binary execution, and tagged `v1.0.0`. |

### Stage 8 — Architecture Polish, CLI Parity, and TUI Ergonomics (Milestone 8)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **58** | Modularize seek coordinator | `0ebffc0` | Extracted `SeekCoordinator` and virtual `PlaybackSpan` bounds into `src/audio/seek.rs`. |
| **59** | Extract gapless preloader | `f3693fe` | Isolated off-thread `PreloadedTrack` header/decoder probing into `src/audio/preload.rs`. |
| **60** | Split DSP source and worker | `748a281` | Separated `ChannelAudioSource` (`src/audio/channel_source.rs`) and decoder worker (`src/audio/worker.rs`). |
| **61** | Modularize HTTP subsystem | `0846361` | Split HTTP config, source, `HttpTransferReader`, and `RecoveryPolicy` cleanly under `src/audio/http/`. |
| **62** | Package metadata | `aa4f5b2` | Completed repository, docs.rs, keyword, and category metadata in `Cargo.toml`. |
| **63** | Implement `termwave info` | `2ae6faa` | Added `termwave info [--json] <target>` inspecting local files and remote URLs with credential redaction. |
| **64** | Implement `termwave scan` | `2457173` | Added `termwave scan [--verify-headers] [--no-prune] [--force] [--db]` directory indexing command. |
| **65** | TUI background scan trigger | `8376bdb` | Added non-blocking TUI `u` library rescan shortcut with atomic progress updates. |
| **66** | Interactive ReplayGain controls | `a086271` | Added `y`/`v`/`{`/`}` TUI ReplayGain mode/clip-guard/preamp controls. |
| **67** | Interactive Equalizer controls | `e11f744` | Added `e`/`x`/`,`/`.`/`<`/`>` TUI 10-band equalizer controls and preset cycling. |
| **68** | Mouse click-to-seek & scroll | `07608b2` | Added optional `[tui].mouse_enabled` click selection, click-to-seek bar, and wheel scrolling. |

### Stage 9 — Playlists and CUE Sheets (Milestone 9)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **69–70** | Playlists schema & queue ordering | `b2c28e1`, `bed7411` | Added SQLite Schema v5 `playlists`/`playlist_tracks` tables and `src/library/playlists.rs` queue round-trip APIs. |
| **71** | Interactive TUI Playlists view | `1cec808` | Connected TUI `NavSection::Playlists` creation, loading, deletion, and queue loading. |
| **72** | M3U/M3U8 parser & serializer | `2f3681c` | Added UTF-8 `#EXTM3U` / `#EXTINF` parser, serializer, and non-fatal warning diagnostics in `src/library/m3u.rs`. |
| **73** | `termwave playlist` CLI | `b656d04` | Added `list`, `create`, `rename`, `delete`, `import`, and `export` playlist subcommands. |
| **74** | CUE sheet metadata parser | `050e043` | Added bounded UTF-8 BOM CUE parser (`mm:ss:ff` 75 fps) in `src/metadata/cue.rs`. |
| **75** | CUE playback & span seeking | `8ee1010` | Wired `PlaybackSpan` virtual track start/end offsets into `play_spanned_playlist_with_controller` and gapless worker. |
| **76** | CUE library indexing | `538c98d` | Added SQLite Schema v6 `source_file` + `start_ms` + `end_ms` virtual track columns and CUE scanning/indexing. |

### Stage 10 — Multi-Codec Audio Engine (Milestone 10)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **77** | Container validation overhaul | `2259bbb` | Generalized `AudioFormat` and magic/header validation in `src/audio/validation.rs`. |
| **78** | Multi-codec decoder interface | `9053463` | Generalized `AudioDecoder` beyond FLAC with codec classification and channel layout detection. |
| **79** | Artwork pre-scan bounds | `569ac63` | Enforced container pre-scan size limits across `fLaC`, `ID3v2` `APIC`, ISO BMFF `covr`, and `OggS`. |
| **80–85** | WAV, AIFF, MP3, OGG, ALAC, AAC | `9a986cc`, `2ddd9c2`, `944966b`, `81604d6`, `52b4c72`, `0ab37cb` | Enabled and verified lossless WAV/AIFF/ALAC (exact bit depths) and lossy MP3/OGG/AAC-LC playback & seeking. |
| **86** | HTTP streaming & suite verification | `8bef7af`, `92ef2bf` | Enabled multi-codec MIME probing over HTTP/Range streams and full multi-codec scan/queue/playback integration tests. |

### Stage 11 — Hardware Exclusive Output, Resampling & Media Controls (Milestone 11)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **87** | Output backend trait boundary | `9715a69` | Abstracted `AudioOutputBackend` behind `src/audio/output/mod.rs` and `cpal_backend.rs`. |
| **88** | Windows WASAPI exclusive backend | `3451b52` | Added safe event-driven `AUDCLNT_SHAREMODE_EXCLUSIVE` backend (`wasapi = "0.28"`) with shared fallback. |
| **89** | Linux ALSA/PipeWire exclusive | `fb62da6` | Added ALSA `hw:X,Y` probing (`/proc/asound`) and PipeWire `pw-metadata` rate matching in `alsa_exclusive.rs`. |
| **90** | Verified bit-perfect telemetry | `a6facb5` | Added `OutputDeviceInfo::bit_perfect_verified` tracking unmixed, unresampled, neutral-DSP hardware output. |
| **91** | Opt-in Rubato resampler | `0e6c00b` | Integrated `rubato = "5.1"` polyphase `AudioResampler` (`Off`/`Fast`/`Medium`/`High`/`Audiophile`). |
| **92** | Device hotplug & auto-reconnect | `ee90c1d` | Added `DeviceLost` pause-in-place state preservation and bounded reconnect fallback recovery. |
| **93–94** | Linux MPRIS2 & Windows SMTC | `d623ca3`, `8063b4e` | Added session D-Bus MPRIS2 (`zbus`) and Windows SMTC (`windows`) media controls isolated from audio threads. |

### Stage 12 — Integration, Docs, CI/CD & Release (Milestone 12)

| Phase | Title | Commit | Key Deliverables & Features |
|---|---|---|---|
| **96** | Config schema v3 upgrade | `38b0970` | Bumped `CURRENT_CONFIG_VERSION = 3`, added `library.playlist_dir`, and deterministic v1/v2 -> v3 migrations. |
| **97** | Hot-path optimizations | `154693a` | Optimized FFT `norm_sqr()`, added SQLite Migration v7 covering indexes & cached prepared statements (`docs/PERFORMANCE.md`). |
| **98** | Exclusive, hotplug & terminal fixes | `49e9825` | Added WASAPI 5.1/7.1 channel masks, sleep/wake `DeviceLost` HRESULTs, ConPTY mouse cleanup, Ghostty/`tmux` artwork guards. |
| **99** | Parser & decoder security hardening | `5d3bac7` | Fixed consecutive `..` lexical path normalization bug, hardened M3U/CUE traversal/NUL guards, expanded malformed codec/artwork/redaction tests. |
| **100** | v1.1–v1.4 integration tests | `b8ebc9d` | Added `tests/cli_pipeline.rs` (`info`/`scan`/`playlist`/`config`/`diagnostics`) and expanded `tests/playback_pipeline.rs` (`NoOutputDevice`-safe). |
| **101** | Documentation & guide overhaul | `41db2be` | Updated `README.md`, `CONTRIBUTING.md`, `DEVELOPMENT.md`, `docs/ARCHITECTURE.md`, `docs/EXCLUSIVE_OUTPUT.md`, `docs/CONFIGURATION.md`, `docs/PLATFORM_DEPENDENCIES.md`. |
| **102** | CI/CD & ARM64 release workflows | `ff6bd4e` | Added `aarch64-unknown-linux-gnu` build/release packaging, automated SPDX metadata check, and `cargo package --locked` gate. |
| **103** | `v2.0.0` release preparation | `chore: prepare v2.0.0 release` (`v2.0.0`) | Bumped `Cargo.toml`/`Cargo.lock` to `2.0.0`, updated `docs/LICENSES.md` (382 crates), `SECURITY.md`, and `CHANGELOG.md`, verified release archive + SHA-256, and tagged `v2.0.0`. |

---

## 3. Feature Inventory by Subsystem

### Audio Engine (`src/audio/`)
- **Audio Source Abstraction (`source.rs`)**: `AudioSource` trait decoupling decoding and playback from filesystem paths (`LocalFileSource`, `HttpStreamSource`, `NetworkFileSource`, `MemoryAudioSource`, `NonSeekableSource`).
- **Streaming Buffer (`buffer.rs`) & HTTP (`http/`)**: Bounded ring buffer (`StreamBuffer` / `BufferedStreamSource`) with `reqwest` (`rustls`), HTTP `Range` seeking (`probe_range_support`), and exponential backoff `RecoveryPolicy`.
- **Multi-Codec Decoding (`decoder.rs`) & Validation (`validation.rs`)**: Lossless FLAC/WAV/AIFF/ALAC and lossy MP3/OGG Vorbis/AAC-LC via Symphonia; explicit `SeekCapabilities`.
- **Output Backends (`output/`)**: `AudioOutputBackend` trait covering `cpal_backend.rs` shared mixing, `wasapi_exclusive.rs` (`StreamMode::EventsExclusive`), and `alsa_exclusive.rs` (ALSA `hw:X,Y` / PipeWire rate lock / JACK) with `bit_perfect_verified` reporting.
- **DSP Pipeline (`channel_source.rs`, `replay_gain.rs`, `equalizer.rs`, `resampler.rs`, `visualizer.rs`, `volume.rs`)**: ReplayGain, 10-band RBJ equalizer, opt-in pre-allocated `rubato` `AudioResampler`, anti-clipping clamping, and lock-free `AudioSampleTap` + FFT `SpectrumAnalyzer`.
- **Playback Control (`playback.rs`, `worker.rs`, `preload.rs`, `seek.rs`, `queue.rs`)**: `PlaybackController` state machine, gapless transitions, `PlaybackSpan` CUE seeking, and hotplug `auto_reconnect` recovery.

### Metadata, Artwork & CUE (`src/metadata/`)
- **Tag Extraction (`mod.rs`)**: Lofty multi-codec metadata and ReplayGain tag parsing with missing-tag fallbacks.
- **Embedded Artwork (`artwork.rs`)**: Container pre-scan size guards (`fLaC`, `ID3v2`, `covr`, `OggS`), dimension parsing, and terminal layout preparation.
- **CUE Sheets (`cue.rs`)**: Bounded BOM/CUE parser (`75` fps `mm:ss:ff`), monotonic `INDEX` validation, and traversal/NUL guards.

### Persistent Music Library & Playlists (`src/library/`)
- **SQLite Database (`db.rs`) & Indexer (`indexer.rs`)**: Bundled SQLite Schema v7 with WAL, FTS5 `tracks_fts`, covering indexes, CUE virtual spans, move/rename reconciliation, and orphan cleanup.
- **Playlists (`playlists.rs`, `m3u.rs`)**: Saved playlists repository + `.m3u`/`.m3u8` parser/serializer with relative path traversal warnings.
- **Scanner, Search, Favorites & History (`scanner.rs`, `search.rs`, `favorites.rs`, `history.rs`, `network.rs`)**: Walkdir multi-codec/CUE scanning, FTS5 partial search, persistent favorites, write-throttled history batching, and WebDAV/SMB network roots.

### Terminal UI (`src/tui/`), CLI (`src/cli.rs`) & OS Media Controls (`src/media_controls/`)
- **CLI (`cli.rs`)**: `play`, `info`, `scan`, `playlist`, `tui`, `devices`, `diagnostics`, `config`.
- **TUI (`tui/`)**: Ratatui + Crossterm dashboard, mouse click-to-seek/scroll (`[tui].mouse_enabled`), ReplayGain/EQ/rescan controls, Ghostty/Kitty/iTerm2 artwork (`tmux`/`screen` guarded), and panic/ConPTY-safe terminal restoration.
- **OS Media Controls (`media_controls/`)**: Isolated D-Bus MPRIS2 (`zbus`) and Windows SMTC (`windows`) bridges.

---

## 4. Core Dependencies (`Cargo.toml`)

| Crate | Version | Role |
|---|---|---|
| `anyhow` | `1.0` | Application/CLI error propagation |
| `clap` | `4.6` (`derive`) | CLI argument parsing |
| `crossterm` | `0.28` | Cross-platform terminal input, mouse & raw mode |
| `ctrlc` | `3.5` | Process Ctrl+C signal handling |
| `lofty` | `0.24.0` | Audio tag and embedded artwork parsing |
| `ratatui` | `0.29` | Terminal UI layout and widgets |
| `reqwest` | `0.13` (`blocking`) | HTTP and HTTPS audio stream retrieval |
| `rodio` | `0.23` (`playback`, `symphonia-flac`) | Audio playback output abstraction |
| `rubato` | `5.1` | Opt-in polyphase software resampler |
| `rusqlite` | `0.34` (`bundled`) | Embedded SQLite database |
| `serde` | `1.0` (`derive`) | Structured serialization |
| `symphonia` | `0.5` | Multi-codec decoding (`flac`, `wav`, `pcm`, `aiff`, `mp3`, `ogg`, `vorbis`, `isomp4`, `alac`, `aac`) |
| `thiserror` | `2.0` | Structured subsystem error enums |
| `toml` | `0.8` | Versioned `config.toml` parsing & serialization |
| `tracing` / `tracing-subscriber` | `0.1` / `0.3` | Structured logging & diagnostic capture |
| `walkdir` | `2.5` | Cross-platform recursive directory traversal |
| `wasapi` / `windows` (Win) | `0.28` / `0.62` | WASAPI exclusive output & SMTC media controls |
| `zbus` (Linux) | `5.19` | D-Bus MPRIS2 media controls |

---

## 5. Remaining Roadmap Status

- **Stages 1–12 (Phases 01–103)**: Complete (**Milestone 12 — Termwave `v2.0.0`**).

---

## 6. Build & Verification Commands

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo build --locked --release
```
