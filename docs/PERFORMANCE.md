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

## 4. `v1.1–v2.0` Multi-Codec, Resampler & SQLite Playlist/CUE Tuning (Phase 97)
- **Single-Sqrt FFT Band Reduction (`src/audio/visualizer.rs`)**:
  - Replaced per-bin `Complex32::norm()` (`hypot`/`sqrt`) inside `SpectrumAnalyzer::analyze_fields` with squared-magnitude comparisons (`Complex32::norm_sqr()`) across all FFT bins inside each band, deferring `sqrt()` to once per band (zero steady-state allocations).
- **Pre-Allocated `rubato` Polyphase Scratch Buffers (`src/audio/resampler.rs`)**:
  - Verified zero buffer reallocations across steady-state `Fast`, `High`, and `Audiophile` (`44.1 -> 96 kHz` sweep) loops using fixed-capacity `input_scratch` / `output_scratch` + zero-copy `InterleavedSlice` adapters (measured `--release` test runtime: `< 10 ms` total across all 3 quality modes).
- **Covering SQLite Indexes, Memory Temp Store & Cached Prepared Statements (`src/library/db.rs`)**:
  - Added schema v7 covering indexes `idx_tracks_source_file_span(source_file_path, track_start_ms, track_end_ms)` and `idx_playlist_tracks_playlist_track(playlist_id, position, track_id)`, verified via `EXPLAIN QUERY PLAN` with zero `USE TEMP B-TREE FOR ORDER BY`.
  - Enabled `PRAGMA temp_store = MEMORY`, `PRAGMA cache_size = -16384` (16 MB), and WAL `PRAGMA synchronous = NORMAL`, alongside `prepare_cached` + `get_playlist_tracks_window` viewport pagination (`500` CUE/playlist setup + 50-row playlist viewport & 500-row CUE span query measured at `48.60 ms` setup and `488.3 µs` query in `--release`).
