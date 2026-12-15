# Termwave

Termwave is a lightweight, cross-platform, lossless-first terminal Hi-Fi music player written in Rust (`edition = "2024"`, MSRV `1.87+`).

It combines keyboard- and mouse-driven terminal ergonomics with a modular, offline-first audio engine supporting multi-codec lossless and lossy audio (**FLAC**, **WAV**, **AIFF**, **ALAC**, **MP3**, **OGG Vorbis**, **AAC-LC**), CUE sheets, `.m3u`/`.m3u8` and SQLite playlists, DSP processing (ReplayGain, 10-band equalizer, opt-in polyphase software resampler, FFT spectrum visualizer), Windows WASAPI exclusive & Linux ALSA `hw:` / PipeWire rate-locked output, Linux MPRIS2 & Windows SMTC media controls, HTTP/HTTPS & WebDAV/SMB streaming, structured `tracing` diagnostics, and versioned TOML configuration (`config_version = 3`).

---

## Core Philosophy

- **Local-first:** Local playback, metadata/CUE parsing, playlists, and library browsing operate completely offline without external services.
- **Lossless-first:** Honest source-vs-output property reporting, neutral DSP defaults (ReplayGain/EQ/resampling off by default), and verified bit-perfect hardware telemetry (`bit_perfect_verified`) take priority.
- **Modular & Safe:** Sources, decoding, DSP, output backends, playback control, metadata, library persistence, OS media controls, logging, and TUI stay strictly decoupled under `#![forbid(unsafe_code)]`.
- **Cross-platform:** Targets Linux (`x86_64`, `aarch64`) and Windows (`x86_64`).

---

## Installation

### Prerequisites

- **Rust Toolchain:** `rustc` **1.87+** (Edition 2024) and `cargo`
- **Windows:**
  - Visual Studio C++ Build Tools (MSVC) or GNU toolchain + Windows SDK (audio uses built-in **WASAPI** shared & exclusive modes, plus OS SMTC media controls; SQLite and `rustls` TLS compile cleanly with no external `.dll` files)
- **Linux:**
  - Standard C toolchain (`gcc` / `clang`), `pkg-config`, and ALSA development headers:
    - Debian / Ubuntu: `sudo apt-get install -y pkg-config libasound2-dev`
    - Fedora / RHEL: `sudo dnf install -y pkg-config alsa-lib-devel`
    - Arch Linux: `sudo pacman -S pkg-config alsa-lib`
  - PipeWire desktops work via `pipewire-alsa` (`PipeWire (via ALSA)`) and dynamic `pw-metadata` rate matching, with optional JACK (`OutputBackend::Jack`) and session D-Bus MPRIS2 media controls (`zbus`).

See [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) for full platform details.

### Build from Source

```sh
git clone https://github.com/LuckyTheGre8/TERMWAVE.git
cd TERMWAVE
cargo build --release
```

The optimized binary is produced at `target/release/termwave` (or `target\release\termwave.exe` on Windows). To install directly into Cargo's bin directory (`~/.cargo/bin`):

```sh
cargo install --path .
```

---

## Quick Usage

```sh
# Play local audio files (FLAC, WAV, AIFF, M4A/ALAC/AAC, MP3, OGG)
termwave play track1.flac track2.wav album/03.mp3

# Override persisted volume/mute or choose a specific audio device
termwave play --volume 80 --device "Speakers" album/*.flac

# Inspect container tags, duration, source sample rate/bit depth, and artwork (text or JSON)
termwave info album/01_track.flac
termwave info --json album/01_track.m4a

# Index local music directories & CUE sheets into SQLite (optionally verify magic headers)
termwave scan --verify-headers ~/Music

# Manage saved SQLite playlists and import/export M3U/M3U8 playlists
termwave playlist create "Late Night Jazz"
termwave playlist import --name "Mix" session.m3u8
termwave playlist list
termwave playlist export "Mix" exported.m3u8 --relative

# Stream remote audio over HTTP/HTTPS or WebDAV / SMB shares
termwave play https://example.com/audio/reference.flac
termwave play webdav://nas.local/music/song.flac

# Launch the interactive Terminal User Interface
termwave tui

# Inspect available OS audio backends, output devices, and capabilities
termwave devices

# Manage configuration (v3 schema) and generate sanitized diagnostic reports
termwave config path
termwave config init
termwave config show
termwave --log-level debug diagnostics --output termwave-diagnostics.txt
```

Global flags:
- `--log-level <error|warn|info|debug|trace>` (also configurable via `TERMWAVE_LOG`, `RUST_LOG`, or `[logging].level` in `config.toml`)
- `--log-file <PATH>` to append sanitized structured logs to disk

---

## Supported Formats & Codecs

| Format / Container | Decoder Engine | Notes |
|---|---|---|
| **FLAC** (`.flac`) | `symphonia` (`flac`) | 16/24-bit lossless across 44.1–192 kHz, mono/stereo/surround |
| **WAV** (`.wav`) | `symphonia` (`wav`, `pcm`) | 16/24/32-bit PCM & IEEE float lossless |
| **AIFF** (`.aiff`, `.aif`) | `symphonia` (`aiff`, `pcm`) | Lossless big-endian PCM + ID3 chunk tags |
| **ALAC** (`.m4a`, `.mp4`) | `symphonia` (`isomp4`, `alac`) | Apple Lossless with exact bit-depth extraction |
| **MP3** (`.mp3`) | `symphonia` (`mp3`) | CBR & VBR streams (`bits_per_sample` reported honestly as unavailable) |
| **OGG Vorbis** (`.ogg`) | `symphonia` (`ogg`, `vorbis`) | Vorbis comments & seeking |
| **AAC-LC** (`.m4a`, `.mp4`, `.aac`) | `symphonia` (`isomp4`, `aac`) | ISO BMFF container & lossy stream telemetry |

- **Playlists & Cue Sheets:** UTF-8 `.m3u` / `.m3u8` import/export with relative path resolution & path-traversal rejection, persisted SQLite playlists, and single/multi-file `.cue` sheets with virtual track spans and pre-gap handling.
- **Embedded Album Artwork:** **PNG**, **JPEG**, **GIF**, **WebP**, **BMP**, and **TIFF** payloads parsed with container pre-scan memory caps across `fLaC`, `ID3v2` `APIC`, ISO BMFF `covr`, and `OggS`, rendered inline on compatible terminals (Kitty, Ghostty, iTerm2/WezTerm/`mintty`, avoiding raw pass-through inside `tmux`/`screen`) with automatic textual fallback everywhere else.

---

## Dependencies

Termwave keeps dependencies minimal, cross-platform, safe (`#![forbid(unsafe_code)]`), and pinned via `Cargo.lock`:

| Role | Crate | Notes |
|---|---|---|
| Audio playback & mixer | `rodio` (`0.23`), `cpal` | Shared mixer & device enumeration |
| Audio decoding | `symphonia` (`0.5`) | `flac`, `wav`, `pcm`, `aiff`, `mp3`, `ogg`, `vorbis`, `isomp4`, `alac`, `aac` |
| Resampling | `rubato` (`5.1`) | Opt-in polyphase FFT resampler (`Off`/`Fast`/`Medium`/`High`/`Audiophile`) |
| Exclusive OS audio | `wasapi` (`0.28`) (Win), `/proc/asound` + `pw-metadata` (Linux) | Safe WASAPI exclusive mode & ALSA `hw:`/PipeWire rate locking |
| OS Media Controls | `windows` (`0.62`, Win), `zbus` (`5.19`, Linux) | Windows SMTC & Linux D-Bus MPRIS2 integration |
| Terminal UI & input | `ratatui` (`0.29`), `crossterm` (`0.28`) | Dashboard UI, mouse controls & panic-safe terminal restore |
| CLI parsing & signals | `clap` (`4.6`), `ctrlc` (`3.5`) | Subcommands (`play`, `info`, `scan`, `playlist`, `tui`, `devices`, `diagnostics`, `config`) |
| Metadata & artwork | `lofty` (`0.24`) | Multi-codec tag extraction & embedded pictures |
| Library database & scan | `rusqlite` (`0.34`, `bundled`), `walkdir` (`2.5`) | Embedded SQLite (Schema v7 WAL + FTS5 + playlists + CUE spans) |
| HTTP/HTTPS & WebDAV | `reqwest` (`0.13`, `blocking`, `rustls`) | Remote streaming, `Range` seeking & `PROPFIND` |
| Config & serialization | `serde` (`1.0`), `toml` (`0.8`) | Versioned `v3` config schema, atomic saves & automatic migration |
| Logging & errors | `tracing` (`0.1`), `tracing-subscriber` (`0.3`), `thiserror` (`2.0`), `anyhow` (`1.0`) | Structured diagnostics & redacted error boundaries |

---

## Keyboard & Mouse Controls (TUI)

| Input | Scope | Action |
|---|---|---|
| `Space` | Global | Play / Pause |
| `n` / `p` | Global | Next / Previous track |
| `+` (or `=`) / `-` / `m` | Global | Volume up / down / mute |
| `[` / `]` | Global | Seek backward / forward |
| `0`–`9` | Global | Seek to 0%–90% of track duration |
| `s` / `r` | Global | Toggle Shuffle / Cycle Repeat (`Off` / `All` / `One`) |
| `y` / `v` / `{` / `}` | Global | Cycle ReplayGain (`Off`/`Track`/`Album`), toggle clip guard, preamp -/+ 0.5 dB |
| `e` / `x` / `,` `.` / `<` `>` | Global | Toggle 10-band EQ, cycle preset, select band, adjust gain -/+ 1 dB |
| `u` | Global | Trigger non-blocking background library rescan (`rescan_library`) |
| `l` / `/` | Global | Jump to Library / Interactive Search |
| `f` | Global | Toggle Favorite |
| `a` | Global | Add selected track to Playback Queue |
| `d` / `Delete` | Queue | Remove selected queue item |
| `J` / `K` | Queue | Move queue item down / up |
| `c` | Queue | Clear queue (when stopped) |
| `t` / `Enter` | Settings | Cycle color theme preset (auto-saved) |
| `Tab` | Global | Cycle focus (`Sidebar` -> `Main Content` -> `Playback Bar`) |
| `Up` / `Down` (`k` / `j`), `PgUp` / `PgDn`, `Home` / `End` | Sidebar / Lists | Navigate items |
| `Enter` / `Right` | Sidebar / Lists | Focus main panel or activate selection |
| `Esc` / `Left` | Main Panel | Return focus to sidebar (or exit search typing) |
| `Left` / `Right`, `Up` / `Down` | Playback Bar | Seek backward/forward; increase/decrease volume |
| Left Click / Scroll Wheel | Global (optional) | Click sidebar/lists/progress bar to select or seek; scroll to move lists (configurable via `[tui].mouse_enabled`) |
| `?` | Global | Toggle Help overlay |
| `q` / `Ctrl+C` | Global | Quit Termwave cleanly |

All global letter shortcuts are configurable via `[keybindings]` in `config.toml` and suppressed automatically while typing in `/` Search or viewing `?` Help.

---

## Audio Architecture

Termwave isolates audio processing from filesystem/network I/O and terminal rendering across cleanly separated layers:

```text
CLI / TUI (Ratatui & Crossterm)  <──>  MediaControlsHandle (SMTC / MPRIS2)
   │  (PlaybackSnapshot / QueueSnapshot / Control commands)
   ▼
PlaybackController & Worker (src/audio/playback.rs, src/audio/worker.rs)
   ├── TrackQueue (src/audio/queue.rs) & PreloadedTrack lookahead (src/audio/preload.rs)
   ├── SeekCoordinator (src/audio/seek.rs) & PlaybackSpan (CUE virtual tracks)
   ├── AudioSource Trait (src/audio/source.rs)
   │      ├── LocalFileSource
   │      ├── HttpStreamSource -> BufferedStreamSource -> HttpTransferReader
   │      ├── NetworkFileSource (WebDAV & SMB/UNC/CIFS mountpoints)
   │      └── MemoryAudioSource / NonSeekableSource
   ▼
AudioDecoder (src/audio/decoder.rs) — Symphonia multi-codec decode + recycled Vec<f32> buffers
   ▼
ChannelAudioSource (Real-time DSP Pipeline, src/audio/channel_source.rs)
   └── ReplayGain -> 10-band RBJ Equalizer -> Rubato AudioResampler (opt-in) -> Clipping guard -> AudioSampleTap
   ▼
AudioOutputBackend (src/audio/output/)
   ├── CPAL / Rodio Shared Mixer (default + cross-platform fallback)
   ├── Windows WASAPI Exclusive (AUDCLNT_SHAREMODE_EXCLUSIVE via safe `wasapi` crate)
   └── Linux ALSA `hw:X,Y` / PipeWire rate-locking & JACK backend
```

For deep module-by-module design details, see:
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — crate architecture, database Schema v7, and error boundaries
- [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md) — WASAPI/ALSA/PipeWire exclusive backends, `bit_perfect_verified`, and `rubato` resampling
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md) — buffer recycling, zero-alloc FFT, SQLite covering indexes, and viewport optimizations
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — config paths, v3 schema versioning, and v0/v1/v2 migration
- [docs/LOGGING.md](docs/LOGGING.md) — `tracing` log levels, sensitive-data redaction, and diagnostic reports
- [docs/NETWORK_LIBRARIES.md](docs/NETWORK_LIBRARIES.md) — WebDAV and SMB/NAS library indexing

---

## Troubleshooting

- **No audio output / unexpected device / hotplug disconnect:**
  Run `termwave devices` to inspect detected backends, devices, advertised sample rates, and bit-perfect capability. Enable `[playback].auto_reconnect = true` to reconnect automatically after USB DAC hotplug or system sleep/wake, or pass `--device "<exact name>"`.
- **Resampling or exclusive mode fallback:**
  If a track shows `| resampled` or `"falling back to shared output"`, the hardware/OS mixer is operating at a different sample rate than the source file. You can opt into high-quality polyphase resampling via `[playback].resample_quality = "high"` or `"audiophile"`. See [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md).
- **Network or WebDAV stream failures:**
  Run with `--log-level debug` (or `TERMWAVE_LOG=debug termwave ...`) to inspect sanitized HTTP status codes, retry attempts, and timeouts. On Linux, unmounted `smb://` URIs require mounting via CIFS/GVFS or exposing WebDAV (`http://`/`https://`).
- **Corrupted or outdated `config.toml`:**
  `termwave config show` automatically upgrades legacy v0/v1/v2 configs to `version = 3` (saving `.v<N>.bak` backups) or backs up invalid TOML to `.invalid.bak`. Use `termwave config reset` to restore defaults.
- **Sharing diagnostics:**
  Generate a redacted report safe for bug reports via `termwave diagnostics --output report.txt` (strips URL passwords/tokens, `Authorization` headers, and OS home-directory usernames).

---

## Documentation Index

- [CHANGELOG.md](CHANGELOG.md) — Release history (`v1.0.0` through `v2.0.0`)
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development workflow, coding standards, and verification checklist
- [SECURITY.md](SECURITY.md) — Security controls, parser/demuxer bounds, and vulnerability reporting
- [DEVELOPMENT.md](DEVELOPMENT.md) — Complete phase-by-phase engineering history
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Subsystem architecture and invariants
- [docs/LICENSES.md](docs/LICENSES.md) — Transitive dependency SPDX license audit
- [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) — Windows & Linux build dependencies and terminal support
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — Configuration persistence and schema migration (`v3`)
- [docs/LOGGING.md](docs/LOGGING.md) — `tracing` integration, redaction rules, and diagnostic reports
- [docs/NETWORK_LIBRARIES.md](docs/NETWORK_LIBRARIES.md) — WebDAV and SMB/NAS library indexing
- [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md) — Output modes, exclusive backends, and hardware capabilities
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md) — Audio, SQLite, resampler, and UI performance optimizations

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
