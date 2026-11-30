# Termwave Performance & Resource Optimization Notes

Phase 51 (`perf: optimize audio processing`) audited hot execution paths across audio decoding/playback, FFT visualization, library scanning/indexing, metadata extraction, and TUI frame rendering.

## 1. Audio Processing & Playback Stability
- **Steady-State PCM Chunk Buffer Recycling (`src/audio/playback.rs`)**:
  - Previously, `spawn_decoder_worker` allocated a fresh `Vec<f32>` (`samples.to_vec()`) on every decoded FLAC packet while `ChannelAudioSource::next()` dropped exhausted chunk buffers on the audio callback thread.
  - A bounded non-blocking recycling channel (`PACKET_CHANNEL_CAPACITY * 2`) now returns cleared capacity-preserving `Vec<f32>` buffers from `ChannelAudioSource` back to `spawn_decoder_worker` (across initial playback, gapless track preloads, and seek pipelines), eliminating steady-state heap allocations on both threads.
- **Zero-Allocation FFT Spectrum Analysis (`src/audio/visualizer.rs`)**:
  - Removed the per-frame `self.sample_scratch.clone()` allocation inside `SpectrumAnalyzer::analyze_from_tap` by borrowing scratch, FFT, window, and output buffers cleanly via split field borrows.
  - Added a `(sample_rate, band_count)` cache (`cached_bin_bounds`) so logarithmic frequency-bin ranges are computed once per rate/band configuration instead of executing `2 * band_count` `powf` calls per frame.

## 2. Metadata, Scanning & Library Indexing
- **Zero-Allocation Extension Checks (`src/audio/validation.rs`, `src/library/scanner.rs`)**:
  - Replaced `to_ascii_lowercase()` string allocation in `detect_format_by_extension` with stack `eq_ignore_ascii_case("flac")`.
  - Moved discovered `PathBuf`s via `entry.into_path()` instead of cloning paths, and used `sort_unstable_by` in `scan_directories_internal`.
- **Buffered Metadata & Artwork Parsing (`src/metadata/mod.rs`, `src/metadata/artwork.rs`)**:
  - Wrapped `File` handles in `std::io::BufReader::with_capacity(16 * 1024, file)` for FLAC `PICTURE` header pre-scans and `lofty::Probe::new`, coalescing small header reads into buffered transfers.
- **Single-Pass Index Partitioning (`src/library/indexer.rs`)**:
  - Partitioned existing SQLite track rows directly into disjoint present vs. missing collections without cloning `TrackRecord` structs.

## 3. Terminal UI Rendering Overhead
- **Single `NowPlayingInfo` Construction per Frame (`src/tui/layout.rs`)**:
  - `render_dashboard` constructs `NowPlayingInfo` once per frame and passes `&NowPlayingInfo` across header, home panel, and playback bar renderers (eliminating redundant per-frame `String` formatting).
- **Viewport-Windowed List Rendering & `O(1)` Browser Counts (`src/tui/layout.rs`, `src/tui/browser.rs`)**:
  - Added `visible_list_window()` so `Library`, `Albums`, `Artists`, `Favorites`, `RecentlyPlayed`, `Queue`, and `Search` only construct `ListItem` widgets inside the visible terminal viewport rather than formatting thousands of offscreen rows on every redraw.
  - Cached `album_track_counts` and `artist_track_counts` during `LibraryBrowser::load_from_database()` so album/artist counts resolve in `O(1)` instead of `O(A * T)`.
