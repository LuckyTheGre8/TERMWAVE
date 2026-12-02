# Security Policy & Audit Summary

## Supported Versions

| Version | Supported |
|---|---|
| `1.0.x` | Yes |

## Security Controls in Termwave v1.0.0

Termwave enforces the following safeguards across all subsystems:

- **Memory Safety:** Both [src/lib.rs](src/lib.rs) and [src/main.rs](src/main.rs) enforce `#![forbid(unsafe_code)]`, ensuring zero `unsafe` Rust blocks exist anywhere in Termwave's codebase.
- **File & Format Validation:** [src/audio/validation.rs](src/audio/validation.rs) validates local file existence, permissions, non-empty payloads, extensions, and leading `"fLaC"` container signatures before decoding. Malformed headers, truncated packets, unsupported bit depths/rates, and non-finite (`NaN` / `Inf`) decoded samples are trapped without panicking.
- **Bounded Artwork & Metadata Allocation:** [src/metadata/artwork.rs](src/metadata/artwork.rs) pre-scans embedded FLAC `PICTURE` block sizes against `DEFAULT_MAX_ARTWORK_BYTES` (8 MiB) before payload allocation and safely handles malformed metadata tags via `extract_metadata_or_default`.
- **Untrusted URL & Network Hardening:**
  - [src/audio/http.rs](src/audio/http.rs) validates HTTP/HTTPS URLs (`validate_http_url`), enforces `rustls` TLS (`reqwest`), limits redirects (`DEFAULT_HTTP_MAX_REDIRECTS = 10`), applies connection/read timeouts (`DEFAULT_HTTP_CONNECT_TIMEOUT = 10s`, `DEFAULT_HTTP_READ_TIMEOUT = 10s`), verifies `Content-Range` offsets on seek requests, and uses bounded retry policies (`DEFAULT_HTTP_MAX_RETRIES = 3`).
  - [src/audio/buffer.rs](src/audio/buffer.rs) stores progressive stream payloads inside a fixed-capacity ring buffer (`StreamBuffer`) rather than unbounded memory buffers.
  - [src/audio/network.rs](src/audio/network.rs) parses WebDAV `PROPFIND` responses defensively without executing remote content and preserves local offline libraries if network hosts fail.
- **Credential & Path Redaction:** [src/logging.rs](src/logging.rs) scrubs URL userinfo (`user:pass@`), `Authorization` / token query parameters, bearer tokens, and OS home-directory usernames via `sanitize_url_for_log`, `sanitize_path_for_log`, and `redact_sensitive_text` before writing logs or `termwave diagnostics` reports.
- **Atomic Configuration & Recovery:** [src/config.rs](src/config.rs) writes `config.toml` atomically through temporary files and isolates malformed user files to `.invalid.bak` instead of crashing or silently losing settings.

## Reporting a Vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities. Report suspected issues privately to the maintainers with reproduction steps and a redacted `termwave diagnostics` report (`termwave diagnostics --output report.txt`), and avoid sharing personal credentials or private media URLs.
