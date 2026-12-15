# Dependency License Audit (`v2.0.0`)

Termwave (`termwave 2.0.0`) is dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](../LICENSE-MIT), [LICENSE-APACHE](../LICENSE-APACHE)).

## Audit Scope

All **382 external crates** (383 total workspace-resolved nodes including `termwave`) resolved in `Cargo.lock` were inspected using `cargo metadata --format-version=1 --locked`:

- **Missing license declarations:** `0`
- **GPL / AGPL-only / proprietary crates:** `0`
- **Core unsafe Rust blocks:** `0` (`#![forbid(unsafe_code)]` across [src/lib.rs](../src/lib.rs) and [src/main.rs](../src/main.rs))

## License Breakdown

| SPDX Expression Category | Package Count | Representative Crates |
|---|---|---|
| `MIT OR Apache-2.0` (exact dual & `/` variants) | 235 | `anyhow`, `clap`, `ratatui`, `reqwest`, `rodio`, `rubato`, `serde`, `thiserror`, `tokio`, `toml`, `tracing`, `walkdir`, `zbus` (Linux) |
| `MIT` / `Apache-2.0` / `0BSD` / `CC0-1.0` / `BSL-1.0` / `Unlicense` / `CDLA-Permissive-2.0` | 83 | `crossterm`, `rusqlite`, `ctrlc`, `lofty`, `wasapi` (Windows), `windows` (Windows) |
| `Unicode-3.0` (pure & `(MIT OR Apache-2.0) AND Unicode-3.0`) | 19 | `icu_*` Unicode / IDNA tables |
| Permissive `ISC` / `BSD-*` / `LLVM-exception` duals & conjunctions | 18 | `rustls`, `rustls-webpki`, `aws-lc-rs`, `ring`, `hyper-rustls`, `untrusted`, `subtle` |
| `Zlib` (pure & `MIT OR Apache-2.0 OR Zlib`) | 13 | `flate2`, `realfft`, FFT & compression helpers |
| `MPL-2.0` (file-level weak copyleft) | 13 | `symphonia`, `symphonia-bundle-flac`, `symphonia-bundle-mp3`, `symphonia-codec-aac`, `symphonia-codec-alac`, `symphonia-codec-pcm`, `symphonia-codec-vorbis`, `symphonia-format-isomp4`, `symphonia-format-ogg`, `symphonia-format-riff`, `symphonia-core`, `symphonia-metadata`, `symphonia-utils-xiph` |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 1 | `r-efi` (consumed under permissive `MIT` / `Apache-2.0`) |

Total audited external dependencies: **382**.

## Compliance Notes

- **Symphonia (`MPL-2.0`):** Termwave uses unmodified upstream Symphonia `0.5.x` crates from crates.io solely via their public decoding APIs (`symphonia` features: `flac`, `wav`, `pcm`, `aiff`, `mp3`, `ogg`, `vorbis`, `isomp4`, `alac`, `aac`). Binary distributions remain compatible with dual `MIT OR Apache-2.0` licensing under MPL-2.0 Section 3.3, provided source availability and attribution for the unmodified MPL-2.0 crates are preserved.
- **Resampler & Media Controls (`rubato`, `wasapi`, `windows`, `zbus`):** `rubato` (`MIT`), `zbus` (`MIT`), `wasapi` (`MIT`), and `windows` (`MIT OR Apache-2.0`) add zero copyleft obligations or external OS libraries.
- **SQLite (`rusqlite`, `bundled`):** SQLite C amalgamation is dedicated to the Public Domain, compiled cleanly with zero external `.dll` / `.so` runtime dependency.
- **TLS (`reqwest` -> `rustls`):** Uses Rust-native TLS (`rustls` + `aws-lc-rs`) with no dependency on external OpenSSL system packages.
- **Automated Enforcement:** `.github/workflows/ci.yml` executes an automated SPDX license verification pass via `cargo metadata --format-version=1 --locked` on every push and pull request.
