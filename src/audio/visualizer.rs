//! Real-time FFT spectrum analyzer and lock-free audio sample tap.
//!
//! Audio callbacks only write into a pre-allocated lock-free ring buffer when
//! visualization is enabled; all windowing, FFT computation, and frequency
//! binning run asynchronously on the UI/consumer side.

use std::f32::consts::PI;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use super::AudioError;

/// Default FFT window size (must be a power of two).
pub const DEFAULT_FFT_SIZE: usize = 1024;

/// Minimum supported FFT size.
pub const MIN_FFT_SIZE: usize = 256;

/// Maximum supported FFT size / ring buffer capacity.
pub const MAX_FFT_SIZE: usize = 4096;

/// Default number of logarithmic frequency bands displayed.
pub const DEFAULT_BAND_COUNT: usize = 16;

/// Minimum allowed frequency band count.
pub const MIN_BAND_COUNT: usize = 8;

/// Maximum allowed frequency band count.
pub const MAX_BAND_COUNT: usize = 64;

/// Default temporal smoothing factor (`0.0..=0.95`).
pub const DEFAULT_SMOOTHING: f32 = 0.65;

/// Visual rendering style for the terminal spectrum visualizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualizerStyle {
    /// Vertical Unicode block bars (`▁▂▃▄▅▆▇█`).
    #[default]
    Bars,
    /// Minimalist dot/peak meter (`·∙•●`).
    Dots,
}

impl fmt::Display for VisualizerStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bars => write!(f, "Bars"),
            Self::Dots => write!(f, "Dots"),
        }
    }
}

/// Configuration for the FFT spectrum visualizer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualizerConfig {
    /// Whether real-time spectrum analysis is enabled.
    pub enabled: bool,
    /// Number of logarithmic frequency bands (`8..=64`).
    pub band_count: usize,
    /// FFT window size (power of two in `256..=4096`).
    pub fft_size: usize,
    /// Temporal smoothing factor (`0.0..=0.95`).
    pub smoothing: f32,
    /// Visual rendering style.
    pub style: VisualizerStyle,
}

impl Default for VisualizerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            band_count: DEFAULT_BAND_COUNT,
            fft_size: DEFAULT_FFT_SIZE,
            smoothing: DEFAULT_SMOOTHING,
            style: VisualizerStyle::Bars,
        }
    }
}

impl VisualizerConfig {
    /// Validates visualizer parameters and returns a normalized copy.
    pub fn validated(self) -> Result<Self, AudioError> {
        if !(MIN_BAND_COUNT..=MAX_BAND_COUNT).contains(&self.band_count) {
            return Err(AudioError::InvalidVolume(format!(
                "visualizer band_count {} must be in {MIN_BAND_COUNT}..={MAX_BAND_COUNT}",
                self.band_count
            )));
        }
        if !(MIN_FFT_SIZE..=MAX_FFT_SIZE).contains(&self.fft_size)
            || !self.fft_size.is_power_of_two()
        {
            return Err(AudioError::InvalidVolume(format!(
                "visualizer fft_size {} must be a power of two in {MIN_FFT_SIZE}..={MAX_FFT_SIZE}",
                self.fft_size
            )));
        }
        if !self.smoothing.is_finite() || !(0.0..=0.95).contains(&self.smoothing) {
            return Err(AudioError::InvalidVolume(format!(
                "visualizer smoothing {:.2} must be in 0.00..=0.95",
                self.smoothing
            )));
        }
        Ok(self)
    }
}

/// Lock-free ring buffer capturing recent mono-mixed PCM samples from the audio path.
///
/// Pre-allocated once so `push_sample` performs zero allocations and zero locks.
#[derive(Debug)]
pub struct AudioSampleTap {
    buffer: Vec<AtomicU32>,
    mask: usize,
    write_index: AtomicUsize,
    sample_rate: AtomicU32,
    enabled: AtomicBool,
}

impl Default for AudioSampleTap {
    fn default() -> Self {
        Self::new(true)
    }
}

impl AudioSampleTap {
    /// Creates a new lock-free sample tap with [`MAX_FFT_SIZE`] capacity.
    pub fn new(enabled: bool) -> Self {
        let mut buffer = Vec::with_capacity(MAX_FFT_SIZE);
        for _ in 0..MAX_FFT_SIZE {
            buffer.push(AtomicU32::new(0.0_f32.to_bits()));
        }
        Self {
            buffer,
            mask: MAX_FFT_SIZE - 1,
            write_index: AtomicUsize::new(0),
            sample_rate: AtomicU32::new(44_100),
            enabled: AtomicBool::new(enabled),
        }
    }

    /// Enables or disables sample capture on the audio path.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns whether sample capture is currently enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Updates the sample rate associated with captured samples.
    pub fn set_sample_rate(&self, sample_rate: u32) {
        if sample_rate > 0 {
            self.sample_rate.store(sample_rate, Ordering::Relaxed);
        }
    }

    /// Pushes a single PCM sample into the ring buffer when enabled.
    #[inline]
    pub fn push_sample(&self, sample: f32) {
        if !self.is_enabled() {
            return;
        }
        let clean = if sample.is_finite() { sample } else { 0.0 };
        let idx = self.write_index.fetch_add(1, Ordering::Relaxed) & self.mask;
        self.buffer[idx].store(clean.to_bits(), Ordering::Relaxed);
    }

    /// Copies the most recent `out.len()` samples into `out` and returns the sample rate.
    pub fn read_recent(&self, out: &mut [f32]) -> u32 {
        let count = out.len().min(self.buffer.len());
        let end = self.write_index.load(Ordering::Relaxed);
        let start = end.wrapping_sub(count);
        for (i, dst) in out.iter_mut().take(count).enumerate() {
            let idx = start.wrapping_add(i) & self.mask;
            let val = f32::from_bits(self.buffer[idx].load(Ordering::Relaxed));
            *dst = if val.is_finite() { val } else { 0.0 };
        }
        self.sample_rate.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Complex32 {
    re: f32,
    im: f32,
}

impl Complex32 {
    #[inline]
    fn norm_sqr(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

/// Reusable FFT spectrum analyzer with pre-allocated scratch buffers.
#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumAnalyzer {
    fft_size: usize,
    hann_window: Vec<f32>,
    sample_scratch: Vec<f32>,
    fft_buf: Vec<Complex32>,
    bands: Vec<f32>,
    cached_sample_rate: u32,
    cached_band_count: usize,
    cached_bin_bounds: Vec<(usize, usize)>,
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new(DEFAULT_FFT_SIZE, DEFAULT_BAND_COUNT)
    }
}

impl SpectrumAnalyzer {
    /// Creates a new [`SpectrumAnalyzer`] with pre-allocated scratch buffers.
    pub fn new(fft_size: usize, band_count: usize) -> Self {
        let clean_fft =
            if fft_size.is_power_of_two() && (MIN_FFT_SIZE..=MAX_FFT_SIZE).contains(&fft_size) {
                fft_size
            } else {
                DEFAULT_FFT_SIZE
            };
        let clean_bands = band_count.clamp(MIN_BAND_COUNT, MAX_BAND_COUNT);
        Self {
            fft_size: clean_fft,
            hann_window: build_hann_window(clean_fft),
            sample_scratch: vec![0.0; clean_fft],
            fft_buf: vec![Complex32::default(); clean_fft],
            bands: vec![0.0; clean_bands],
            cached_sample_rate: 0,
            cached_band_count: 0,
            cached_bin_bounds: Vec::with_capacity(clean_bands),
        }
    }

    /// Returns the most recently computed normalized `[0.0, 1.0]` frequency bands.
    pub fn bands(&self) -> &[f32] {
        &self.bands
    }

    /// Clears all smoothed band magnitudes to zero.
    pub fn clear(&mut self) {
        self.bands.fill(0.0);
    }

    /// Reads recent samples from `tap` and computes smoothed logarithmic frequency bands
    /// without allocating heap memory during steady-state frames.
    pub fn analyze_from_tap(&mut self, tap: &AudioSampleTap, config: &VisualizerConfig) -> &[f32] {
        if !config.enabled {
            self.clear();
            return &self.bands;
        }
        self.ensure_capacity(config.fft_size, config.band_count);
        let sample_rate = tap.read_recent(&mut self.sample_scratch[..self.fft_size]);
        Self::analyze_fields(
            self.fft_size,
            &self.hann_window,
            &self.sample_scratch[..self.fft_size],
            &mut self.fft_buf,
            &mut self.bands,
            &mut self.cached_sample_rate,
            &mut self.cached_band_count,
            &mut self.cached_bin_bounds,
            sample_rate,
            config.band_count,
            config.smoothing,
        )
    }

    /// Computes smoothed logarithmic frequency bands directly from a PCM sample slice.
    pub fn analyze_slice(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        band_count: usize,
        smoothing: f32,
    ) -> &[f32] {
        self.ensure_capacity(self.fft_size, band_count);
        Self::analyze_fields(
            self.fft_size,
            &self.hann_window,
            samples,
            &mut self.fft_buf,
            &mut self.bands,
            &mut self.cached_sample_rate,
            &mut self.cached_band_count,
            &mut self.cached_bin_bounds,
            sample_rate,
            band_count,
            smoothing,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn analyze_fields<'a>(
        fft_size: usize,
        hann_window: &[f32],
        samples: &[f32],
        fft_buf: &mut [Complex32],
        bands: &'a mut Vec<f32>,
        cached_sample_rate: &mut u32,
        cached_band_count: &mut usize,
        cached_bin_bounds: &mut Vec<(usize, usize)>,
        sample_rate: u32,
        band_count: usize,
        smoothing: f32,
    ) -> &'a [f32] {
        let target_bands = band_count.clamp(MIN_BAND_COUNT, MAX_BAND_COUNT);
        if bands.len() != target_bands {
            bands.resize(target_bands, 0.0);
        }

        if samples.is_empty() || sample_rate == 0 {
            bands.fill(0.0);
            return bands;
        }

        for i in 0..fft_size {
            let s = samples.get(i).copied().unwrap_or(0.0);
            let clean = if s.is_finite() { s } else { 0.0 };
            fft_buf[i] = Complex32 {
                re: clean * hann_window[i],
                im: 0.0,
            };
        }

        fft_radix2(fft_buf);

        if *cached_sample_rate != sample_rate || *cached_band_count != target_bands {
            compute_bin_bounds(fft_size, sample_rate, target_bands, cached_bin_bounds);
            *cached_sample_rate = sample_rate;
            *cached_band_count = target_bands;
        }

        let smooth = smoothing.clamp(0.0, 0.95);
        let scale_norm = (fft_size as f32) * 0.25;

        for (band_out, &(bin_lo, bin_hi)) in bands.iter_mut().zip(cached_bin_bounds.iter()) {
            let mut peak_sqr = 0.0_f32;
            for &c in &fft_buf[bin_lo..=bin_hi] {
                let mag_sqr = c.norm_sqr();
                if mag_sqr > peak_sqr {
                    peak_sqr = mag_sqr;
                }
            }
            let peak = peak_sqr.sqrt() / scale_norm;

            // Convert magnitude to perceptual dB scale (-60 dB..0 dB -> 0.0..1.0)
            let db = if peak > 1e-6 {
                20.0 * peak.log10()
            } else {
                -60.0
            };
            let normalized = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
            *band_out = (*band_out * smooth) + (normalized * (1.0 - smooth));
        }

        bands
    }

    fn ensure_capacity(&mut self, fft_size: usize, band_count: usize) {
        let clean_fft =
            if fft_size.is_power_of_two() && (MIN_FFT_SIZE..=MAX_FFT_SIZE).contains(&fft_size) {
                fft_size
            } else {
                DEFAULT_FFT_SIZE
            };
        if self.fft_size != clean_fft {
            self.fft_size = clean_fft;
            self.hann_window = build_hann_window(clean_fft);
            self.sample_scratch.resize(clean_fft, 0.0);
            self.fft_buf.resize(clean_fft, Complex32::default());
            self.cached_sample_rate = 0;
            self.cached_band_count = 0;
        }
        let clean_bands = band_count.clamp(MIN_BAND_COUNT, MAX_BAND_COUNT);
        if self.bands.len() != clean_bands {
            self.bands.resize(clean_bands, 0.0);
        }
    }
}

fn compute_bin_bounds(
    fft_size: usize,
    sample_rate: u32,
    target_bands: usize,
    out: &mut Vec<(usize, usize)>,
) {
    out.clear();
    let nyquist = (sample_rate as f32) * 0.5;
    let min_hz = 25.0_f32.min(nyquist * 0.5);
    let max_hz = 16_000.0_f32.min(nyquist);
    let ratio = max_hz / min_hz;
    let half_bins = fft_size / 2;

    for band_idx in 0..target_bands {
        let t0 = band_idx as f32 / target_bands as f32;
        let t1 = (band_idx + 1) as f32 / target_bands as f32;
        let f_lo = min_hz * ratio.powf(t0);
        let f_hi = min_hz * ratio.powf(t1);

        let bin_lo = ((f_lo * fft_size as f32) / sample_rate as f32)
            .floor()
            .clamp(1.0, (half_bins - 1) as f32) as usize;
        let bin_hi = ((f_hi * fft_size as f32) / sample_rate as f32)
            .ceil()
            .clamp(bin_lo as f32, (half_bins - 1) as f32) as usize;
        out.push((bin_lo, bin_hi));
    }
}

/// Formats normalized `[0.0, 1.0]` spectrum bands into a compact Unicode meter string.
pub fn render_spectrum_string(bands: &[f32], style: VisualizerStyle) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    const DOTS: [char; 4] = ['·', '∙', '•', '●'];

    let mut out = String::with_capacity(bands.len() * 2);
    for (idx, &val) in bands.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let clamped = if val.is_finite() {
            val.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match style {
            VisualizerStyle::Bars => {
                let level = (clamped * 7.0).round() as usize;
                out.push(BARS[level.min(7)]);
            }
            VisualizerStyle::Dots => {
                let level = (clamped * 3.0).round() as usize;
                out.push(DOTS[level.min(3)]);
            }
        }
    }
    out
}

fn build_hann_window(n: usize) -> Vec<f32> {
    if n <= 1 {
        return vec![1.0; n];
    }
    (0..n)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (n - 1) as f32).cos()))
        .collect()
}

/// In-place iterative Cooley-Tukey radix-2 FFT.
fn fft_radix2(buf: &mut [Complex32]) {
    let n = buf.len();
    if n <= 1 || !n.is_power_of_two() {
        return;
    }

    // Bit-reversal permutation
    let mut j = 0_usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            buf.swap(i, j);
        }
    }

    let mut len = 2_usize;
    while len <= n {
        let half = len / 2;
        let angle = -2.0 * PI / len as f32;
        let w_len = Complex32 {
            re: angle.cos(),
            im: angle.sin(),
        };
        for start in (0..n).step_by(len) {
            let mut w = Complex32 { re: 1.0, im: 0.0 };
            for offset in 0..half {
                let u = buf[start + offset];
                let t_raw = buf[start + offset + half];
                let v = Complex32 {
                    re: t_raw.re * w.re - t_raw.im * w.im,
                    im: t_raw.re * w.im + t_raw.im * w.re,
                };
                buf[start + offset] = Complex32 {
                    re: u.re + v.re,
                    im: u.im + v.im,
                };
                buf[start + offset + half] = Complex32 {
                    re: u.re - v.re,
                    im: u.im - v.im,
                };
                w = Complex32 {
                    re: w.re * w_len.re - w.im * w_len.im,
                    im: w.re * w_len.im + w.im * w_len.re,
                };
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_tap_captures_ring_samples_and_skips_when_disabled() {
        let tap = AudioSampleTap::new(true);
        tap.set_sample_rate(48_000);
        for i in 0..16 {
            tap.push_sample(i as f32 * 0.05);
        }
        let mut out = [0.0_f32; 4];
        let sr = tap.read_recent(&mut out);
        assert_eq!(sr, 48_000);
        assert!((out[0] - 0.60).abs() < 1e-5);
        assert!((out[3] - 0.75).abs() < 1e-5);

        tap.set_enabled(false);
        tap.push_sample(0.99);
        let mut out2 = [0.0_f32; 4];
        tap.read_recent(&mut out2);
        assert_eq!(out2, out);
    }

    #[test]
    fn fft_analyzer_detects_sine_peak_and_renders_bars() {
        let sample_rate = 48_000;
        let n = 1024;
        let freq = 1000.0_f32;
        let samples: Vec<f32> = (0..n)
            .map(|i| 0.8 * (2.0 * PI * freq * i as f32 / sample_rate as f32).sin())
            .collect();

        let mut analyzer = SpectrumAnalyzer::new(n, 16);
        let bands = analyzer.analyze_slice(&samples, sample_rate, 16, 0.0);
        assert_eq!(bands.len(), 16);
        let max_idx = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap();
        assert!((7..=10).contains(&max_idx), "1kHz peak at band {max_idx}");
        assert!(bands[max_idx] > 0.7);
        assert!(bands[0] < 0.25);

        let bar_str = render_spectrum_string(bands, VisualizerStyle::Bars);
        assert!(!bar_str.is_empty());
    }

    #[test]
    fn validates_visualizer_configuration() {
        assert!(VisualizerConfig::default().validated().is_ok());
        assert!(
            VisualizerConfig {
                band_count: 2,
                ..VisualizerConfig::default()
            }
            .validated()
            .is_err()
        );
        assert!(
            VisualizerConfig {
                fft_size: 1000,
                ..VisualizerConfig::default()
            }
            .validated()
            .is_err()
        );
        assert!(
            VisualizerConfig {
                smoothing: 1.5,
                ..VisualizerConfig::default()
            }
            .validated()
            .is_err()
        );
    }

    #[test]
    fn analyzer_caches_bin_bounds_and_reuses_buffers_without_reallocation() {
        let tap = AudioSampleTap::new(true);
        tap.set_sample_rate(48_000);
        for i in 0..2048 {
            tap.push_sample((2.0 * PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5);
        }

        let cfg = VisualizerConfig {
            enabled: true,
            band_count: 24,
            fft_size: 1024,
            smoothing: 0.4,
            style: VisualizerStyle::Bars,
        };

        let mut analyzer = SpectrumAnalyzer::new(cfg.fft_size, cfg.band_count);
        assert_eq!(analyzer.analyze_from_tap(&tap, &cfg).len(), 24);
        let scratch_ptr = analyzer.sample_scratch.as_ptr();
        let fft_ptr = analyzer.fft_buf.as_ptr();
        let bands_ptr = analyzer.bands.as_ptr();
        let bounds_ptr = analyzer.cached_bin_bounds.as_ptr();
        assert_eq!(analyzer.cached_sample_rate, 48_000);
        assert_eq!(analyzer.cached_band_count, 24);
        assert_eq!(analyzer.cached_bin_bounds.len(), 24);

        for _ in 0..200 {
            let out = analyzer.analyze_from_tap(&tap, &cfg);
            assert_eq!(out.len(), 24);
        }

        // Underlying heap buffers remain identical across hundreds of frames (0 steady-state allocs).
        assert_eq!(analyzer.sample_scratch.as_ptr(), scratch_ptr);
        assert_eq!(analyzer.fft_buf.as_ptr(), fft_ptr);
        assert_eq!(analyzer.bands.as_ptr(), bands_ptr);
        assert_eq!(analyzer.cached_bin_bounds.as_ptr(), bounds_ptr);
    }
}
