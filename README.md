# Termwave

Termwave is a lightweight, cross-platform, lossless-first terminal Hi-Fi music player written in Rust (Edition 2024, MSRV 1.87).

It combines keyboard-driven terminal ergonomics with a modular, offline-first audio engine supporting local FLAC playback, DSP processing (ReplayGain, 10-band equalizer, real-time FFT spectrum visualizer), gapless transitions, HTTP/HTTPS progressive streaming with range seeking and recovery, WebDAV/NAS network libraries, structured `tracing` diagnostics, and versioned TOML configuration.

---

## Core Philosophy

- **Local-first:** Local FLAC playback, metadata parsing, and library browsing operate completely offline without external services.
- **Lossless-first:** FLAC integrity, honest source-vs-output property reporting, and signal-preserving defaults (ReplayGain/EQ neutral by default) come first.
- **Modular:** Sources, decoding, DSP, playback control, metadata, library persistence, logging, and TUI stay strictly decoupled.
- **Cross-platform:** Targets Linux and Windows.

---

## Installation

### Prerequisites

- **Rust Toolchain:** `rustc` **1.87+** (Edition 2024) and `cargo`
- **Windows:**
  - Visual Studio C++ Build Tools (MSVC) or GNU toolchain + Windows SDK (audio uses built-in **WASAPI**; SQLite and `rustls` TLS compile cleanly with no external DLLs)
- **Linux:**
  - Standard C toolchain (`gcc` / `clang`), `pkg-config`, and ALSA development headers:
    - Debian / Ubuntu: `sudo apt-get install -y pkg-config libasound2-dev`
    - Fedora / RHEL: `sudo dnf install -y pkg-config alsa-lib-devel`
    - Arch Linux: `sudo pacman -S pkg-config alsa-lib`
  - PipeWire desktops work transparently via `pipewire-alsa` (`PipeWire (via ALSA)`), with optional JACK backend support (`OutputBackend::Jack`).

See [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) for full platform details.

### Build from Source

```sh
git clone https://github.com/your-org/termwave.git
cd termwave
cargo build --release
```

The optimized binary is produced at `target/release/termwave` (or `target\release\termwave.exe` on Windows). To install directly into Cargo's bin directory (`~/.cargo/bin`):

```sh
cargo install --path .
```

---

## Quick Usage

```sh
# Play one or more local FLAC files cleanly in sequence
termwave play track1.flac track2.flac

# Override persisted volume/mute or choose a specific audio device
termwave play --volume 80 --device "Speakers" album/*.flac

# Stream remote FLAC over HTTP/HTTPS or WebDAV / SMB shares
termwave play https://example.com/audio/reference.flac
termwave play webdav://nas.local/music/song.flac

# Launch interactive Terminal User Interface
termwave tui

# Inspect available OS audio backends, output devices, and capabilities
termwave devices

# Manage configuration and generate sanitized diagnostic reports
termwave config path
termwave config init
termwave config show
termwave --log-level debug diagnostics --output termwave-diagnostics.txt
```

Global flags:
- `--log-level <error|warn|info|debug|trace>` (also configurable via `TERMWAVE_LOG`, `RUST_LOG`, or `[logging].level` in `config.toml`)
- `--log-file <PATH>` to append sanitized structured logs to disk

---

## Dependencies

Termwave keeps dependencies minimal, cross-platform, and pinned via `Cargo.lock`:

| Role | Crate | Notes |
|---|---|---|
| Audio playback & mixer | `rodio` (`0.23`) / `cpal` | WASAPI (Windows), ALSA / PipeWire / JACK (Linux) |
| FLAC decoding | `symphonia` (`0.5`, `flac`) | Source-agnostic 16/24-bit FLAC decoding |
| Terminal UI & input | `ratatui` (`0.29`), `crossterm` (`0.28`) | Dashboard UI, raw mode & panic-safe restore |
| CLI parsing & signals | `clap` (`4.6`), `ctrlc` (`3.5`) | Subcommands and clean shutdown |
| Metadata & artwork | `lofty` (`0.24`) | Vorbis comments, stream info, embedded pictures |
| Library database & scan | `rusqlite` (`0.34`, `bundled`), `walkdir` (`2.5`) | Embedded SQLite with WAL + FTS5 search |
| HTTP/HTTPS & WebDAV | `reqwest` (`0.13`, `blocking`, `rustls`) | Remote streaming, `Range` seeking & `PROPFIND` |
| Config & serialization | `serde` (`1.0`), `toml` (`0.8`) | Versioned user preferences & migration |
| Logging & errors | `tracing` (`0.1`), `tracing-subscriber` (`0.3`), `thiserror` (`2.0`), `anyhow` (`1.0`) | Structured diagnostics & redacted error boundaries |

---

## Keyboard Shortcuts (TUI)

| Key | Scope | Action |
|---|---|---|
| `Space` | Global | Play / Pause |
| `n` / `p` | Global | Next / Previous track |
| `+` (or `=`) / `-` / `m` | Global | Volume up / down / mute |
| `[` / `]` | Global | Seek backward / forward |
| `0`–`9` | Global | Seek to 0%–90% of track duration |
| `s` / `r` | Global | Toggle Shuffle / Cycle Repeat (`Off` / `All` / `One`) |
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
| `?` | Global | Toggle Help overlay |
| `q` / `Ctrl+C` | Global | Quit Termwave cleanly |

Note: All global letter shortcuts are configurable via `[keybindings]` in `config.toml` and suppressed automatically while typing in `/` Search or viewing `?` Help.

---

## Audio Architecture

Termwave isolates audio processing from filesystem/network I/O and terminal rendering across cleanly separated layers:

```text
CLI / TUI (Ratatui & Crossterm)
   │  (PlaybackSnapshot / QueueSnapshot / Control commands)
   ▼
PlaybackController & Worker (src/audio/playback.rs)
   ├── TrackQueue (src/audio/queue.rs) & PreloadedTrack lookahead
   ├── AudioSource Trait (src/audio/source.rs)
   │      ├── LocalFileSource
   │      ├── HttpStreamSource -> BufferedStreamSource -> HttpTransferReader
   │      ├── NetworkFileSource (WebDAV & SMB/UNC/CIFS mountpoints)
   │      └── MemoryAudioSource / NonSeekableSource
   ▼
FlacDecoder (src/audio/decoder.rs) — Symphonia FLAC decode + recycled Vec<f32> buffers
   ▼
ChannelAudioSource (Real-time DSP Pipeline)
   └── ReplayGain scaling -> 10-band RBJ Equalizer -> Sample clipping guard -> AudioSampleTap
   ▼
AudioOutput (src/audio/output.rs) — rodio/cpal (Shared default + Exclusive rate-matching fallback)
```

For deep module-by-module design details, see:
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — crate architecture and error boundaries
- [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md) — WASAPI/ALSA/PipeWire exclusive investigation and resampling detection
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md) — chunk buffer recycling, zero-alloc FFT visualizer, and viewport UI optimizations
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — config paths, schema versioning, and v0/v1 migration
- [docs/LOGGING.md](docs/LOGGING.md) — `tracing` log levels, sensitive-data redaction, and diagnostic reports

---

## Supported Formats

- **Audio:** **FLAC** (`.flac`), supporting **16-bit and 24-bit PCM** across standard Hi-Fi sample rates including **44.1 kHz, 48 kHz, 96 kHz, and 192 kHz** (mono, stereo, and surround layouts reported transparently; source properties vs. active OS output rate/format are displayed separately).
- **Embedded Album Artwork:** **PNG**, **JPEG**, **GIF**, **WebP**, **BMP**, and **TIFF** payloads parsed with header pre-scan memory caps (8 MiB default), rendered inline on compatible terminals (Kitty graphics, iTerm2/WezTerm/`mintty` OSC 1337) with automatic textual placeholder fallback everywhere else.

---

## Streaming & Network Capabilities

- **HTTP / HTTPS Progressive FLAC Playback:** Downloads through a bounded ring buffer (`StreamBuffer`) on a dedicated background worker thread so playback starts before full download without blocking the audio callback.
- **HTTP Range Seeking:** Probes `Accept-Ranges: bytes` / `206 Partial Content` and verifies `Content-Range` offsets; displays `"Seekable (Range)"` vs. `"Non-Seekable (Stream)"` honestly.
- **Network Recovery:** Transient `429`/`5xx`, socket timeouts, and mid-stream drops trigger bounded exponential backoff + `Range` resume with cooperative cancellation and live `PlaybackState::Buffering` transitions on ring-buffer underruns.
- **NAS & Network Libraries:** Supports `webdav://` / `webdavs://` directory traversal (`PROPFIND` XML + HTTP Basic Auth), Windows UNC / `smb://` paths, and Linux CIFS/GVFS mountpoints (`NetworkLibraryRoot`, `index_network_library`). Unreachable network roots fail cleanly while preserving local offline SQLite libraries and local playback.

See [docs/NETWORK_LIBRARIES.md](docs/NETWORK_LIBRARIES.md) for setup and behavior details.

---

## Troubleshooting

- **No audio output / unexpected device:**
  Run `termwave devices` to inspect detected backends, devices, and advertised sample rates, then pass `--device "<exact name>"` or configure `playback.output_device`.
- **Resampling or exclusive mode fallback:**
  If a track shows `| resampled` or `"falling back to shared output"`, the hardware/OS mixer is operating at a different sample rate than the FLAC source. See `Note:` in CLI output or [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md).
- **Network or WebDAV stream failures:**
  Run with `--log-level debug` (or `TERMWAVE_LOG=debug termwave ...`) to inspect sanitized HTTP status codes, retry attempts, and timeouts. On Linux, unmounted `smb://` URIs require mounting via CIFS/GVFS or exposing WebDAV (`http://`/`https://`).
- **Corrupted or outdated `config.toml`:**
  `termwave config show` automatically upgrades legacy configs (saving `.v0.bak` backups) or displays recovery warnings if invalid syntax was backed up to `.invalid.bak`. Use `termwave config reset` to restore defaults.
- **Sharing diagnostics:**
  Generate a redacted report safe for bug reports via `termwave diagnostics --output report.txt` (strips URL passwords/tokens, `Authorization` headers, and OS home-directory usernames).

---

## Documentation Index

- [CHANGELOG.md](CHANGELOG.md) — Release notes (`v1.0.0`)
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development workflow, coding standards, and verification checklist
- [SECURITY.md](SECURITY.md) — Security controls, audit summary, and vulnerability reporting
- [DEVELOPMENT.md](DEVELOPMENT.md) — Complete phase-by-phase engineering history
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Subsystem architecture and invariants
- [docs/LICENSES.md](docs/LICENSES.md) — Dependency license audit (`MIT OR Apache-2.0` + 317 resolved crates)
- [docs/PLATFORM_DEPENDENCIES.md](docs/PLATFORM_DEPENDENCIES.md) — Windows & Linux build dependencies and terminal support
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — Configuration persistence and schema migration
- [docs/LOGGING.md](docs/LOGGING.md) — `tracing` integration, redaction rules, and diagnostic reports
- [docs/NETWORK_LIBRARIES.md](docs/NETWORK_LIBRARIES.md) — WebDAV and SMB/NAS library indexing
- [docs/EXCLUSIVE_OUTPUT.md](docs/EXCLUSIVE_OUTPUT.md) — Output modes and hardware capabilities
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md) — Audio, scanning, and UI performance optimizations

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
