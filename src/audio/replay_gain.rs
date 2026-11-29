//! ReplayGain loudness normalization with preamp and clipping prevention.
//!
//! Disabled (`ReplayGainMode::Off`) by default so the original lossless signal
//! passes through untouched unless the user opts in.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::metadata::ReplayGainMetadata;

use super::AudioError;

/// Minimum supported ReplayGain preamp in decibels.
pub const MIN_PREAMP_DB: f32 = -24.0;

/// Maximum supported ReplayGain preamp in decibels.
pub const MAX_PREAMP_DB: f32 = 24.0;

/// ReplayGain operating mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayGainMode {
    /// ReplayGain disabled (original signal preserved).
    #[default]
    Off,
    /// Normalize per-track loudness using `REPLAYGAIN_TRACK_GAIN`.
    Track,
    /// Normalize per-album loudness using `REPLAYGAIN_ALBUM_GAIN` (falls back to track gain).
    Album,
}

impl ReplayGainMode {
    /// Cycles to the next ReplayGain mode (`Off` -> `Track` -> `Album` -> `Off`).
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Track,
            Self::Track => Self::Album,
            Self::Album => Self::Off,
        }
    }
}

impl fmt::Display for ReplayGainMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => write!(f, "Off"),
            Self::Track => write!(f, "Track"),
            Self::Album => write!(f, "Album"),
        }
    }
}

/// ReplayGain configuration controlling mode, preamp, and peak clipping prevention.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayGainConfig {
    /// Active ReplayGain mode (`Off` by default).
    pub mode: ReplayGainMode,
    /// Pre-amplification offset in dB (`-24.0..=24.0`, `0.0` by default).
    pub preamp_db: f32,
    /// Prevent positive gain + peak from exceeding `0 dBFS` (`true` by default).
    pub prevent_clipping: bool,
}

impl Default for ReplayGainConfig {
    fn default() -> Self {
        Self {
            mode: ReplayGainMode::Off,
            preamp_db: 0.0,
            prevent_clipping: true,
        }
    }
}

impl ReplayGainConfig {
    /// Validates the preamp range and returns a normalized copy.
    pub fn validated(self) -> Result<Self, AudioError> {
        let preamp_db = validate_preamp_db(self.preamp_db)?;
        Ok(Self {
            mode: self.mode,
            preamp_db,
            prevent_clipping: self.prevent_clipping,
        })
    }
}

/// Computed ReplayGain adjustment for a track under a [`ReplayGainConfig`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReplayGainResult {
    /// Linear amplitude multiplier (`1.0` when inactive or neutral).
    pub linear_gain: f32,
    /// Effective gain in decibels after preamp and clipping prevention.
    pub applied_db: f32,
    /// `true` if clipping prevention reduced the requested gain.
    pub clipping_prevented: bool,
    /// `true` when ReplayGain is enabled (`mode != ReplayGainMode::Off`).
    pub active: bool,
}

impl Default for ReplayGainResult {
    fn default() -> Self {
        Self {
            linear_gain: 1.0,
            applied_db: 0.0,
            clipping_prevented: false,
            active: false,
        }
    }
}

/// Validates a ReplayGain preamp value in decibels (`-24.0..=24.0`).
pub fn validate_preamp_db(preamp_db: f32) -> Result<f32, AudioError> {
    if !preamp_db.is_finite() {
        return Err(AudioError::InvalidVolume(
            "ReplayGain preamp must be a finite number".to_string(),
        ));
    }
    if !(MIN_PREAMP_DB..=MAX_PREAMP_DB).contains(&preamp_db) {
        return Err(AudioError::InvalidVolume(format!(
            "ReplayGain preamp {preamp_db:.1} dB is out of range ({MIN_PREAMP_DB:.1}..={MAX_PREAMP_DB:.1} dB)"
        )));
    }
    Ok(if preamp_db == 0.0 { 0.0 } else { preamp_db })
}

/// Converts a decibel gain value to a linear amplitude multiplier.
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() {
        return 1.0;
    }
    10.0_f32.powf(db / 20.0)
}

/// Converts a positive linear amplitude multiplier to decibels.
#[inline]
pub fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        return -120.0;
    }
    20.0 * linear.log10()
}

/// Computes the effective linear ReplayGain multiplier for a track.
///
/// When `config.mode == ReplayGainMode::Off`, always returns unity gain (`1.0`)
/// regardless of tags or preamp.
pub fn compute_replay_gain(
    config: &ReplayGainConfig,
    tags: Option<&ReplayGainMetadata>,
) -> ReplayGainResult {
    if config.mode == ReplayGainMode::Off {
        return ReplayGainResult::default();
    }

    let (tag_gain_db, tag_peak) = match (config.mode, tags) {
        (ReplayGainMode::Off, _) => return ReplayGainResult::default(),
        (ReplayGainMode::Track, Some(rg)) => (rg.track_gain_db, rg.track_peak),
        (ReplayGainMode::Album, Some(rg)) => (
            rg.album_gain_db.or(rg.track_gain_db),
            rg.album_peak.or(rg.track_peak),
        ),
        (_, None) => (None, None),
    };

    let preamp = if config.preamp_db.is_finite() {
        config.preamp_db.clamp(MIN_PREAMP_DB, MAX_PREAMP_DB)
    } else {
        0.0
    };

    let base_db = tag_gain_db.unwrap_or(0.0);
    let requested_db = base_db + preamp;
    let desired_linear = db_to_linear(requested_db);

    let mut linear_gain = desired_linear;
    let mut clipping_prevented = false;

    if config.prevent_clipping {
        let max_safe_linear = match tag_peak {
            Some(peak) if peak.is_finite() && peak > 0.0 => 1.0 / peak,
            _ => 1.0,
        };
        if linear_gain > max_safe_linear {
            linear_gain = max_safe_linear;
            clipping_prevented = true;
        }
    }

    if !linear_gain.is_finite() || linear_gain < 0.0 {
        linear_gain = 1.0;
    }

    ReplayGainResult {
        linear_gain,
        applied_db: if clipping_prevented {
            linear_to_db(linear_gain)
        } else {
            requested_db
        },
        clipping_prevented,
        active: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rg() -> ReplayGainMetadata {
        ReplayGainMetadata {
            track_gain_db: Some(-6.0),
            track_peak: Some(0.95),
            album_gain_db: Some(-8.0),
            album_peak: Some(1.0),
        }
    }

    #[test]
    fn disabled_by_default_and_preserves_unity_gain() {
        let cfg = ReplayGainConfig::default();
        assert_eq!(cfg.mode, ReplayGainMode::Off);
        assert_eq!(cfg.preamp_db, 0.0);
        assert!(cfg.prevent_clipping);

        let res = compute_replay_gain(
            &ReplayGainConfig {
                mode: ReplayGainMode::Off,
                preamp_db: 6.0,
                prevent_clipping: true,
            },
            Some(&sample_rg()),
        );
        assert!(!res.active);
        assert_eq!(res.linear_gain, 1.0);
        assert_eq!(res.applied_db, 0.0);
        assert!(!res.clipping_prevented);
    }

    #[test]
    fn applies_track_and_album_gain_with_preamp() {
        let rg = sample_rg();

        let track_cfg = ReplayGainConfig {
            mode: ReplayGainMode::Track,
            preamp_db: 2.0,
            prevent_clipping: true,
        };
        let track_res = compute_replay_gain(&track_cfg, Some(&rg));
        assert!(track_res.active);
        assert!(!track_res.clipping_prevented);
        assert!((track_res.applied_db - (-4.0)).abs() < 1e-4);
        assert!((track_res.linear_gain - db_to_linear(-4.0)).abs() < 1e-5);

        let album_cfg = ReplayGainConfig {
            mode: ReplayGainMode::Album,
            preamp_db: 0.0,
            prevent_clipping: true,
        };
        let album_res = compute_replay_gain(&album_cfg, Some(&rg));
        assert!(album_res.active);
        assert!((album_res.applied_db - (-8.0)).abs() < 1e-4);
        assert!((album_res.linear_gain - db_to_linear(-8.0)).abs() < 1e-5);
    }

    #[test]
    fn prevents_clipping_against_peak_and_allows_unclamped_when_disabled() {
        let rg = ReplayGainMetadata {
            track_gain_db: Some(3.0),
            track_peak: Some(0.90),
            album_gain_db: None,
            album_peak: None,
        };

        let safe_cfg = ReplayGainConfig {
            mode: ReplayGainMode::Track,
            preamp_db: 3.0,
            prevent_clipping: true,
        };
        let safe_res = compute_replay_gain(&safe_cfg, Some(&rg));
        assert!(safe_res.clipping_prevented);
        assert!((safe_res.linear_gain - (1.0 / 0.90)).abs() < 1e-5);

        let unsafe_cfg = ReplayGainConfig {
            mode: ReplayGainMode::Track,
            preamp_db: 3.0,
            prevent_clipping: false,
        };
        let unsafe_res = compute_replay_gain(&unsafe_cfg, Some(&rg));
        assert!(!unsafe_res.clipping_prevented);
        assert!((unsafe_res.linear_gain - db_to_linear(6.0)).abs() < 1e-5);
    }

    #[test]
    fn validates_preamp_bounds() {
        assert!(validate_preamp_db(0.0).is_ok());
        assert!(validate_preamp_db(-24.0).is_ok());
        assert!(validate_preamp_db(24.0).is_ok());
        assert!(validate_preamp_db(25.0).is_err());
        assert!(validate_preamp_db(-25.0).is_err());
        assert!(validate_preamp_db(f32::NAN).is_err());
    }
}
