//! Opt-in pure-Rust polyphase audio resampler built on `rubato`.
//!
//! Disabled by default ([`ResampleQuality::Off`]) to preserve zero-resampling
//! bit-perfect signal integrity whenever hardware matches the source rate.
//! When enabled (or explicitly configured for mixed-rate hardware endpoints),
//! pre-allocates fixed input/output scratch buffers to avoid steady-state heap
//! allocations on the audio path.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use rodio::Source;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Indexing, PolynomialDegree, Resampler as RubatoResampler,
    SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use serde::{Deserialize, Serialize};

use super::AudioError;

/// Default fixed input chunk size in frames for steady-state resampling.
const DEFAULT_CHUNK_FRAMES: usize = 1024;

/// Opt-in software sample-rate conversion quality profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResampleQuality {
    /// Software resampling disabled (default, preserves zero-resampling signal integrity).
    #[default]
    Off,
    /// Low-CPU cubic polynomial interpolation (`rubato::Async::new_poly`).
    Fast,
    /// High-quality windowed sinc polyphase interpolation (128-tap Blackman-Harris2).
    High,
    /// Maximum-precision windowed sinc polyphase interpolation (256-tap Blackman-Harris2).
    Audiophile,
}

impl ResampleQuality {
    /// Returns `true` when software resampling is enabled (`!= Off`).
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Cycles through quality presets cleanly for interactive controls.
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Fast,
            Self::Fast => Self::High,
            Self::High => Self::Audiophile,
            Self::Audiophile => Self::Off,
        }
    }
}

impl fmt::Display for ResampleQuality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => write!(f, "Off"),
            Self::Fast => write!(f, "Fast"),
            Self::High => write!(f, "High"),
            Self::Audiophile => write!(f, "Audiophile"),
        }
    }
}

/// Determines whether Termwave should insert software polyphase resampling ahead of output.
///
/// Always returns `false` when [`ResampleQuality::Off`] or when source and output sample
/// rates already match (guaranteeing zero unnecessary signal alteration).
pub fn should_engage_software_resampler(
    quality: ResampleQuality,
    source_sample_rate: u32,
    output_sample_rate: u32,
) -> bool {
    quality.is_enabled()
        && source_sample_rate > 0
        && output_sample_rate > 0
        && source_sample_rate != output_sample_rate
}

/// Pure-Rust polyphase resampler with fixed pre-allocated interleaved scratch buffers.
pub struct AudioResampler {
    quality: ResampleQuality,
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    inner: Box<dyn RubatoResampler<f32> + Send>,
    input_scratch: Vec<f32>,
    output_scratch: Vec<f32>,
    staged_samples: usize,
}

impl fmt::Debug for AudioResampler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioResampler")
            .field("quality", &self.quality)
            .field("input_rate", &self.input_rate)
            .field("output_rate", &self.output_rate)
            .field("channels", &self.channels)
            .field("staged_samples", &self.staged_samples)
            .finish()
    }
}

impl AudioResampler {
    /// Creates a pre-allocated resampler if `quality` is enabled and rates differ.
    ///
    /// Returns `Ok(None)` when bypassed (`ResampleQuality::Off` or `input_rate == output_rate`).
    pub fn new(
        quality: ResampleQuality,
        input_rate: u32,
        output_rate: u32,
        channels: usize,
    ) -> Result<Option<Self>, AudioError> {
        if !should_engage_software_resampler(quality, input_rate, output_rate) {
            return Ok(None);
        }
        if channels == 0 {
            return Err(AudioError::Backend(
                "resampler requires at least 1 audio channel".to_string(),
            ));
        }

        let ratio = f64::from(output_rate) / f64::from(input_rate);
        let resampler: Box<dyn RubatoResampler<f32> + Send> = match quality {
            ResampleQuality::Off => return Ok(None),
            ResampleQuality::Fast => Box::new(
                Async::<f32>::new_poly(
                    ratio,
                    1.0,
                    PolynomialDegree::Cubic,
                    DEFAULT_CHUNK_FRAMES,
                    channels,
                    FixedAsync::Input,
                )
                .map_err(|err| {
                    AudioError::Backend(format!("failed initializing resampler: {err}"))
                })?,
            ),
            ResampleQuality::High => {
                let params = SincInterpolationParameters {
                    sinc_len: 128,
                    f_cutoff: Some(0.95),
                    oversampling_factor: 128,
                    interpolation: SincInterpolationType::Cubic,
                    window: WindowFunction::BlackmanHarris2,
                };
                Box::new(
                    Async::<f32>::new_sinc(
                        ratio,
                        1.0,
                        &params,
                        DEFAULT_CHUNK_FRAMES,
                        channels,
                        FixedAsync::Input,
                    )
                    .map_err(|err| {
                        AudioError::Backend(format!("failed initializing resampler: {err}"))
                    })?,
                )
            }
            ResampleQuality::Audiophile => {
                let params = SincInterpolationParameters {
                    sinc_len: 256,
                    f_cutoff: Some(0.95),
                    oversampling_factor: 256,
                    interpolation: SincInterpolationType::Cubic,
                    window: WindowFunction::BlackmanHarris2,
                };
                Box::new(
                    Async::<f32>::new_sinc(
                        ratio,
                        1.0,
                        &params,
                        DEFAULT_CHUNK_FRAMES,
                        channels,
                        FixedAsync::Input,
                    )
                    .map_err(|err| {
                        AudioError::Backend(format!("failed initializing resampler: {err}"))
                    })?,
                )
            }
        };

        let in_max_samples = resampler.input_frames_max().max(DEFAULT_CHUNK_FRAMES) * channels;
        let out_max_samples = resampler.output_frames_max().max(DEFAULT_CHUNK_FRAMES) * channels;

        Ok(Some(Self {
            quality,
            input_rate,
            output_rate,
            channels,
            inner: resampler,
            input_scratch: vec![0.0_f32; in_max_samples],
            output_scratch: vec![0.0_f32; out_max_samples],
            staged_samples: 0,
        }))
    }

    /// Quality setting active on this resampler instance.
    pub const fn quality(&self) -> ResampleQuality {
        self.quality
    }

    /// Configured input sample rate in Hz.
    pub const fn input_rate(&self) -> u32 {
        self.input_rate
    }

    /// Configured output sample rate in Hz.
    pub const fn output_rate(&self) -> u32 {
        self.output_rate
    }

    /// Exact number of input frames needed before processing a full steady-state chunk.
    pub fn input_frames_next(&self) -> usize {
        self.inner.input_frames_next()
    }

    /// Maximum pre-allocated scratch capacity in samples for input and output buffers.
    pub fn scratch_capacities(&self) -> (usize, usize) {
        (
            self.input_scratch.capacity(),
            self.output_scratch.capacity(),
        )
    }

    /// Pushes interleaved PCM samples up to `input_frames_next()`, returning `true` when full.
    pub fn push_interleaved_sample(&mut self, sample: f32) -> bool {
        let needed_samples = self.inner.input_frames_next() * self.channels;
        if self.staged_samples < needed_samples {
            self.input_scratch[self.staged_samples] = sample;
            self.staged_samples += 1;
        }
        self.staged_samples >= needed_samples
    }

    /// Resamples the full staged input block into `output_scratch` with zero heap allocations.
    pub fn process_staged_chunk(&mut self) -> Result<&[f32], AudioError> {
        let needed_frames = self.inner.input_frames_next();
        if self.staged_samples < needed_frames * self.channels {
            return Ok(&[]);
        }
        let max_out_frames = self.output_scratch.len() / self.channels;
        let in_adapter = InterleavedSlice::new(
            &self.input_scratch[..needed_frames * self.channels],
            self.channels,
            needed_frames,
        )
        .map_err(|err| AudioError::Backend(format!("resampler input buffer error: {err}")))?;
        let mut out_adapter =
            InterleavedSlice::new_mut(&mut self.output_scratch, self.channels, max_out_frames)
                .map_err(|err| {
                    AudioError::Backend(format!("resampler output buffer error: {err}"))
                })?;

        let (_in_frames, out_frames) = self
            .inner
            .process_into_buffer(&in_adapter, &mut out_adapter, None)
            .map_err(|err| AudioError::Backend(format!("resampler processing failed: {err}")))?;

        self.staged_samples = 0;
        Ok(&self.output_scratch[..out_frames * self.channels])
    }

    /// Flushes any partial trailing frames at end-of-stream using zero-padded partial processing.
    pub fn flush_partial(&mut self) -> Result<&[f32], AudioError> {
        let valid_frames = self.staged_samples / self.channels;
        if valid_frames == 0 {
            self.staged_samples = 0;
            return Ok(&[]);
        }
        let needed_frames = self.inner.input_frames_next();
        // Zero-pad tail frames in pre-allocated input_scratch.
        let valid_samples = valid_frames * self.channels;
        let needed_samples = needed_frames * self.channels;
        if needed_samples > valid_samples {
            self.input_scratch[valid_samples..needed_samples].fill(0.0);
        }

        let max_out_frames = self.output_scratch.len() / self.channels;
        let in_adapter = InterleavedSlice::new(
            &self.input_scratch[..needed_samples],
            self.channels,
            needed_frames,
        )
        .map_err(|err| AudioError::Backend(format!("resampler tail input error: {err}")))?;
        let mut out_adapter =
            InterleavedSlice::new_mut(&mut self.output_scratch, self.channels, max_out_frames)
                .map_err(|err| {
                    AudioError::Backend(format!("resampler tail output error: {err}"))
                })?;

        let indexing = Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(valid_frames),
            active_channels_mask: None,
        };
        let (_in_frames, out_frames) = self
            .inner
            .process_into_buffer(&in_adapter, &mut out_adapter, Some(&indexing))
            .map_err(|err| AudioError::Backend(format!("resampler tail flush failed: {err}")))?;

        self.staged_samples = 0;
        Ok(&self.output_scratch[..out_frames * self.channels])
    }

    /// Resets internal polyphase delay lines and staging indices after a seek.
    pub fn reset(&mut self) {
        self.inner.reset();
        self.staged_samples = 0;
        self.input_scratch.fill(0.0);
        self.output_scratch.fill(0.0);
    }
}

/// Real-time `rodio::Source` wrapper applying [`AudioResampler`] cleanly with zero steady-state allocations.
pub(crate) struct ResampledSource<S> {
    inner: S,
    resampler: AudioResampler,
    output_sample_rate: NonZeroU32,
    partial_sample_pos: usize,
    out_cursor: usize,
    out_valid: usize,
    inner_exhausted: bool,
}

impl<S> ResampledSource<S>
where
    S: Source<Item = f32>,
{
    pub(crate) fn new(inner: S, resampler: AudioResampler) -> Self {
        let output_sample_rate =
            NonZeroU32::new(resampler.output_rate().max(1)).expect("non-zero sample rate");
        Self {
            inner,
            resampler,
            output_sample_rate,
            partial_sample_pos: 0,
            out_cursor: 0,
            out_valid: 0,
            inner_exhausted: false,
        }
    }

    fn refill_output_buffer(&mut self) -> bool {
        if self.inner_exhausted {
            return false;
        }
        let channels = self.resampler.channels;
        loop {
            let needed_samples = self.resampler.input_frames_next() * channels;
            while self.partial_sample_pos < needed_samples {
                if let Some(sample) = self.inner.next() {
                    self.resampler.input_scratch[self.partial_sample_pos] = sample;
                    self.partial_sample_pos += 1;
                } else {
                    self.inner_exhausted = true;
                    // Flush only complete trailing frames accumulated before EOF.
                    self.resampler.staged_samples = self.partial_sample_pos;
                    self.partial_sample_pos = 0;
                    if let Ok(out) = self.resampler.flush_partial()
                        && !out.is_empty()
                    {
                        self.out_cursor = 0;
                        self.out_valid = out.len();
                        return true;
                    }
                    return false;
                }
            }
            self.resampler.staged_samples = self.partial_sample_pos;
            self.partial_sample_pos = 0;
            if let Ok(out) = self.resampler.process_staged_chunk()
                && !out.is_empty()
            {
                self.out_cursor = 0;
                self.out_valid = out.len();
                return true;
            }
        }
    }
}

impl<S> Iterator for ResampledSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.out_cursor < self.out_valid {
                let sample = self.resampler.output_scratch[self.out_cursor];
                self.out_cursor += 1;
                return Some(sample);
            }
            if !self.refill_output_buffer() {
                return None;
            }
        }
    }
}

impl<S> Source for ResampledSource<S>
where
    S: Source<Item = f32>,
{
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.output_sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)?;
        self.resampler.reset();
        self.partial_sample_pos = 0;
        self.out_cursor = 0;
        self.out_valid = 0;
        self.inner_exhausted = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;
    use std::num::{NonZeroU16, NonZeroU32};

    use rodio::buffer::SamplesBuffer;

    use super::*;

    #[test]
    fn off_mode_and_matching_rates_bypass_resampling() {
        assert!(!ResampleQuality::Off.is_enabled());
        assert!(!should_engage_software_resampler(
            ResampleQuality::Off,
            44_100,
            48_000
        ));
        assert!(!should_engage_software_resampler(
            ResampleQuality::High,
            48_000,
            48_000
        ));
        assert!(should_engage_software_resampler(
            ResampleQuality::High,
            44_100,
            48_000
        ));

        assert!(
            AudioResampler::new(ResampleQuality::Off, 44_100, 48_000, 2)
                .unwrap()
                .is_none()
        );
        assert!(
            AudioResampler::new(ResampleQuality::Audiophile, 96_000, 96_000, 2)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn processes_frequency_sweep_without_steady_state_allocations_or_clipping() {
        for quality in [
            ResampleQuality::Fast,
            ResampleQuality::High,
            ResampleQuality::Audiophile,
        ] {
            let mut resampler = AudioResampler::new(quality, 44_100, 96_000, 2)
                .unwrap()
                .expect("mixed rate with enabled quality should initialize resampler");
            let initial_in_ptr = resampler.input_scratch.as_ptr();
            let initial_out_ptr = resampler.output_scratch.as_ptr();
            let initial_caps = resampler.scratch_capacities();

            // 16 chunks of linear sine sweep (200 Hz -> 4 kHz).
            let mut phase = 0.0_f32;
            let mut total_out_samples = 0_usize;
            for chunk_idx in 0..16 {
                let needed_frames = resampler.input_frames_next();
                for frame in 0..needed_frames {
                    let t = (chunk_idx * needed_frames + frame) as f32 / 16_384.0;
                    let freq = 200.0 + t * 3_800.0;
                    phase = (phase + TAU * freq / 44_100.0) % TAU;
                    let sample = 0.5 * phase.sin();
                    resampler.push_interleaved_sample(sample);
                    let full = resampler.push_interleaved_sample(sample);
                    if frame + 1 == needed_frames {
                        assert!(full);
                    }
                }
                let out = resampler.process_staged_chunk().unwrap();
                assert!(!out.is_empty());
                assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 0.75));
                total_out_samples += out.len();
            }

            assert!(total_out_samples > 0);
            // Scratch buffer allocations must remain invariant across steady-state chunks.
            assert_eq!(resampler.input_scratch.as_ptr(), initial_in_ptr);
            assert_eq!(resampler.output_scratch.as_ptr(), initial_out_ptr);
            assert_eq!(resampler.scratch_capacities(), initial_caps);
        }
    }

    #[test]
    fn resampled_source_preserves_sine_frequency_ratio_and_resets_cleanly() {
        let in_rate = 44_100_u32;
        let out_rate = 48_000_u32;
        let tone_hz = 1_000.0_f32;
        let duration_frames = 44_100_usize; // 1.0 second

        let mut samples = Vec::with_capacity(duration_frames * 2);
        for i in 0..duration_frames {
            let s = 0.8 * (TAU * tone_hz * i as f32 / in_rate as f32).sin();
            samples.push(s);
            samples.push(s);
        }

        let buf = SamplesBuffer::new(
            NonZeroU16::new(2).unwrap(),
            NonZeroU32::new(in_rate).unwrap(),
            samples,
        );
        let resampler = AudioResampler::new(ResampleQuality::High, in_rate, out_rate, 2)
            .unwrap()
            .unwrap();
        let src = ResampledSource::new(buf, resampler);
        assert_eq!(src.sample_rate().get(), out_rate);
        assert_eq!(src.channels().get(), 2);

        let resampled: Vec<f32> = src.collect();
        let out_frames = resampled.len() / 2;
        assert!(
            (out_frames as isize - out_rate as isize).unsigned_abs() < 2_500,
            "expected ~{out_rate} frames for 1s @ {out_rate} Hz, got {out_frames}"
        );

        // Estimate tone frequency from steady middle window (frames 12000..24000) via zero-crossings.
        let mut crossings = 0_u32;
        let start = 12_000_usize;
        let end = 24_000_usize;
        for f in start..end {
            let prev = resampled[f * 2];
            let curr = resampled[(f + 1) * 2];
            if prev <= 0.0 && curr > 0.0 {
                crossings += 1;
            }
        }
        let window_secs = (end - start) as f32 / out_rate as f32;
        let measured_hz = crossings as f32 / window_secs;
        assert!(
            (measured_hz - tone_hz).abs() < 15.0,
            "expected ~{tone_hz} Hz sine after resampling, measured {measured_hz} Hz"
        );
    }
}
