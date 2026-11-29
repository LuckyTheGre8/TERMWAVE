//! Configurable 10-band graphic equalizer with presets and real-time-safe biquad DSP.
//!
//! Disabled (`enabled = false`, `Flat` preset) by default so the original
//! lossless signal passes through bit-for-bit until the user enables it.

use std::f64::consts::{PI, SQRT_2};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::AudioError;

/// Number of frequency bands in the Termwave graphic equalizer.
pub const EQ_BAND_COUNT: usize = 10;

/// Standard ISO 10-band center frequencies in Hz.
pub const EQ_BAND_FREQUENCIES_HZ: [f32; EQ_BAND_COUNT] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Human-readable labels for each equalizer frequency band.
pub const EQ_BAND_LABELS: [&str; EQ_BAND_COUNT] = [
    "31 Hz", "62 Hz", "125 Hz", "250 Hz", "500 Hz", "1 kHz", "2 kHz", "4 kHz", "8 kHz", "16 kHz",
];

/// Minimum allowed gain per band in dB.
pub const MIN_EQ_GAIN_DB: f32 = -12.0;

/// Maximum allowed gain per band in dB.
pub const MAX_EQ_GAIN_DB: f32 = 12.0;

/// Default Q factor for octave-spaced 10-band peaking filters.
const DEFAULT_PEAKING_Q: f64 = SQRT_2;

/// Built-in and custom equalizer presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqualizerPreset {
    /// Neutral flat response (`0.0 dB` across all bands).
    #[default]
    Flat,
    /// Emphasized lows and highs for rock music.
    Rock,
    /// Warm midrange with gentle bass and treble lift.
    Jazz,
    /// Balanced acoustic clarity with subtle bass and air.
    Classical,
    /// Crisp vocals and punchy mid-bass for pop music.
    Pop,
    /// Low-end reinforcement for sub-bass and bass frequencies.
    BassBoost,
    /// Presence boost for speech and vocals.
    Vocal,
    /// User-customized per-band gains.
    Custom,
}

impl EqualizerPreset {
    /// Returns all built-in presets (excluding [`Self::Custom`]).
    pub const fn built_in() -> &'static [Self] {
        &[
            Self::Flat,
            Self::Rock,
            Self::Jazz,
            Self::Classical,
            Self::Pop,
            Self::BassBoost,
            Self::Vocal,
        ]
    }

    /// Returns the 10-band gain curve in dB for this preset.
    pub const fn gains_db(self) -> [f32; EQ_BAND_COUNT] {
        match self {
            Self::Flat | Self::Custom => [0.0; EQ_BAND_COUNT],
            Self::Rock => [4.5, 3.5, 2.0, 0.5, -1.0, -0.5, 1.5, 3.0, 4.0, 4.5],
            Self::Jazz => [2.5, 1.5, 0.5, 1.5, 2.5, 2.0, 1.0, 1.5, 2.5, 2.0],
            Self::Classical => [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.5, 3.0],
            Self::Pop => [-1.0, 1.0, 3.0, 3.5, 2.0, 0.0, -1.0, 1.0, 2.5, 3.0],
            Self::BassBoost => [6.0, 5.0, 3.5, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::Vocal => [-2.0, -1.5, 0.0, 2.0, 4.0, 4.5, 3.5, 1.5, 0.0, -1.0],
        }
    }

    /// Cycles to the next built-in preset.
    pub fn next(self) -> Self {
        match self {
            Self::Flat => Self::Rock,
            Self::Rock => Self::Jazz,
            Self::Jazz => Self::Classical,
            Self::Classical => Self::Pop,
            Self::Pop => Self::BassBoost,
            Self::BassBoost => Self::Vocal,
            Self::Vocal | Self::Custom => Self::Flat,
        }
    }
}

impl fmt::Display for EqualizerPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flat => write!(f, "Flat"),
            Self::Rock => write!(f, "Rock"),
            Self::Jazz => write!(f, "Jazz"),
            Self::Classical => write!(f, "Classical"),
            Self::Pop => write!(f, "Pop"),
            Self::BassBoost => write!(f, "Bass Boost"),
            Self::Vocal => write!(f, "Vocal"),
            Self::Custom => write!(f, "Custom"),
        }
    }
}

/// Validates a single equalizer band gain in decibels (`-12.0..=12.0`).
pub fn validate_band_gain_db(gain_db: f32) -> Result<f32, AudioError> {
    if !gain_db.is_finite() {
        return Err(AudioError::InvalidVolume(
            "equalizer band gain must be a finite number".to_string(),
        ));
    }
    if !(MIN_EQ_GAIN_DB..=MAX_EQ_GAIN_DB).contains(&gain_db) {
        return Err(AudioError::InvalidVolume(format!(
            "equalizer band gain {gain_db:.1} dB is out of range ({MIN_EQ_GAIN_DB:.1}..={MAX_EQ_GAIN_DB:.1} dB)"
        )));
    }
    Ok(if gain_db == 0.0 { 0.0 } else { gain_db })
}

/// Configurable 10-band equalizer settings (`enabled = false`, `Flat` by default).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerConfig {
    /// Whether equalization is active (`false` by default to preserve original signal).
    pub enabled: bool,
    /// Active preset name (`Flat` by default).
    pub preset: EqualizerPreset,
    /// Gain in decibels for each of the 10 ISO frequency bands (`-12.0..=12.0`).
    pub band_gains_db: [f32; EQ_BAND_COUNT],
}

impl Default for EqualizerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: EqualizerPreset::Flat,
            band_gains_db: [0.0; EQ_BAND_COUNT],
        }
    }
}

impl EqualizerConfig {
    /// Builds an [`EqualizerConfig`] initialized from a built-in [`EqualizerPreset`].
    pub fn from_preset(preset: EqualizerPreset, enabled: bool) -> Self {
        Self {
            enabled,
            preset,
            band_gains_db: preset.gains_db(),
        }
    }

    /// Returns `true` when the equalizer is disabled or all bands are neutral (`0 dB`).
    pub fn is_neutral(&self) -> bool {
        !self.enabled
            || self
                .band_gains_db
                .iter()
                .all(|gain| !gain.is_finite() || gain.abs() <= 1e-4)
    }

    /// Updates a single band gain (`0..EQ_BAND_COUNT`), marking the preset as `Custom`
    /// (or `Flat` if all bands become `0.0 dB`).
    pub fn set_band_gain(&mut self, band_index: usize, gain_db: f32) -> Result<f32, AudioError> {
        if band_index >= EQ_BAND_COUNT {
            return Err(AudioError::InvalidVolume(format!(
                "equalizer band index {band_index} out of range (0..{EQ_BAND_COUNT})"
            )));
        }
        let validated = validate_band_gain_db(gain_db)?;
        self.band_gains_db[band_index] = validated;
        self.preset = if self.band_gains_db.iter().all(|g| g.abs() <= 1e-4) {
            EqualizerPreset::Flat
        } else {
            EqualizerPreset::Custom
        };
        Ok(validated)
    }

    /// Validates all band gains and returns a normalized copy.
    pub fn validated(mut self) -> Result<Self, AudioError> {
        for gain in &mut self.band_gains_db {
            *gain = validate_band_gain_db(*gain)?;
        }
        Ok(self)
    }
}

/// Direct Form II Transposed biquad coefficients normalized by `a0`.
#[derive(Debug, Clone, Copy)]
struct BiquadCoeffs {
    active: bool,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    const BYPASS: Self = Self {
        active: false,
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Computes RBJ Audio EQ Cookbook peaking EQ coefficients.
    fn peaking(sample_rate: u32, center_hz: f32, gain_db: f32) -> Self {
        if sample_rate == 0
            || !gain_db.is_finite()
            || gain_db.abs() <= 1e-4
            || f64::from(center_hz) >= f64::from(sample_rate) * 0.475
        {
            return Self::BYPASS;
        }

        let fs = f64::from(sample_rate);
        let f0 = f64::from(center_hz);
        let a = 10.0_f64.powf(f64::from(gain_db) / 40.0);
        let w0 = 2.0 * PI * f0 / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * DEFAULT_PEAKING_Q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        if a0.abs() < 1e-12 {
            return Self::BYPASS;
        }

        Self {
            active: true,
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
        }
    }
}

/// Per-band filter delay state.
#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, c: &BiquadCoeffs, input: f32) -> f32 {
        let out = c.b0 * input + self.z1;
        let z1_next = c.b1 * input - c.a1 * out + self.z2;
        let z2_next = c.b2 * input - c.a2 * out;
        if !out.is_finite() || !z1_next.is_finite() || !z2_next.is_finite() {
            self.z1 = 0.0;
            self.z2 = 0.0;
            return input;
        }
        self.z1 = z1_next;
        self.z2 = z2_next;
        out
    }
}

/// Multi-channel 10-band equalizer processor for real-time audio rendering.
///
/// Pre-allocates per-channel filter state on construction so `process_sample`
/// performs zero heap allocations on the audio thread.
#[derive(Debug, Clone)]
pub struct EqualizerProcessor {
    sample_rate: u32,
    config: EqualizerConfig,
    bypass: bool,
    coeffs: [BiquadCoeffs; EQ_BAND_COUNT],
    states: Vec<[BiquadState; EQ_BAND_COUNT]>,
}

impl EqualizerProcessor {
    /// Creates a new processor for the given `sample_rate`, `channels`, and `config`.
    pub fn new(sample_rate: u32, channels: usize, config: EqualizerConfig) -> Self {
        let mut proc = Self {
            sample_rate,
            config,
            bypass: config.is_neutral(),
            coeffs: [BiquadCoeffs::BYPASS; EQ_BAND_COUNT],
            states: vec![[BiquadState::default(); EQ_BAND_COUNT]; channels.max(1)],
        };
        proc.recompute_coefficients();
        proc
    }

    /// Updates the equalizer configuration without reallocating per-channel filter states.
    pub fn update_config(&mut self, config: EqualizerConfig) {
        self.config = config;
        self.bypass = config.is_neutral();
        self.recompute_coefficients();
        if self.bypass {
            self.reset();
        }
    }

    /// Clears all internal filter delay state.
    pub fn reset(&mut self) {
        for ch_states in &mut self.states {
            *ch_states = [BiquadState::default(); EQ_BAND_COUNT];
        }
    }

    /// Processes a single PCM sample for `channel_index`.
    ///
    /// When disabled or neutral, returns `sample` untouched.
    #[inline]
    pub fn process_sample(&mut self, channel_index: usize, sample: f32) -> f32 {
        if !sample.is_finite() {
            self.reset();
            return 0.0;
        }
        if self.bypass {
            return sample;
        }
        let Some(ch_states) = self.states.get_mut(channel_index) else {
            return sample;
        };

        let mut x = sample;
        for (coeff, state) in self.coeffs.iter().zip(ch_states.iter_mut()) {
            if coeff.active {
                x = state.process(coeff, x);
            }
        }
        x
    }

    fn recompute_coefficients(&mut self) {
        if self.bypass {
            self.coeffs = [BiquadCoeffs::BYPASS; EQ_BAND_COUNT];
            return;
        }
        for (idx, (&freq, &gain_db)) in EQ_BAND_FREQUENCIES_HZ
            .iter()
            .zip(self.config.band_gains_db.iter())
            .enumerate()
        {
            self.coeffs[idx] = BiquadCoeffs::peaking(self.sample_rate, freq, gain_db);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_and_disabled_by_default_preserves_signal_exactly() {
        let cfg = EqualizerConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.preset, EqualizerPreset::Flat);
        assert!(cfg.is_neutral());

        let mut proc = EqualizerProcessor::new(48_000, 2, cfg);
        for sample in [-1.0_f32, -0.375, 0.0, 0.123_456, 0.999] {
            assert_eq!(proc.process_sample(0, sample), sample);
            assert_eq!(proc.process_sample(1, sample), sample);
        }
    }

    #[test]
    fn validates_band_gains_and_preset_transitions() {
        let mut cfg = EqualizerConfig::from_preset(EqualizerPreset::Rock, true);
        assert!(cfg.enabled);
        assert!(!cfg.is_neutral());
        assert_eq!(cfg.preset, EqualizerPreset::Rock);

        cfg.set_band_gain(0, 6.0).unwrap();
        assert_eq!(cfg.preset, EqualizerPreset::Custom);
        assert!(cfg.set_band_gain(EQ_BAND_COUNT, 0.0).is_err());
        assert!(validate_band_gain_db(13.0).is_err());
        assert!(validate_band_gain_db(-13.0).is_err());
        assert!(validate_band_gain_db(f32::NAN).is_err());
    }

    #[test]
    fn biquad_processing_remains_stable_across_long_sweeps_and_sample_rates() {
        for &sample_rate in &[44_100, 48_000, 96_000, 192_000] {
            let mut cfg = EqualizerConfig::from_preset(EqualizerPreset::BassBoost, true);
            cfg.set_band_gain(9, 12.0).unwrap();
            let mut proc = EqualizerProcessor::new(sample_rate, 2, cfg);

            for i in 0..8_192 {
                let phase = (i as f32) * 0.07;
                let input = 0.5 * phase.sin();
                let out_l = proc.process_sample(0, input);
                let out_r = proc.process_sample(1, -input);
                assert!(out_l.is_finite() && out_l.abs() < 4.0);
                assert!(out_r.is_finite() && out_r.abs() < 4.0);
            }
        }
    }
}
