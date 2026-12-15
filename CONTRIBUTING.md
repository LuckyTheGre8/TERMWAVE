# Contributing to Termwave

Thank you for contributing to Termwave! Please keep the project's core principles—**local-first**, **lossless-first**, **modular**, and **terminal-native**—in mind across every change.

## Development Environment

- **Rust:** `1.87+` (Edition 2024)
- **Windows:** MSVC Build Tools + Windows SDK (built-in WASAPI shared/exclusive & SMTC support via pure-Rust `wasapi` / `windows` crates; no external DLLs)
- **Linux:** C compiler + `pkg-config` + ALSA dev headers (`libasound2-dev` / `alsa-lib-devel`), plus session D-Bus at runtime if MPRIS2 media controls are enabled

Check [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) for OS-specific notes.

## Architectural Rules

1. **Preserve `#![forbid(unsafe_code)]`:**
   - All core subsystems (`audio`, `metadata`, `library`, `config`, `logging`, `media_controls`, `tui`, `cli`) must remain 100% safe Rust without `unsafe` blocks.
2. **Preserve Module Boundaries:**
   - Keep `cli` and `tui` free of audio decoding, device enumeration internals, and raw SQLite queries.
   - Keep `AudioDecoder` decoupled from local filesystem paths using the `AudioSource` trait (`src/audio/source.rs`).
   - Do not assume all audio sources are seekable; always inspect `SourceCapabilities`.
3. **Real-Time Audio Thread Safety:**
   - Never perform disk I/O, network requests, blocking mutex locks, or unnecessary steady-state heap allocations inside `ChannelAudioSource::next()`, WASAPI event loops, `AudioResampler::process_staged_chunk()`, or CPAL error callbacks.
4. **Offline-First & Isolated OS Media Controls:**
   - Local playback (across FLAC, WAV, AIFF, ALAC, MP3, OGG, AAC, CUE virtual spans, M3U/SQLite playlists), metadata parsing, and library indexing must remain 100% functional without internet connectivity or running D-Bus/SMTC daemons.
5. **Honest Signal Reporting & Neutral DSP Defaults:**
   - Distinguish source audio metadata (`AudioStreamInfo`) from actual OS output device parameters (`OutputDeviceInfo`).
   - ReplayGain, 10-band EQ, and software resampling (`ResampleQuality::Off`) remain disabled/neutral by default; set `OutputDeviceInfo::bit_perfect_verified = true` only when exclusive non-mixed hardware output without resampling or modifying DSP is verified.
6. **Untrusted Input Bounds & Logging Privacy:**
   - Enforce pre-allocation limits on embedded artwork headers (`APIC`, `covr`, `PICTURE`, `OggS`) and parser line/traversal bounds across `.cue` and `.m3u`/`.m3u8` files.
   - Never log credentials, `Authorization` headers, query tokens, or raw OS home-directory usernames. Use `sanitize_url_for_log`, `sanitize_path_for_log`, and `redact_sensitive_text` (`src/logging.rs`).

## Local Verification Checklist

Before committing any change, ensure all checks pass with zero warnings:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo build --locked --release
```

Note on parallel audio-hardware tests: `--test-threads=1` eliminates hardware contention between parallel WASAPI/ALSA streams on active desktop sessions and keeps integration runs deterministic.

## Commit Conventions

Termwave follows Conventional Commits:
- `feat:` New functionality
- `fix:` Bug fixes
- `refactor:` Structural improvements without behavior regressions
- `perf:` Performance optimizations
- `test:` Unit or integration tests
- `docs:` Documentation updates
- `chore:` Maintenance, dependency updates, or releases
- `ci:` Continuous integration workflows

Keep commits focused, atomic, and free of untracked media files or secrets.
