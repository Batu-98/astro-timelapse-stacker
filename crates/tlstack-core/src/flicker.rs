//! Ramp-preserving anti-flicker.
//!
//! A single pass cannot know the brightness of frames it has not read yet, and queueing
//! full-resolution frames would break the bounded-RAM guarantee. So the sequence is measured
//! first: one scalar per input frame. The scalar series is smoothed with a robust
//! Savitzky-Golay (local parabola) fit in the log domain, which follows a sunset / moonrise ramp and
//! turns an abrupt exposure step into a short ramp, while frame-to-frame jitter is removed.
//! Each frame then receives one gain, applied in place right after decoding, so alignment,
//! stacking and every later stage already see a flicker-free sequence.

use crate::calibration::fast_median;
use crate::image_buf::{BayerImage, DecodedFrame, LinearImage, SkyMask};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Anti-flicker settings (`enabled` + `strength 0.0..=1.0`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlickerConfig {
    pub enabled: bool,
    /// `0.0` leaves the sequence untouched, `1.0` moves every frame onto the smoothed curve.
    pub strength: f32,
    /// Half-width of the smoothing window in frames.
    pub radius_frames: usize,
}

impl Default for FlickerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 1.0,
            radius_frames: 24,
        }
    }
}

impl FlickerConfig {
    pub fn is_active(&self) -> bool {
        self.enabled && self.strength > 0.0 && self.radius_frames > 0
    }
}

/// Lowest brightness treated as a real measurement (below this a frame is effectively black).
const MIN_LUMA: f32 = 1e-6;
/// Gains are limited to one stop either way; anything larger is not flicker.
const MAX_GAIN: f32 = 2.0;
/// Target number of brightness samples per frame.
const TARGET_SAMPLES: usize = 40_000;

/// Robust brightness of one decoded frame: the median Rec.709 luminance over a coarse grid,
/// restricted to the sky when a mask is given. RAW frames are measured on the Bayer mosaic
/// (black level, white level and white balance applied), so no demosaic is needed.
pub fn measure_frame_luma(frame: &DecodedFrame, mask: Option<&SkyMask>) -> f32 {
    let (w, h) = frame.dimensions();
    if w < 2 || h < 2 {
        return MIN_LUMA;
    }
    let step = (((w as usize * h as usize) / TARGET_SAMPLES) as f32)
        .sqrt()
        .ceil()
        .max(1.0) as u32;
    // Even steps keep Bayer sampling on the same 2x2 phase.
    let step = (step + 1) & !1;

    let mut all = Vec::with_capacity(TARGET_SAMPLES + 1024);
    let mut sky = Vec::with_capacity(TARGET_SAMPLES + 1024);
    let mut y = 0;
    while y + 1 < h {
        let mut x = 0;
        while x + 1 < w {
            let luma = match frame {
                DecodedFrame::Bayer(b) => bayer_block_luma(b, x, y),
                DecodedFrame::LinearRgb(img) => {
                    let rgb = img.get_rgb_f32(x, y);
                    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
                }
            };
            all.push(luma);
            if let Some(m) = mask {
                let mx = ((x as f32 + 0.5) / w as f32 * m.width as f32) as u32;
                let my = ((y as f32 + 0.5) / h as f32 * m.height as f32) as u32;
                if m.get(mx.min(m.width - 1), my.min(m.height - 1)) >= 0.5 {
                    sky.push(luma);
                }
            }
            x += step;
        }
        y += step;
    }

    let samples = if sky.len() >= 256 { &mut sky } else { &mut all };
    if samples.is_empty() {
        return MIN_LUMA;
    }
    let median = fast_median(samples);
    if median > MIN_LUMA {
        median
    } else {
        // A nearly black sky: the mean still tracks exposure where the median has hit zero.
        let mean = samples.iter().map(|&v| v as f64).sum::<f64>() / samples.len() as f64;
        (mean as f32).max(MIN_LUMA)
    }
}

/// Luminance of the 2x2 Bayer block whose top-left pixel is `(x, y)`.
fn bayer_block_luma(b: &BayerImage, x: u32, y: u32) -> f32 {
    let mut rgb = [0.0f32; 3];
    let mut greens = 0.0f32;
    for (dx, dy) in [(0u32, 0u32), (1, 0), (0, 1), (1, 1)] {
        let (px, py) = (x + dx, y + dy);
        let phase = crate::image_buf::CfaPattern::phase(px, py);
        let black = b.black_levels[phase];
        let range = (b.white_levels[phase] - black).max(1.0);
        let v = ((b.data[(py as usize) * (b.width as usize) + px as usize] - black) / range)
            .clamp(0.0, 1.0);
        let c = b.cfa.color_at(px, py) as usize;
        if c == 1 {
            greens += 1.0;
        }
        rgb[c] += v * b.wb_multipliers[c];
    }
    if greens > 0.0 {
        rgb[1] /= greens;
    }
    (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).clamp(0.0, 1.0)
}

/// Smooth a positive series with a robust Savitzky-Golay fit (local parabola, half-width
/// `radius`) in the log domain. A parabola follows a curved ramp without lagging it, which a
/// moving average or a local line does not. Near the ends the window is shifted rather than
/// truncated, so the first and last frames are smoothed over as many neighbours as the
/// middle ones.
pub fn smooth_luma_series(values: &[f32], radius: usize) -> Vec<f32> {
    let n = values.len();
    if n < 3 || radius == 0 {
        return values.to_vec();
    }
    let logs: Vec<f64> = values
        .iter()
        .map(|&v| (v.max(MIN_LUMA) as f64).ln())
        .collect();
    let span = (2 * radius + 1).min(n);

    let fit = |weights: Option<&[f64]>| -> Vec<f64> {
        (0..n)
            .map(|i| {
                let lo = i.saturating_sub(radius).min(n - span);
                // Weighted moments of t^k and t^k * y, with t scaled to about [-1, 1].
                let mut m = [0.0f64; 5];
                let mut b = [0.0f64; 3];
                for (j, &yv) in logs.iter().enumerate().skip(lo).take(span) {
                    let wgt = weights.map_or(1.0, |w| w[j]);
                    let t = (j as f64 - i as f64) / radius as f64;
                    let mut p = wgt;
                    for (k, mk) in m.iter_mut().enumerate() {
                        *mk += p;
                        if k < 3 {
                            b[k] += p * yv;
                        }
                        p *= t;
                    }
                }
                if m[0] <= 1e-9 {
                    return logs[i];
                }
                // Value at t = 0 of the least-squares parabola (Cramer's rule), falling back
                // to a line and then to the mean when too few points carry weight.
                let det2 = m[0] * (m[2] * m[4] - m[3] * m[3]) - m[1] * (m[1] * m[4] - m[2] * m[3])
                    + m[2] * (m[1] * m[3] - m[2] * m[2]);
                if det2.abs() > 1e-9 * m[0].powi(3) {
                    return (b[0] * (m[2] * m[4] - m[3] * m[3]) - m[1] * (b[1] * m[4] - m[3] * b[2])
                        + m[2] * (b[1] * m[3] - m[2] * b[2]))
                        / det2;
                }
                let det1 = m[0] * m[2] - m[1] * m[1];
                if det1.abs() > 1e-9 * m[0].powi(2) {
                    (m[2] * b[0] - m[1] * b[1]) / det1
                } else {
                    b[0] / m[0]
                }
            })
            .collect()
    };

    // Pass 1: plain fit. Pass 2: refit with Tukey weights so a lightning flash or a passing
    // headlight does not drag its neighbours.
    let first = fit(None);
    let mut resid: Vec<f32> = logs
        .iter()
        .zip(first.iter())
        .map(|(a, b)| (a - b).abs() as f32)
        .collect();
    let scale = (1.4826 * fast_median(&mut resid) as f64).max(1e-6);
    let cutoff = 4.685 * scale;
    let weights: Vec<f64> = logs
        .iter()
        .zip(first.iter())
        .map(|(a, b)| {
            let u = (a - b) / cutoff;
            if u.abs() >= 1.0 {
                0.0
            } else {
                (1.0 - u * u).powi(2)
            }
        })
        .collect();
    fit(Some(&weights))
        .into_iter()
        .map(|v| v.exp() as f32)
        .collect()
}

/// Per-frame multiplicative gains that move the measured series onto its smoothed curve.
pub fn deflicker_gains(lumas: &[f32], cfg: &FlickerConfig) -> Vec<f32> {
    if !cfg.is_active() {
        return vec![1.0; lumas.len()];
    }
    let strength = cfg.strength.clamp(0.0, 1.0);
    smooth_luma_series(lumas, cfg.radius_frames)
        .iter()
        .zip(lumas.iter())
        .map(|(&target, &measured)| {
            let ratio = target.max(MIN_LUMA) / measured.max(MIN_LUMA);
            ratio.powf(strength).clamp(1.0 / MAX_GAIN, MAX_GAIN)
        })
        .collect()
}

/// Multiply a linear image by `gain` in place (no extra buffer).
pub fn apply_gain_in_place(img: &mut LinearImage, gain: f32) {
    if !gain.is_finite() || (gain - 1.0).abs() < 1e-4 {
        return;
    }
    img.data.par_chunks_mut(1 << 16).for_each(|chunk| {
        for v in chunk {
            *v = (*v as f32 * gain + 0.5).min(65535.0) as u16;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic values in `[-1, 1]`.
    fn jitter(n: usize) -> Vec<f32> {
        let mut seed = 0x9E37_79B9u32;
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0
            })
            .collect()
    }

    fn rms(v: &[f64]) -> f64 {
        (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt()
    }

    #[test]
    fn removes_flicker_and_keeps_the_sunset_ramp() {
        let n = 120;
        let ramp: Vec<f32> = (0..n).map(|i| 0.6 - 0.45 * i as f32 / (n - 1) as f32).collect();
        let noise = jitter(n);
        let measured: Vec<f32> = ramp
            .iter()
            .zip(noise.iter())
            .map(|(r, j)| r * (1.0 + 0.15 * j))
            .collect();
        let gains = deflicker_gains(&measured, &FlickerConfig { enabled: true, ..Default::default() });
        let before: Vec<f64> = measured.iter().zip(&ramp).map(|(m, r)| (m / r).ln() as f64).collect();
        let after: Vec<f64> = measured
            .iter()
            .zip(&gains)
            .zip(&ramp)
            .map(|((m, g), r)| (m * g / r).ln() as f64)
            .collect();
        assert!(rms(&after) < 0.3 * rms(&before), "{} vs {}", rms(&after), rms(&before));
        let corrected_first = measured[0] * gains[0];
        let corrected_last = measured[n - 1] * gains[n - 1];
        let drop = corrected_first / corrected_last;
        let true_drop = ramp[0] / ramp[n - 1];
        assert!((drop / true_drop - 1.0).abs() < 0.08, "ramp changed: {drop} vs {true_drop}");
    }

    #[test]
    fn a_clean_ramp_is_left_alone() {
        let ramp: Vec<f32> = (0..80).map(|i| 0.02 * 1.03f32.powi(i)).collect();
        let gains = deflicker_gains(&ramp, &FlickerConfig { enabled: true, ..Default::default() });
        for g in gains {
            assert!((g - 1.0).abs() < 1e-3, "gain {g}");
        }
    }

    #[test]
    fn a_single_flash_does_not_disturb_its_neighbours() {
        let mut series = vec![0.2f32; 60];
        series[30] = 0.9;
        let gains = deflicker_gains(&series, &FlickerConfig { enabled: true, ..Default::default() });
        assert!((gains[29] - 1.0).abs() < 0.01 && (gains[31] - 1.0).abs() < 0.01);
        assert!(gains[30] < 0.6, "the flash frame itself is pulled down: {}", gains[30]);
    }

    #[test]
    fn an_exposure_step_becomes_a_gradual_ramp() {
        // A +1/3 stop step in the middle of a steady sequence with 2 % jitter.
        let n = 200;
        let step = 2f32.powf(1.0 / 3.0);
        let measured: Vec<f32> = jitter(n)
            .iter()
            .enumerate()
            .map(|(i, j)| 0.2 * if i >= n / 2 { step } else { 1.0 } * (1.0 + 0.02 * j))
            .collect();
        let gains = deflicker_gains(&measured, &FlickerConfig { enabled: true, ..Default::default() });
        let corrected: Vec<f32> = measured.iter().zip(&gains).map(|(m, g)| m * g).collect();
        let max_jump = |v: &[f32]| {
            v.windows(2).map(|p| (p[1] / p[0]).ln().abs()).fold(0.0f32, f32::max)
        };
        let step_ln = step.ln();
        assert!(max_jump(&measured) > 0.8 * step_ln, "the input really has the step");
        assert!(
            max_jump(&corrected) < 0.2 * step_ln,
            "step {step_ln:.3} must be spread out, largest remaining jump {:.3}",
            max_jump(&corrected)
        );
        // Far from the step the level is untouched: both plateaus keep their brightness.
        let level = |v: &[f32], range: std::ops::Range<usize>| {
            v[range.clone()].iter().sum::<f32>() / range.len() as f32
        };
        assert!((level(&corrected, 10..60) / 0.2 - 1.0).abs() < 0.01);
        assert!((level(&corrected, 140..190) / (0.2 * step) - 1.0).abs() < 0.01);
    }

    #[test]
    fn strength_scales_the_correction_and_off_is_identity() {
        let series: Vec<f32> = jitter(50).iter().map(|j| 0.3 * (1.0 + 0.1 * j)).collect();
        let full = deflicker_gains(&series, &FlickerConfig { enabled: true, strength: 1.0, radius_frames: 10 });
        let half = deflicker_gains(&series, &FlickerConfig { enabled: true, strength: 0.5, radius_frames: 10 });
        for (f, h) in full.iter().zip(&half) {
            assert!((h - f.sqrt()).abs() < 1e-4);
        }
        assert!(deflicker_gains(&series, &FlickerConfig::default()).iter().all(|&g| g == 1.0));
    }

    #[test]
    fn frame_luma_follows_exposure_for_rgb_and_bayer() {
        let mut img = LinearImage::new_zeroed(64, 48);
        for (i, px) in img.data.chunks_mut(3).enumerate() {
            let v = 2000 + (i % 7) as u16 * 100;
            px.copy_from_slice(&[v, v, v]);
        }
        let base = measure_frame_luma(&DecodedFrame::LinearRgb(img.clone()), None);
        let mut brighter = img.clone();
        apply_gain_in_place(&mut brighter, 1.5);
        let up = measure_frame_luma(&DecodedFrame::LinearRgb(brighter), None);
        assert!((up / base - 1.5).abs() < 0.01, "{up} / {base}");

        let bayer = |scale: f32| BayerImage {
            width: 64,
            height: 48,
            cfa: crate::image_buf::CfaPattern::Rggb,
            data: (0..64 * 48).map(|i| 600.0 + scale * (1000.0 + (i % 5) as f32 * 20.0)).collect(),
            black_levels: [600.0; 4],
            white_levels: [16383.0; 4],
            wb_multipliers: [2.0, 1.0, 1.5],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        };
        let b1 = measure_frame_luma(&DecodedFrame::Bayer(bayer(1.0)), None);
        let b2 = measure_frame_luma(&DecodedFrame::Bayer(bayer(1.2)), None);
        assert!((b2 / b1 - 1.2).abs() < 0.01, "{b2} / {b1}");
    }
}
