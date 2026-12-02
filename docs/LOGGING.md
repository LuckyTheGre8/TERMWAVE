# Structured Logging & Diagnostics Guide

Termwave integrates `tracing` and `tracing-subscriber` (`src/logging.rs`) to capture structured operational telemetry without interfering with interactive TUI rendering or leaking credentials.

## 1. Configuring Log Levels
Filter precedence (highest to lowest):
1. CLI override: `termwave --log-level <LEVEL>` (`error`, `warn`, `info`, `debug`, `trace`)
2. Environment override: `TERMWAVE_LOG=<filter>` (or standard `RUST_LOG=<filter>`)
3. Persistent TOML setting in `config.toml`:
   ```toml
   [logging]
   level = "warn"
   # log_file = "/path/to/termwave.log"
   include_targets = true
   ```
- In TUI mode (`termwave tui`), terminal `stderr` logging is suppressed automatically so raw-mode/alternate-screen rendering stays clean; events remain captured in memory for diagnostic reports and written to `--log-file` / `[logging].log_file` if configured.

## 2. Instrumented Subsystems
- **Audio Initialization (`src/audio/output.rs`)**: Logs backend/device selection, active output sample rate/channels/format/mode, exclusive-to-shared fallback warnings, initialization errors, and asynchronous CPAL stream disconnects.
- **Decoding Failures (`src/audio/decoder.rs`, `src/audio/playback.rs`)**: Logs FLAC container probe failures, unsupported stream configurations, corrupted packets/non-finite samples, truncated streams, and worker seek/decode errors.
- **Network & Library Failures (`src/audio/http.rs`, `src/audio/network.rs`, `src/library/network.rs`)**: Logs transient retry/backoff attempts, timeouts, range seek failures, WebDAV/SMB unavailability, and unreachable network library roots while preserving local offline playback.

## 3. Sensitive Information Redaction
All log lines, URLs, error strings, and diagnostic reports pass through `redact_sensitive_text`, `sanitize_url_for_log`, and `sanitize_path_for_log`:
- Strips `user:password@` authority credentials, `?query` secrets, and `#fragment` data from URLs.
- Masks `Authorization: Basic/Bearer ...` headers and `password=`, `secret=`, `token=`, `api_key=` parameters.
- Replaces user-identifying home directory segments (`C:\Users\<name>`, `/home/<name>`, `/Users/<name>`) with `<USER_HOME>`.

## 4. Generating Diagnostic Reports
Run:
```bash
termwave diagnostics
# or save directly to a file:
termwave diagnostics --output termwave-diagnostics.txt
```
The report includes platform architecture, sanitized configuration summary, compiled audio backends, enumerated output devices & capabilities, and recent sanitized in-memory log events.
