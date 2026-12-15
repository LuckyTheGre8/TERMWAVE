# Security Policy & Audit Summary

## Supported Versions

| Version | Supported |
|---|---|
| `2.0.x` | Yes |
| `1.0.x` | Security fixes only |

## Security Controls in Termwave v2.0.0

Termwave enforces defense-in-depth controls across demuxers, playlist/CUE parsers, network transports, OS backend boundaries, and logging:

- **Memory Safety (`#![forbid(unsafe_code)]`):** Both [src/lib.rs](src/lib.rs) and [src/main.rs](src/main.rs) enforce `#![forbid(unsafe_code)]`. No `unsafe` Rust code exists anywhere in the crate—including platform backends ([src/audio/output/wasapi_exclusive.rs](src/audio/output/wasapi_exclusive.rs), [src/audio/output/alsa_exclusive.rs](src/audio/output/alsa_exclusive.rs)) and OS media-control integrations ([src/media_controls/mpris.rs](src/media_controls/mpris.rs), [src/media_controls/smtc.rs](src/media_controls/smtc.rs)).
- **Demuxer & Container Validation:**
  - [src/audio/validation.rs](src/audio/validation.rs) verifies local file existence, permissions, non-empty payloads, extensions, and container signatures (`FLAC`, `WAV`, `AIFF`, `MP3`, `OGG`, `MP4/M4A`) before decoding.
  - [src/audio/decoder.rs](src/audio/decoder.rs) wraps Symphonia multi-codec demuxing/decoding (`flac`, `wav`, `pcm`, `aiff`, `mp3`, `ogg`, `vorbis`, `isomp4`, `alac`, `aac`) with explicit malformed/truncated header handling, sample-rate/channel validation, and `NaN`/`Inf` PCM guards without panicking.
- **Bounded Artwork Extraction:** [src/metadata/artwork.rs](src/metadata/artwork.rs) pre-scans embedded picture headers across `fLaC` (`PICTURE` and `VORBIS_COMMENT`), `ID3v2` (`APIC`/`PIC`), ISO BMFF (`covr`), and `OggS` page lacing against `ArtworkExtractOptions::max_bytes` (8 MiB default) before allocating buffers.
- **Playlist (`.m3u`/`.m3u8`) & CUE (`.cue`) Parser Hardening:**
  - [src/library/m3u.rs](src/library/m3u.rs) caps file size (`MAX_M3U_FILE_BYTES = 4 MiB`) and line count (`MAX_M3U_LINES = 50_000`), rejects NUL bytes (`\0`), normalizes path segments cleanly using a component stack, and rejects relative `../` or root-relative traversal entries escaping `base_dir` via `M3uWarning::PathTraversal`.
  - [src/metadata/cue.rs](src/metadata/cue.rs) caps file size (`MAX_CUE_FILE_BYTES = 1 MiB`) and line count (`MAX_CUE_LINES = 10_000`), enforces monotonic `INDEX` timestamps, and rejects NUL bytes or relative `FILE` path traversals escaping the CUE base directory.
- **Untrusted URL & Network Hardening:**
  - [src/audio/http/](src/audio/http/mod.rs) validates HTTP/HTTPS URLs (`validate_http_url`), enforces `rustls` TLS (`reqwest`), caps redirects (`DEFAULT_HTTP_MAX_REDIRECTS = 10`), applies connection/read timeouts (`10s` defaults), verifies `Content-Range` offsets on seek requests, and uses bounded retry policies (`RecoveryPolicy`).
  - [src/audio/buffer.rs](src/audio/buffer.rs) stores progressive stream payloads inside a fixed-capacity ring buffer (`StreamBuffer`).
  - [src/audio/network.rs](src/audio/network.rs) parses WebDAV `PROPFIND` XML defensively without executing remote payloads and isolates network failures from offline local libraries and playback.
- **Isolated OS Audio & Media Control Boundaries:**
  - [src/audio/output/wasapi_exclusive.rs](src/audio/output/wasapi_exclusive.rs) and [src/audio/output/alsa_exclusive.rs](src/audio/output/alsa_exclusive.rs) isolate platform hardware probing (`wasapi` COM wrappers / `/proc/asound` & `pw-metadata`) behind `AudioOutputBackend` and degrade safely to shared output on permission, busy-device, or suspend errors.
  - [src/media_controls/mpris.rs](src/media_controls/mpris.rs) and [src/media_controls/smtc.rs](src/media_controls/smtc.rs) isolate OS bus/session failures so headless or offline playback cannot hang or crash.
- **Credential & Path Redaction:** [src/logging.rs](src/logging.rs) scrubs URL credentials (`user:pass@`), `Authorization: Bearer`/`Basic` headers, query/key-value tokens, and OS home-directory usernames via `sanitize_url_for_log`, `sanitize_path_for_log`, and `redact_sensitive_text` before writing logs or `termwave diagnostics` reports.
- **Atomic Configuration & Recovery:** [src/config.rs](src/config.rs) writes `config.toml` (`version = 3`) atomically through temporary files and isolates malformed user files to `.invalid.bak`.

## Reporting a Vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities. Report suspected issues privately to the maintainers with reproduction steps and a redacted diagnostic report (`termwave diagnostics --output report.txt`), and avoid sharing personal credentials or private media URLs.
