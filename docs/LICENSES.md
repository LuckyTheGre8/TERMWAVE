# Dependency License Audit (`v1.0.0`)

Termwave (`termwave 1.0.0`) is dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](../LICENSE-MIT), [LICENSE-APACHE](../LICENSE-APACHE)).

## Audit Scope

All **382 external crates** resolved in `Cargo.lock` were inspected using `cargo metadata --format-version=1 --locked`:

- **Missing license declarations:** `0`
- **GPL / AGPL-only / proprietary crates:** `0`

## License Breakdown

| SPDX Expression Category | Package Count | Representative Crates |
|---|---|---|
| `MIT OR Apache-2.0` (dual, incl. `0BSD`/`CC0-1.0`/`MIT-0` duals) | 238 | `anyhow`, `clap`, `ratatui`, `reqwest`, `rodio`, `rubato`, `serde`, `thiserror`, `tokio`, `toml`, `tracing`, `walkdir`, `zbus` (Linux) |
| `MIT` / `Apache-2.0` / `Unlicense` / `CDLA-Permissive-2.0` | 79 | `crossterm`, `rusqlite`, `ctrlc`, `lofty`, `wasapi` (Windows) |
| `Unicode-3.0` / dual | 19 | `icu_*` Unicode / IDNA tables |
| Permissive `ISC` / `BSD-*` / `BSL-1.0` / LLVM-exception duals | 19 | `rustls`, `rustls-webpki`, `aws-lc-rs`, `ring`, `hyper-rustls`, `untrusted` |
| `Zlib` / dual | 13 | `flate2`, `realfft` / compression & DSP helpers |
| `MPL-2.0` (file-level weak copyleft) | 13 | `symphonia`, `symphonia-bundle-flac`, `symphonia-bundle-mp3`, `symphonia-codec-aac`, `symphonia-codec-alac`, `symphonia-codec-pcm`, `symphonia-codec-vorbis`, `symphonia-format-isomp4`, `symphonia-format-ogg`, `symphonia-format-riff`, `symphonia-core`, `symphonia-metadata`, `symphonia-utils-xiph` |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 1 | `r-efi` (used under permissive `MIT` / `Apache-2.0`) |

## Compliance Notes

- **Symphonia (`MPL-2.0`):** Termwave uses unmodified upstream Symphonia `0.5.5` crates from crates.io solely via their public decoding APIs. Binary distributions remain compatible with dual `MIT OR Apache-2.0` licensing under MPL-2.0 Section 3.3, provided source availability/attribution for the unmodified MPL-2.0 crates is preserved.
- **SQLite (`rusqlite`, `bundled`):** SQLite C amalgamation is dedicated to the Public Domain, compiled cleanly with zero external `.dll` / `.so` runtime dependency.
- **TLS (`reqwest` -> `rustls`):** Uses pure/Rust-native TLS (`rustls` + `aws-lc-rs`) with no dependency on external OpenSSL system packages.
