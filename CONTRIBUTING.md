# Contributing to Termwave

Thank you for contributing to Termwave! Please keep the project's core principles—**local-first**, **lossless-first**, **modular**, and **terminal-native**—in mind across every change.

## Development Environment

- **Rust:** `1.87+` (Edition 2024)
- **Windows:** MSVC Build Tools + Windows SDK (WASAPI included in OS)
- **Linux:** C compiler + `pkg-config` + ALSA dev headers (`libasound2-dev` / `alsa-lib-devel`)

Check [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) for OS-specific notes.

## Architectural Rules

1. **Preserve Module Boundaries:**
   - Keep `cli` free of audio decoding, device management, and database SQL.
   - Keep decoders decoupled from local filesystem paths using the `AudioSource` trait (`src/audio/source.rs`).
   - Do not assume all audio sources are seekable; check `SourceCapabilities`.
2. **Real-Time Audio Thread Safety:**
   - Never perform disk I/O, network requests, blocking mutex locks, or unnecessary steady-state heap allocations inside `ChannelAudioSource::next()` or CPAL error callbacks.
3. **Offline-First:**
   - Local FLAC playback, tag extraction, SQLite indexing, and TUI navigation must remain 100% functional without network connectivity.
4. **Honest Signal Reporting & Neutral DSP Defaults:**
   - Distinguish source audio metadata (`AudioStreamInfo`) from actual OS output device parameters (`OutputDeviceInfo`).
   - ReplayGain and EQ remain disabled/neutral by default; never claim verified bit-perfect output when routing through shared OS mixers.
5. **Logging Privacy:**
   - Never log credentials, `Authorization` headers, query tokens, or raw OS home-directory usernames. Use `sanitize_url_for_log`, `sanitize_path_for_log`, and `redact_sensitive_text` (`src/logging.rs`).

## Local Verification Checklist

Before committing any change, ensure all checks pass with zero warnings:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo doc --no-deps
cargo build --release
```

Note on parallel audio-hardware tests: if running on Windows alongside active audio device changes, `cargo test --test playback_pipeline -- --test-threads=1` eliminates hardware contention between parallel WASAPI streams.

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
