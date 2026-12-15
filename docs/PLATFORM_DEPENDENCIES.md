# Platform Dependencies & Compatibility Guide

Termwave targets **Windows** (`x86_64-pc-windows-msvc` / `x86_64-pc-windows-gnu`) and **Linux** (`x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu`) with Rust Edition 2024 and MSRV **1.87+**.

## 1. Windows Requirements
- **Toolchain:** Rust 1.87+ (`x86_64-pc-windows-msvc` recommended) with Visual Studio C++ Build Tools (Desktop development with C++) or Windows SDK (`kernel32`, `ole32`, `mmdevapi`).
- **Audio Output (`wasapi` + `cpal`):** Uses **WASAPI** (`OutputBackend::Wasapi` / `Auto`) built into Windows for both shared mode and event-driven exclusive mode (`wasapi = "0.28"`, `StreamMode::EventsExclusive`), with safe pure-Rust bindings (`#![forbid(unsafe_code)]`) and no third-party driver downloads.
- **OS Media Controls (`windows`):** Integrates Windows System Media Transport Controls (`windows = "0.62"` with `Media`, `Media_Playback`, `Foundation` features) when `[playback].media_controls = true`; falls back cleanly if unavailable.
- **Database, DSP & TLS:**
  - `rusqlite` (`0.34`, `bundled`) statically compiles SQLite + FTS5 into the binary (no external `sqlite3.dll`).
  - `rubato` (`5.1`) provides pure-Rust polyphase resampling with zero native libraries.
  - `reqwest` (`0.13`) uses `rustls` TLS (no external OpenSSL DLLs).
- **Network Libraries & Paths:**
  - Supports SMB/UNC paths (`\\server\share\path`, `smb://server/share/path`), mounted network drives, and WebDAV (`http://`, `https://`, `webdav://`, `webdavs://`).
  - Canonicalized Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) are stripped during library indexing so rescanning and missing-file pruning remain consistent.
- **Configuration Path:** `%APPDATA%\termwave\config.toml`, falling back to `%USERPROFILE%\.config\termwave\config.toml`, then `termwave.toml`.
- **Terminals & Mouse Support:** Works in Windows Terminal (`WT_SESSION`), PowerShell, Command Prompt (ConPTY), WezTerm (iTerm2 inline images), and Git Bash/`mintty`. Keyboard handling filters ConPTY `KeyEventKind::Release`/`Repeat` events, and terminal cleanup disables mouse capture and leaves the alternate screen before disabling raw mode.

## 2. Linux Requirements
- **Toolchain:** Rust 1.87+ (`gcc`/`clang`, `make`, or `aarch64-linux-gnu-gcc` when cross-compiling for ARM64), plus native ALSA development headers and `pkg-config` for CPAL's ALSA host:
  - **Debian / Ubuntu (native):** `sudo apt-get install -y pkg-config libasound2-dev`
  - **Debian / Ubuntu (`aarch64` cross):** `sudo apt-get install -y gcc-aarch64-linux-gnu pkg-config libasound2-dev:arm64`
  - **Fedora / RHEL:** `sudo dnf install -y pkg-config alsa-lib-devel`
  - **Arch Linux:** `sudo pacman -S pkg-config alsa-lib`
- **Audio Output (`alsa_exclusive` + `cpal`):**
  - Default `OutputBackend::Auto` resolves CPAL's default host (`OutputBackend::Alsa`, including PipeWire's `pipewire` ALSA PCM, reported as `PipeWire (via ALSA)` when active).
  - Exclusive mode inspects `/proc/asound` (`hw:X,Y`) and `pw-metadata` (`clock.rate` / `clock.allowed-rates`) when available, falling back cleanly to shared mode.
  - Optional `OutputBackend::Jack` works when built/run against a JACK / PipeWire-JACK server.
  - Selecting `OutputBackend::Wasapi` on Linux returns a clear `AudioError::Backend` error rather than failing unexpectedly.
- **OS Media Controls (`zbus`):** Registers `org.mpris.MediaPlayer2.termwave` over the session D-Bus via `zbus` (`5.19`) when `[playback].media_controls = true`, isolating cleanly when no session bus is running (e.g., headless SSH or CI).
- **Database, DSP & TLS:** `rusqlite` (`bundled`), `rubato` (`5.1`), and `reqwest` (`rustls`) require no external `libsqlite3-dev`, `libsamplerate`, or `libssl-dev` packages.
- **Network Libraries & Paths:** Supports local mountpoints (CIFS/NFS/GVFS), `http://`/`https://`, and `webdav://`/`webdavs://` URLs. Unmounted `smb://` URIs report an explicit `AudioError::NetworkUnavailable` directing the user to mount the share or use WebDAV.
- **Configuration Path:** `$XDG_CONFIG_HOME/termwave/config.toml` (ignoring empty strings), falling back to `$HOME/.config/termwave/config.toml`, then `termwave.toml`.
- **Terminals & Multiplexers:** Tested for Kitty (`xterm-kitty`, `KITTY_WINDOW_ID`), Ghostty (`xterm-ghostty`, `GHOSTTY_RESOURCES_DIR`), WezTerm, `alacritty`, `xterm-256color`, `tmux-256color`, `screen-256color`, and Linux VT (`TERM=linux`). Suppresses inline Kitty/iTerm2 sequences inside `tmux`/`screen` multiplexers and falls back cleanly to `TextPlaceholder` rendering when image protocols are unsupported.
