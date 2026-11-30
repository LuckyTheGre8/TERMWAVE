# Platform-Specific Exclusive Output Investigation (Phase 40)

This document summarizes Termwave's investigation of exclusive and bit-perfect audio output across Windows and Linux, how capabilities are queried, and how resampling and shared-output fallback behave.

## 1. Windows — WASAPI Shared vs. Exclusive

- **Current Audio Backend (`rodio` + `cpal`):**
  - `rodio::DeviceSinkBuilder` initializes CPAL's WASAPI host in **shared mode** by default (`OutputMode::Shared`), routing decoded `f32` PCM through the Windows Audio Engine mixer at the system-configured sample rate (commonly 48 kHz).
  - CPAL's `Device::supported_output_configs()` queries the device's advertised sample rate ranges, channel counts, and sample formats.
  - When `OutputMode::Exclusive` is requested in Termwave, `AudioOutput::open_configured` searches `supported_output_configs()` for a configuration matching the source stream's sample rate and channel count (`with_supported_config`) to avoid unnecessary software resampling when supported.
  - **Honest Bit-Perfect Reporting:** Because `rodio::MixerDeviceSink` still routes through the OS mixer (and `cpal` does not expose `AUDCLNT_SHAREMODE_EXCLUSIVE` through `DeviceSinkBuilder`), `OutputDeviceInfo::bit_perfect_verified` remains `false`. True WASAPI Exclusive (`IAudioClient::Initialize` with `AUDCLNT_SHAREMODE_EXCLUSIVE` and `AUDCLNT_STREAMFLAGS_EVENTCALLBACK`) is scoped as an optional future `wasapi-exclusive` backend if direct hardware bypassing is required.

## 2. Linux — ALSA & PipeWire

- **ALSA (`OutputBackend::Alsa`):**
  - CPAL's ALSA host opens either `default`/`pipewire` PCMs or direct hardware devices (`hw:X,Y`).
  - Direct `hw:` devices bypass software mixing and require an exact hardware sample rate/format match; `plug`/`dmix`/`pipewire` PCMs accept arbitrary rates and resample in software or daemon space.
- **PipeWire:**
  - On modern Linux desktops, PipeWire exposes an ALSA PCM (`pipewire`) and JACK bridge (`OutputBackend::Jack`). Termwave detects `"pipewire"` device names under the ALSA host and reports `"PipeWire (via ALSA)"`.
  - PipeWire dynamically switches graph quantum/rate (`default.clock.allowed-rates`) when configured, or resamples to `default.clock.rate` otherwise.

## 3. Shared Output Fallback & Resampling Behavior

- **Fallback Guarantee:** If `OutputMode::Exclusive` is requested and the device does not advertise the source sample rate, or opening the rate-matched stream fails (e.g., device busy or driver rejection), Termwave automatically falls back to `OutputMode::Shared` and records the reason in `OutputDeviceInfo::fallback_reason`.
- **Resampling Detection:** `OutputDeviceInfo::is_resampling(source_sample_rate)` compares the active output stream sample rate against the decoded source stream sample rate and surfaces resampling status in the CLI (`| resampled`) and TUI (`Source` vs `Output` sample rates).
