# Platform Dependencies & Compatibility Guide

Termwave targets **Windows** (`x86_64-pc-windows-msvc` / `x86_64-pc-windows-gnu`) and **Linux** (`x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu`) with Edition 2024 and MSRV **1.87+**.

## 1. Windows Requirements
- **Toolchain:** Rust 1.87+ (`x86_64-pc-windows-msvc` recommended) with Visual Studio C++ Build Tools (Desktop development with C++) or Windows SDK (`kernel32`, `ole32`, `mmdevapi`).
- **Audio Output:** Uses **WASAPI** (`OutputBackend::Wasapi` / `Auto`) built into Windows. No third-party audio drivers or SDK downloads are required.
- **Database & TLS:**
  - `rusqlite` uses the `bundled` feature to statically compile SQLite into the binary (no external `sqlite3.dll`).
  - `reqwest` uses `rustls` TLS (no external OpenSSL DLLs).
- **Network Libraries & Paths:**
  - Supports SMB/UNC paths (`\\server\share\path`, `smb://server/share/path`), mounted network drives, and WebDAV (`http://`, `https://`, `webdav://`, `webdavs://`).
  - Canonicalized Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) are stripped during library indexing so rescanning and missing-file pruning remain consistent.
- **Configuration Path:** `%APPDATA%\termwave\config.toml`, falling back to `%USERPROFILE%\.config\termwave\config.toml`, then `termwave.toml`.
- **Terminals:** Works in Windows Terminal (`WT_SESSION`), PowerShell, Command Prompt (ConPTY), WezTerm (iTerm2 inline images), and Git Bash/`mintty` (iTerm2 inline images). Keyboard handler ignores `KeyEventKind::Release` and `KeyEventKind::Repeat` events emitted by Windows ConPTY to prevent duplicate shortcut triggers.

## 2. Linux Requirements
- **Toolchain:** Rust 1.87+ (`gcc`/`clang`, `make`), plus native ALSA development headers and `pkg-config` for CPAL's ALSA host:
  - **Debian / Ubuntu:** `sudo apt-get install -y pkg-config libasound2-dev`
  - **Fedora / RHEL:** `sudo dnf install -y pkg-config alsa-lib-devel`
  - **Arch Linux:** `sudo pacman -S pkg-config alsa-lib`
- **Audio Output:**
  - Default `OutputBackend::Auto` resolves CPAL's default host (`OutputBackend::Alsa`, including PipeWire's `pipewire` ALSA PCM, reported as `PipeWire (via ALSA)` when active).
  - Optional `OutputBackend::Jack` works when built/run against a JACK / PipeWire-JACK server.
  - Selecting `OutputBackend::Wasapi` on Linux returns a clear `AudioError::Backend` error rather than failing unexpectedly.
- **Database & TLS:** `rusqlite` (`bundled`) and `reqwest` (`rustls`) require no external `libsqlite3-dev` or `libssl-dev` packages.
- **Network Libraries & Paths:** Supports local mountpoints (CIFS/NFS/GVFS), `http://`/`https://`, and `webdav://`/`webdavs://` URLs. Unmounted `smb://` URIs report an explicit `AudioError::NetworkUnavailable` directing the user to mount the share or use WebDAV.
- **Configuration Path:** `$XDG_CONFIG_HOME/termwave/config.toml` (ignoring empty strings), falling back to `$HOME/.config/termwave/config.toml`, then `termwave.toml`.
- **Terminals:** Tested for Kitty (`xterm-kitty`, `KITTY_WINDOW_ID`), Ghostty, WezTerm, `xterm-256color`, `alacritty`, `tmux-256color`, `screen-256color`, and Linux VT (`TERM=linux`) with automatic `TextPlaceholder` fallback when image protocols are unavailable.
