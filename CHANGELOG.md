# Changelog

All notable changes to **Termwave** are documented in this file.

## [1.0.0] - 2026-12-02 — First Stable Release (Milestone 7)

First stable cross-platform release (**Windows** & **Linux**), completing all 57 roadmap phases across seven engineering stages.

### Highlights

- **Local Lossless FLAC Playback (`Stage 1 & 2`)**
  - Pre-decode validation for missing files, empty inputs, permissions, and `"fLaC"` magic bytes.
  - Lossless 16-bit and 24-bit PCM FLAC decoding across 44.1 kHz, 48 kHz, 96 kHz, and 192 kHz (mono, stereo, and surround layouts).
  - Centralized state machine (`Stopped`, `Loading`, `Playing`, `Paused`, `Buffering`, `Seeking`, `Ended`, `Error`), seekable progress tracking, volume control with unity clipping prevention, queue & history navigation, and real-time gapless track preloading & transition stitching.
- **Metadata & Persistent SQLite Library (`Stage 3`)**
  - Resilient `lofty` tag extraction with fallback defaults and memory-bounded embedded album artwork extraction (PNG, JPEG, GIF, WebP, BMP, TIFF; 8 MiB pre-scan cap).
  - Non-blocking background directory scanning (`walkdir`) with SQLite WAL persistence (`rusqlite` bundled), FTS5 full-text partial search, move/rename reconciliation, favorites, and debounced playback history.
- **Interactive Terminal User Interface (`Stage 4`)**
  - Keyboard-driven Ratatui + Crossterm dashboard with panic-safe terminal restoration (`termwave tui`), responsive layouts across wide/medium/compact terminals, Library/Artists/Albums/Queue/Favorites/Recently Played/Search/Settings sections, interactive queue management, inline album artwork (Kitty & iTerm2 OSC 1337 protocols with textual fallback), and live theme switching.
- **Hi-Fi Audio & Output Pipeline (`Stage 5`)**
  - Transparent source-vs-output format and statistics reporting (codec, bit depth, sample rate, channel layout, bitrate, resampling detection).
  - Optional ReplayGain (`Off`, `Track`, `Album`, preamp, anti-clipping) and 10-band ISO RBJ biquad equalizer (neutral/disabled by default to preserve bit transparency).
  - Lock-free `AudioSampleTap` and zero-steady-state-allocation radix-2 FFT spectrum visualizer.
  - Audio output device enumeration (`termwave devices`), device selection, WASAPI/ALSA/PipeWire/JACK backend support, and exclusive rate-matching mode with shared fallback.
- **HTTP/HTTPS Streaming & Network Libraries (`Stage 6`)**
  - Source-agnostic `AudioSource` abstraction decoupling decoding from local filesrooms (`LocalFileSource`, `HttpStreamSource`, `NetworkFileSource`).
  - Progressive HTTP/HTTPS playback through bounded ring buffering (`StreamBuffer`), HTTP `Range` seeking with explicit capability reporting, bounded backoff retry/recovery on mid-stream disconnects, and live `Buffering` state signaling.
  - WebDAV (`webdav://` / `webdavs://`, `PROPFIND` + Basic Auth) and SMB/UNC/NAS mountpoint indexing without compromising local offline playback.
- **Reliability, Performance, Logging & Release Engineering (`Stage 7`)**
  - Zero `unsafe` code enforced via `#![forbid(unsafe_code)]`.
  - Chunk buffer recycling, viewport-windowed TUI rendering, and verified concurrent load stability.
  - Windows ConPTY/WASAPI and Linux ALSA/PipeWire/terminal compatibility hardening.
  - Structured `tracing` logging with automatic redaction (`sanitize_url_for_log`, `sanitize_path_for_log`, `redact_sensitive_text`) and `termwave diagnostics`.
  - Versioned TOML configuration (`CURRENT_CONFIG_VERSION = 2`) with atomic saves, v0/v1 schema migration, invalid-config `.invalid.bak` recovery, and `termwave config path|show|init|reset`.
  - Automated GitHub Actions CI/Release workflows for Linux (`x86_64-unknown-linux-gnu`) and Windows (`x86_64-pc-windows-msvc`).

### Notes for Users & Packagers

- **Build Toolchain:** Requires Rust **1.87+** (Edition 2024). Linux builds require `pkg-config` and ALSA development headers (`libasound2-dev` / `alsa-lib-devel` / `alsa-lib`).
- **Offline Operation:** Local FLAC playback, metadata parsing, library indexing, and TUI navigation operate 100% offline.
- **Licensing & Security:** Dual-licensed under `MIT OR Apache-2.0`; see [docs/LICENSES.md](docs/LICENSES.md) for the full 317-crate license audit and [SECURITY.md](SECURITY.md) for the v1.0.0 security summary.
