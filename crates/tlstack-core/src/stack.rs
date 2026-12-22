use crate::align::StarTransform;
use crate::calibration::fast_median;
use crate::image_buf::{float_to_u16, LinearImage, SkyMask};
use crate::warp::sample_warped_sky;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

/// Pixel stacking / outlier-rejection strategy.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum StackMode {
    /// Pure arithmetic mean (maximum SNR gain sqrt(N), fastest).
    Mean,
    /// Per-channel median (strongly rejects trails for N >= 3, slightly lower SNR than mean).
    Median,
    /// Robust Kappa-Sigma clipping using MAD (best balance of SNR and airplane/satellite trail removal).
    KappaSigma { kappa: f32 },
}

impl Default for StackMode {
    fn default() -> Self {
        Self::KappaSigma { kappa: 2.5 }
    }
}

/// How the foreground (ground) region is handled when a Sky Mask is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroundMode {
    /// Stack unaligned frames over the same sliding window (reduces ground noise by sqrt(N) while preserving light changes).
    #[default]
    WindowStack,
    /// Keep the exact center reference frame for the ground (ideal when foreground trees/grass sway in wind).
    ReferenceOnly,
    /// Ignore sky mask and align/stack the entire image as sky.
    AllSky,
}

/// Parameters controlling tiled stacking and horizon blending.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct StackParams {
    pub mode: StackMode,
    pub ground_mode: GroundMode,
    /// When N == 2 (only two valid samples), suppress sudden extreme bright streaks (satellites/planes)
    /// present in only one frame while leaving aligned stars untouched.
    pub bright_outlier_guard_n2: bool,
    /// Match per-window sky median brightness across neighbor frames so twilight/moonlight transitions
    /// do not trigger false rejections in Kappa-Sigma clipping.
    pub normalize_sky_brightness: bool,
}

impl Default for StackParams {
    fn default() -> Self {
        Self {
            mode: StackMode::default(),
            ground_mode: GroundMode::WindowStack,
            bright_outlier_guard_n2: true,
            normalize_sky_brightness: true,
        }
    }
}

/// Stack a window of frames around `ref_idx` using tiled L2-cache-friendly `f32` accumulation.
///
/// - `frames`: slice of `N` linear frames in the current window
/// - `transforms`: backward `StarTransform` (ref -> frame_k) for each frame in `frames`
/// - `ref_idx`: index inside `frames` of the center reference frame
/// - `sky_mask`: optional feathered `SkyMask` (same dimensions as frames)
pub fn stack_window(
    frames: &[&LinearImage],
    transforms: &[StarTransform],
    ref_idx: usize,
    sky_mask: Option<&SkyMask>,
    params: &StackParams,
) -> LinearImage {
    stack_window_cancellable(frames, transforms, ref_idx, sky_mask, params, None)
        .expect("a stack without a cancel flag always finishes")
}

/// [`stack_window`] that stops early and returns `None` once `cancel` is set.
pub(crate) fn stack_window_cancellable(
    frames: &[&LinearImage],
    transforms: &[StarTransform],
    ref_idx: usize,
    sky_mask: Option<&SkyMask>,
    params: &StackParams,
    cancel: Option<&AtomicBool>,
) -> Option<LinearImage> {
    let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
    debug_assert!(!frames.is_empty());
    debug_assert_eq!(frames.len(), transforms.len());

    let ref_img = frames[ref_idx];
    let width = ref_img.width;
    let height = ref_img.height;
    let n = frames.len();

    let effective_mask = match params.ground_mode {
        GroundMode::AllSky => None,
        GroundMode::WindowStack | GroundMode::ReferenceOnly => {
            sky_mask.filter(|m| !m.is_all_sky())
        }
    };

    // Optional per-frame additive sky-brightness offset so twilight ramps don't fool sigma-clipping
    let offsets: Vec<[f32; 3]> = if params.normalize_sky_brightness && n > 1 {
        let ref_med = estimate_sky_median_rgb(ref_img, effective_mask);
        frames
            .iter()
            .enumerate()
            .map(|(k, img)| {
                if k == ref_idx {
                    [0.0, 0.0, 0.0]
                } else {
                    let m = estimate_sky_median_rgb(img, effective_mask);
                    [ref_med[0] - m[0], ref_med[1] - m[1], ref_med[2] - m[2]]
                }
            })
            .collect()
    } else {
        vec![[0.0, 0.0, 0.0]; n]
    };

    let mut out = LinearImage::new_zeroed(width, height);

    // Process in parallel row-strips (64 rows per strip) for high cache locality and low RAM overhead
    const STRIP_H: u32 = 64;
    let row_stride = (width as usize) * 3;

    out.data
        .par_chunks_mut(row_stride * (STRIP_H as usize))
        .enumerate()
        .for_each(|(strip_idx, strip_buf)| {
            let y0 = (strip_idx as u32) * STRIP_H;
            let strip_rows = (strip_buf.len() / row_stride) as u32;
            let mut r_buf = vec![0.0f32; n];
            let mut g_buf = vec![0.0f32; n];
            let mut b_buf = vec![0.0f32; n];
            let mut devs_buf: Vec<f32> = Vec::new();

            for dy in 0..strip_rows {
                // Checked per row: with 150 frames a whole strip takes many seconds.
                if cancelled() {
                    return;
                }
                let y = y0 + dy;
                let out_row_off = (dy as usize) * row_stride;

                for x in 0..width {
                    let mask_a = effective_mask.map(|m| m.get(x, y)).unwrap_or(1.0);

                    // 1. Sky contribution (only evaluated when pixel has sky weight > 0)
                    let sky_rgb = if mask_a > 0.001 {
                        let mut count = 0usize;
                        for k in 0..n {
                            let sample = if k == ref_idx {
                                Some(ref_img.get_rgb_f32(x, y))
                            } else {
                                sample_warped_sky(frames[k], &transforms[k], x, y, effective_mask)
                            };
                            if let Some(rgb) = sample {
                                let off = offsets[k];
                                r_buf[count] = (rgb[0] + off[0]).clamp(0.0, 1.0);
                                g_buf[count] = (rgb[1] + off[1]).clamp(0.0, 1.0);
                                b_buf[count] = (rgb[2] + off[2]).clamp(0.0, 1.0);
                                count += 1;
                            }
                        }
                        if count == 0 {
                            ref_img.get_rgb_f32(x, y)
                        } else {
                            [
                                combine_samples(
                                    &mut r_buf[..count],
                                    params.mode,
                                    params.bright_outlier_guard_n2,
                                    &mut devs_buf,
                                ),
                                combine_samples(
                                    &mut g_buf[..count],
                                    params.mode,
                                    params.bright_outlier_guard_n2,
                                    &mut devs_buf,
                                ),
                                combine_samples(
                                    &mut b_buf[..count],
                                    params.mode,
                                    params.bright_outlier_guard_n2,
                                    &mut devs_buf,
                                ),
                            ]
                        }
                    } else {
                        [0.0, 0.0, 0.0]
                    };

                    // 2. Ground contribution (only evaluated when pixel has ground weight > 0)
                    let final_rgb = if mask_a >= 0.999 {
                        sky_rgb
                    } else {
                        let ground_rgb = match params.ground_mode {
                            GroundMode::ReferenceOnly => ref_img.get_rgb_f32(x, y),
                            GroundMode::WindowStack | GroundMode::AllSky => {
                                for k in 0..n {
                                    let rgb = frames[k].get_rgb_f32(x, y);
                                    r_buf[k] = rgb[0];
                                    g_buf[k] = rgb[1];
                                    b_buf[k] = rgb[2];
                                }
                                [
                                    combine_samples(
                                        &mut r_buf[..n],
                                        params.mode,
                                        params.bright_outlier_guard_n2,
                                        &mut devs_buf,
                                    ),
                                    combine_samples(
                                        &mut g_buf[..n],
                                        params.mode,
                                        params.bright_outlier_guard_n2,
                                        &mut devs_buf,
                                    ),
                                    combine_samples(
                                        &mut b_buf[..n],
                                        params.mode,
                                        params.bright_outlier_guard_n2,
                                        &mut devs_buf,
                                    ),
                                ]
                            }
                        };

                        if mask_a <= 0.001 {
                            ground_rgb
                        } else {
                            let inv_a = 1.0 - mask_a;
                            [
                                sky_rgb[0] * mask_a + ground_rgb[0] * inv_a,
                                sky_rgb[1] * mask_a + ground_rgb[1] * inv_a,
                                sky_rgb[2] * mask_a + ground_rgb[2] * inv_a,
                            ]
                        }
                    };

                    let dst = out_row_off + (x as usize) * 3;
                    strip_buf[dst] = float_to_u16(final_rgb[0]);
                    strip_buf[dst + 1] = float_to_u16(final_rgb[1]);
                    strip_buf[dst + 2] = float_to_u16(final_rgb[2]);
                }
            }
        });

    (!cancelled()).then_some(out)
}

/// `devs_buf` is scratch space for more than 32 samples, kept between calls.
#[inline]
pub(crate) fn combine_samples(
    vals: &mut [f32],
    mode: StackMode,
    bright_guard_n2: bool,
    devs_buf: &mut Vec<f32>,
) -> f32 {
    let n = vals.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return vals[0];
    }
    if n == 2 {
        let a = vals[0];
        let b = vals[1];
        if bright_guard_n2 && !matches!(mode, StackMode::Mean) {
            let lo = a.min(b);
            let hi = a.max(b);
            // Only suppress extreme one-sided bright transient streaks (planes/satellites),
            // never aligned stars which have similar brightness in both frames.
            if hi > lo * 2.2 + 0.035 {
                return lo;
            }
        }
        return 0.5 * (a + b);
    }

    match mode {
        StackMode::Mean => vals.iter().sum::<f32>() / n as f32,
        StackMode::Median => fast_median(vals),
        StackMode::KappaSigma { kappa } => {
            // Sort in-place once (fast for small N = 3..15)
            vals.sort_unstable_by(|a, b| a.total_cmp(b));
            let med = if n % 2 == 1 {
                vals[n / 2]
            } else {
                0.5 * (vals[n / 2 - 1] + vals[n / 2])
            };

            // Robust MAD scale estimate (falls back cleanly when N == 3)
            let mut devs = [0.0f32; 32];
            let sigma = if n <= 32 {
                for i in 0..n {
                    devs[i] = (vals[i] - med).abs();
                }
                let mad = fast_median(&mut devs[..n]);
                // For N == 3, if two pixels agree closely and one is a huge outlier,
                // median(|x - med|) equals the gap between the two close pixels (very sensitive!).
                (1.4826 * mad).max(0.002)
            } else {
                devs_buf.clear();
                devs_buf.extend(vals.iter().map(|&v| (v - med).abs()));
                (1.4826 * fast_median(devs_buf)).max(0.002)
            };

            let limit = kappa.max(1.0) * sigma;
            let mut sum = 0.0f32;
            let mut kept = 0usize;
            for &v in vals.iter() {
                if (v - med).abs() <= limit {
                    sum += v;
                    kept += 1;
                }
            }
            if kept > 0 {
                sum / kept as f32
            } else {
                med
            }
        }
    }
}

pub(crate) fn estimate_sky_median_rgb(img: &LinearImage, mask: Option<&SkyMask>) -> [f32; 3] {
    let n_pix = img.pixel_count();
    let step = (n_pix / 8192).max(1);
    let mut rs = Vec::with_capacity(8192);
    let mut gs = Vec::with_capacity(8192);
    let mut bs = Vec::with_capacity(8192);
    const INV: f32 = 1.0 / 65535.0;

    for i in (0..n_pix).step_by(step) {
        if let Some(m) = mask {
            if m.alpha[i] < 0.7 {
                continue;
            }
        }
        let base = i * 3;
        rs.push(img.data[base] as f32 * INV);
        gs.push(img.data[base + 1] as f32 * INV);
        bs.push(img.data[base + 2] as f32 * INV);
    }
    if rs.is_empty() {
        return [0.0, 0.0, 0.0];
    }
    [
        fast_median(&mut rs),
        fast_median(&mut gs),
        fast_median(&mut bs),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kappa_sigma_above_32_matches_reference() {
        let mut vals: Vec<f32> = (0..40).map(|i| 0.2 + 0.001 * ((i % 3) as f32 - 1.0)).collect();
        vals.push(0.9);
        // Plain re-implementation: median, MAD, clip, mean.
        let mut sorted = vals.clone();
        sorted.sort_by(f32::total_cmp);
        let med = sorted[20];
        let mut devs: Vec<f32> = vals.iter().map(|v| (v - med).abs()).collect();
        devs.sort_by(f32::total_cmp);
        let limit = 2.5 * (1.4826 * devs[20]).max(0.002);
        let kept: Vec<f32> = sorted.into_iter().filter(|v| (v - med).abs() <= limit).collect();
        let want = kept.iter().sum::<f32>() / kept.len() as f32;

        // Scratch left over from an earlier, longer call must not leak in.
        let mut scratch = vec![5.0; 100];
        let got = combine_samples(&mut vals, StackMode::KappaSigma { kappa: 2.5 }, true, &mut scratch);
        assert_eq!(got, want);
        assert!((got - 0.2).abs() < 0.001, "{got}");
    }

    #[test]
    fn cancelled_stack_returns_none() {
        let mut img = LinearImage::new_zeroed(40, 200);
        for (i, v) in img.data.iter_mut().enumerate() {
            *v = (i * 37 % 60_000) as u16;
        }
        let frames = vec![&img; 35];
        let tfs = vec![StarTransform::identity(); 35];
        let params = StackParams::default();
        let flag = AtomicBool::new(false);
        let run = |flag| stack_window_cancellable(&frames, &tfs, 17, None, &params, Some(flag));
        let plain = stack_window(&frames, &tfs, 17, None, &params);
        assert_eq!(run(&flag).expect("not cancelled").data, plain.data);
        flag.store(true, Ordering::Relaxed);
        assert!(run(&flag).is_none());
    }
}
