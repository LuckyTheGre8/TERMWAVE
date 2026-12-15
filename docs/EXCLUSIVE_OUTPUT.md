# Exclusive Audio Output, Bit-Perfect Verification & Resampling Guide

This document details Termwave's output backend architecture (`src/audio/output/`), platform-specific exclusive hardware paths on Windows and Linux, honest bit-perfect verification (`OutputDeviceInfo::bit_perfect_verified`), opt-in polyphase software resampling (`src/audio/resampler.rs`), and device hotplug recovery.

---

## 1. Modular Output Backend Boundary (`src/audio/output/mod.rs`)

`PlaybackController` and the playback pipeline interact solely through the `AudioOutputBackend` trait (`src/audio/output/mod.rs`), decoupling core playback from specific OS audio drivers:

- `AudioOutputBackend::open_stream(request: &OutputOpenRequest)` opens the active audio stream according to `OutputBackend` (`Auto`, `Wasapi`, `Alsa`, `Jack`) and `OutputMode` (`Shared`, `Exclusive`).
- `OutputDeviceInfo` reports:
  - `backend_name` and `device_name`
  - `mode` (`OutputMode::Shared` vs `OutputMode::Exclusive`)
  - `sample_rate`, `channels`, and `sample_format` (`16-bit PCM`, `24-bit in 32-bit PCM`, `24-bit packed PCM`, `32-bit PCM`, `32-bit float PCM (f32)`)
  - `exclusive_active` (`bool`)
  - `software_resampling_active` (`bool`)
  - `bit_perfect_verified` (`bool`)
  - `fallback_reason` (`Option<String>`)

---

## 2. Windows — WASAPI Shared & Event-Driven Exclusive (`src/audio/output/wasapi_exclusive.rs`)

- **Shared Default (`cpal_backend.rs`):** `rodio::DeviceSinkBuilder` initializes WASAPI shared mode (`OutputMode::Shared`), routing decoded `f32` PCM through the Windows Audio Engine mixer at the endpoint's configured shared mix rate.
- **Exclusive Mode (`wasapi_exclusive.rs`):**
  - Uses the safe `wasapi` (`0.28`) crate (`#![forbid(unsafe_code)]`) with `StreamMode::EventsExclusive` (`AUDCLNT_SHAREMODE_EXCLUSIVE` + event-driven buffer scheduling) targeting native endpoints without kernel-mixer mixing.
  - Queries `AudioClient` format support via `is_supported_exclusive_with_quirks` across standard rates (`44.1 / 48 / 96 / 192 kHz`) and native sample formats (`Pcm16`, `Pcm24In32`, `Pcm24Packed`, `Pcm32`, `Float32`), attaching standard `KSAUDIO_SPEAKER_*` channel masks (`5.1` -> `0x003F`, `7.1` -> `0x063F`).
  - Handles unaligned buffer-size negotiation (`AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`), format/device-in-use rejections (`AUDCLNT_E_UNSUPPORTED_FORMAT`, `AUDCLNT_E_DEVICE_IN_USE`, `AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED`), and sleep/wake or unplug transitions (`AUDCLNT_E_DEVICE_INVALIDATED`, `AUDCLNT_E_SERVICE_NOT_RUNNING`, `AUDCLNT_E_RESOURCES_INVALIDATED` -> `AudioError::DeviceLost`).

---

## 3. Linux — ALSA `hw:X,Y` & PipeWire Rate Locking (`src/audio/output/alsa_exclusive.rs`)

- **Direct ALSA Hardware (`hw:X,Y`):** Probed via CPAL's ALSA host and `/proc/asound/cards` + `/proc/asound/card{x}/pcm{y}p/sub0/hw_params` inspection without guessing unsupported rates. Bypasses `dmix`/`plug` when the DAC natively accepts the source sample rate and channel layout.
- **PipeWire Dynamic Clock Locking:** Queries `pw-metadata -n settings` (`clock.rate`, `clock.force-rate`, `clock.allowed-rates`). When the active PipeWire graph locks to the source stream's sample rate without resampling or daemon mixing discrepancies, `exclusive_active` reflects direct rate-matched delivery.
- **JACK Backend (`OutputBackend::Jack`):** Supported when CPAL enumerates a running JACK / PipeWire-JACK server, falling back cleanly otherwise.

---

## 4. Honest Bit-Perfect Verification & Shared Fallback

- **Strict Verification Rule:** `OutputDeviceInfo::bit_perfect_verified` becomes `true` **only** when all three conditions hold simultaneously:
  1. `exclusive_active == true` (unmixed hardware stream or verified rate-locked PipeWire/ALSA `hw:` direct path),
  2. Source sample rate matches active device sample rate with no software or hardware resampling (`!software_resampling_active`), and
  3. Signal-altering DSP (`ReplayGain`, `Equalizer`, non-unity volume scaling) is inactive (`neutral`).
- **Guaranteed Shared Fallback:** Whenever `OutputMode::Exclusive` is unsupported, locked by another application, or rejects the requested sample rate/channel layout, Termwave automatically falls back to shared CPAL output and surfaces the exact explanation in `OutputDeviceInfo::fallback_reason`.

---

## 5. Opt-In Polyphase Software Resampler (`src/audio/resampler.rs`)

- When playing high-resolution or mixed-rate albums through a fixed-rate hardware output or shared mixer (e.g., `96 kHz` -> `48 kHz` or `44.1 kHz`), Termwave can optionally engage a pure-Rust `rubato` (`5.1`) polyphase sinc resampler (`AudioResampler`) instead of leaving rate conversion solely to the OS mixer:
  - Configured via `[playback].resample_quality` (`off` [default], `fast`, `medium`, `high`, `audiophile`).
  - Zero allocation in steady-state processing via pre-allocated interleaved scratch buffers (`push_interleaved_sample` -> `process_staged_chunk` -> `flush_partial`).
  - Automatically bypassed whenever `ResampleQuality::Off` or `source_sample_rate == output_sample_rate`.

---

## 6. Device Hotplug & Reconnect Recovery

- When an active USB/external DAC disconnects or suspends (`AudioError::DeviceLost`), playback pauses automatically while preserving the active track, queue state, volume, and exact playback position.
- Manual resume or `[playback].auto_reconnect = true` triggers bounded exponential backoff recovery (`attempt_reconnect_open`), restoring playback on the preferred device once available or falling back cleanly to the system default device if the preferred device remains absent.
