use crate::error::{Result, TlError};
use crate::image_buf::{float_to_u16, BayerImage, CfaPattern, DecodedFrame, LinearImage};
use crate::io::{decode_frame, InputColorSpace};
use rayon::prelude::*;
use std::path::PathBuf;

/// Master dark frame (in linear Bayer sensor units or linear RGB [0..1]).
#[derive(Clone, Debug)]
pub enum MasterDark {
    Bayer {
        width: u32,
        height: u32,
        data: Vec<f32>,
    },
    Rgb {
        width: u32,
        height: u32,
        data: Vec<f32>,
    },
}

/// Master flat frame (normalized around 1.0 per channel/Bayer phase).
#[derive(Clone, Debug)]
pub enum MasterFlat {
    Bayer {
        width: u32,
        height: u32,
        /// Multiplicative inverse gain (`1.0 / normalized_flat`) for fast multiplication.
        inv_gain: Vec<f32>,
    },
    Rgb {
        width: u32,
        height: u32,
        inv_gain: Vec<f32>,
    },
}

/// Build a Master Dark frame by pixel-wise median (or mean for <= 2 frames) of dark frames.
pub fn build_master_dark(frames: &[DecodedFrame]) -> Result<MasterDark> {
    if frames.is_empty() {
        return Err(TlError::InvalidConfig(
            "Cannot build Master Dark from 0 frames".into(),
        ));
    }
    match &frames[0] {
        DecodedFrame::Bayer(first) => {
            let (w, h) = (first.width, first.height);
            let n_pix = (w as usize) * (h as usize);
            let mut slices: Vec<&[f32]> = Vec::with_capacity(frames.len());
            for f in frames {
                match f {
                    DecodedFrame::Bayer(b) if b.width == w && b.height == h => {
                        slices.push(&b.data);
                    }
                    DecodedFrame::Bayer(b) => {
                        return Err(TlError::DimensionMismatch {
                            expected_w: w,
                            expected_h: h,
                            got_w: b.width,
                            got_h: b.height,
                        });
                    }
                    DecodedFrame::LinearRgb(_) => {
                        return Err(TlError::InvalidConfig(
                            "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                                .into(),
                        ));
                    }
                }
            }
            let data = combine_median_f32(&slices, n_pix);
            Ok(MasterDark::Bayer {
                width: w,
                height: h,
                data,
            })
        }
        DecodedFrame::LinearRgb(first) => {
            let (w, h) = (first.width, first.height);
            let n_vals = (w as usize) * (h as usize) * 3;
            let mut slices: Vec<&[u16]> = Vec::with_capacity(frames.len());
            for f in frames {
                match f {
                    DecodedFrame::LinearRgb(img) if img.width == w && img.height == h => {
                        slices.push(&img.data);
                    }
                    DecodedFrame::LinearRgb(img) => {
                        return Err(TlError::DimensionMismatch {
                            expected_w: w,
                            expected_h: h,
                            got_w: img.width,
                            got_h: img.height,
                        });
                    }
                    DecodedFrame::Bayer(_) => {
                        return Err(TlError::InvalidConfig(
                            "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                                .into(),
                        ));
                    }
                }
            }
            let data = combine_median_u16_to_f32(&slices, n_vals);
            Ok(MasterDark::Rgb {
                width: w,
                height: h,
                data,
            })
        }
    }
}

/// Build a Master Flat frame normalized per Bayer phase (or per RGB channel) so WB is preserved.
pub fn build_master_flat(frames: &[DecodedFrame]) -> Result<MasterFlat> {
    if frames.is_empty() {
        return Err(TlError::InvalidConfig(
            "Cannot build Master Flat from 0 frames".into(),
        ));
    }
    match &frames[0] {
        DecodedFrame::Bayer(first) => {
            let (w, h) = (first.width, first.height);
            let mut bayers: Vec<&BayerImage> = Vec::with_capacity(frames.len());
            for f in frames {
                match f {
                    DecodedFrame::Bayer(b) if b.width == w && b.height == h => {
                        bayers.push(b);
                    }
                    DecodedFrame::Bayer(b) => {
                        return Err(TlError::DimensionMismatch {
                            expected_w: w,
                            expected_h: h,
                            got_w: b.width,
                            got_h: b.height,
                        });
                    }
                    DecodedFrame::LinearRgb(_) => {
                        return Err(TlError::InvalidConfig(
                            "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                                .into(),
                        ));
                    }
                }
            }
            let combined = combine_bayer_flat_median(&bayers, w, h);
            Ok(finalize_bayer_master_flat(&combined, w, h))
        }
        DecodedFrame::LinearRgb(first) => {
            let (w, h) = (first.width, first.height);
            let n_vals = (w as usize) * (h as usize) * 3;
            let mut slices: Vec<&[u16]> = Vec::with_capacity(frames.len());
            for f in frames {
                match f {
                    DecodedFrame::LinearRgb(img) if img.width == w && img.height == h => {
                        slices.push(&img.data);
                    }
                    DecodedFrame::LinearRgb(img) => {
                        return Err(TlError::DimensionMismatch {
                            expected_w: w,
                            expected_h: h,
                            got_w: img.width,
                            got_h: img.height,
                        });
                    }
                    DecodedFrame::Bayer(_) => {
                        return Err(TlError::InvalidConfig(
                            "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                                .into(),
                        ));
                    }
                }
            }
            let combined = combine_median_u16_to_f32(&slices, n_vals);
            Ok(finalize_rgb_master_flat(&combined, w, h))
        }
    }
}

/// Build a Master Dark frame by streaming dark files one at a time in bounded RAM.
/// Uses single-pass min/max-trimmed mean (exact median for N=3, outlier-rejected mean for N>=4).
pub fn build_master_dark_from_paths(
    paths: &[PathBuf],
    input_color: InputColorSpace,
) -> Result<MasterDark> {
    if paths.is_empty() {
        return Err(TlError::InvalidConfig(
            "Cannot build Master Dark from 0 frames".into(),
        ));
    }

    enum Acc {
        Bayer {
            w: u32,
            h: u32,
            sum: Vec<f32>,
            min: Vec<f32>,
            max: Vec<f32>,
        },
        Rgb {
            w: u32,
            h: u32,
            sum: Vec<f32>,
            min: Vec<u16>,
            max: Vec<u16>,
        },
    }

    let n_total = paths.len();
    let track_extrema = n_total >= 3;
    let first = decode_frame(&paths[0], input_color)?;
    let mut acc = match first {
        DecodedFrame::Bayer(b) => {
            let sum = b.data.clone();
            let (min, max) = if track_extrema {
                (b.data.clone(), b.data)
            } else {
                (Vec::new(), Vec::new())
            };
            Acc::Bayer {
                w: b.width,
                h: b.height,
                sum,
                min,
                max,
            }
        }
        DecodedFrame::LinearRgb(img) => {
            const INV: f32 = 1.0 / 65535.0;
            let sum: Vec<f32> = img.data.iter().map(|&v| v as f32 * INV).collect();
            let (min, max) = if track_extrema {
                (img.data.clone(), img.data)
            } else {
                (Vec::new(), Vec::new())
            };
            Acc::Rgb {
                w: img.width,
                h: img.height,
                sum,
                min,
                max,
            }
        }
    };

    for path in &paths[1..] {
        let frame = decode_frame(path, input_color)?;
        match (&mut acc, frame) {
            (
                Acc::Bayer {
                    w,
                    h,
                    sum,
                    min,
                    max,
                },
                DecodedFrame::Bayer(b),
            ) => {
                if b.width != *w || b.height != *h {
                    return Err(TlError::DimensionMismatch {
                        expected_w: *w,
                        expected_h: *h,
                        got_w: b.width,
                        got_h: b.height,
                    });
                }
                if track_extrema {
                    sum.par_iter_mut()
                        .zip(min.par_iter_mut())
                        .zip(max.par_iter_mut())
                        .zip(b.data.par_iter())
                        .for_each(|(((s, mn), mx), &v)| {
                            *s += v;
                            if v < *mn {
                                *mn = v;
                            }
                            if v > *mx {
                                *mx = v;
                            }
                        });
                } else {
                    sum.par_iter_mut()
                        .zip(b.data.par_iter())
                        .for_each(|(s, &v)| {
                            *s += v;
                        });
                }
            }
            (
                Acc::Rgb {
                    w,
                    h,
                    sum,
                    min,
                    max,
                },
                DecodedFrame::LinearRgb(img),
            ) => {
                if img.width != *w || img.height != *h {
                    return Err(TlError::DimensionMismatch {
                        expected_w: *w,
                        expected_h: *h,
                        got_w: img.width,
                        got_h: img.height,
                    });
                }
                const INV: f32 = 1.0 / 65535.0;
                if track_extrema {
                    sum.par_iter_mut()
                        .zip(min.par_iter_mut())
                        .zip(max.par_iter_mut())
                        .zip(img.data.par_iter())
                        .for_each(|(((s, mn), mx), &v)| {
                            *s += v as f32 * INV;
                            if v < *mn {
                                *mn = v;
                            }
                            if v > *mx {
                                *mx = v;
                            }
                        });
                } else {
                    sum.par_iter_mut()
                        .zip(img.data.par_iter())
                        .for_each(|(s, &v)| {
                            *s += v as f32 * INV;
                        });
                }
            }
            _ => {
                return Err(TlError::InvalidConfig(
                    "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                        .into(),
                ));
            }
        }
    }

    match acc {
        Acc::Bayer {
            w,
            h,
            mut sum,
            min,
            max,
        } => {
            finalize_streaming_f32(&mut sum, &min, &max, n_total);
            Ok(MasterDark::Bayer {
                width: w,
                height: h,
                data: sum,
            })
        }
        Acc::Rgb {
            w,
            h,
            mut sum,
            min,
            max,
        } => {
            finalize_streaming_rgb_f32(&mut sum, &min, &max, n_total);
            Ok(MasterDark::Rgb {
                width: w,
                height: h,
                data: sum,
            })
        }
    }
}

/// Build a Master Flat frame by streaming flat files one at a time in bounded RAM.
/// Uses single-pass min/max-trimmed mean and per-Bayer-phase (or per-RGB-channel) normalization.
pub fn build_master_flat_from_paths(
    paths: &[PathBuf],
    input_color: InputColorSpace,
) -> Result<MasterFlat> {
    if paths.is_empty() {
        return Err(TlError::InvalidConfig(
            "Cannot build Master Flat from 0 frames".into(),
        ));
    }

    enum Acc {
        Bayer {
            w: u32,
            h: u32,
            sum: Vec<f32>,
            min: Vec<f32>,
            max: Vec<f32>,
        },
        Rgb {
            w: u32,
            h: u32,
            sum: Vec<f32>,
            min: Vec<u16>,
            max: Vec<u16>,
        },
    }

    let n_total = paths.len();
    let track_extrema = n_total >= 3;
    let first = decode_frame(&paths[0], input_color)?;
    let mut acc = match first {
        DecodedFrame::Bayer(b) => {
            let (w, h) = (b.width, b.height);
            let wu = w as usize;
            let mut sum = vec![0.0f32; wu * (h as usize)];
            sum.par_chunks_mut(wu)
                .enumerate()
                .for_each(|(y, dst_row)| {
                    let row_off = y * wu;
                    for x in 0..wu {
                        let p = CfaPattern::phase(x as u32, y as u32);
                        dst_row[x] = (b.data[row_off + x] - b.black_levels[p]).max(0.0);
                    }
                });
            let (min, max) = if track_extrema {
                (sum.clone(), sum.clone())
            } else {
                (Vec::new(), Vec::new())
            };
            Acc::Bayer {
                w,
                h,
                sum,
                min,
                max,
            }
        }
        DecodedFrame::LinearRgb(img) => {
            const INV: f32 = 1.0 / 65535.0;
            let sum: Vec<f32> = img.data.iter().map(|&v| v as f32 * INV).collect();
            let (min, max) = if track_extrema {
                (img.data.clone(), img.data)
            } else {
                (Vec::new(), Vec::new())
            };
            Acc::Rgb {
                w: img.width,
                h: img.height,
                sum,
                min,
                max,
            }
        }
    };

    for path in &paths[1..] {
        let frame = decode_frame(path, input_color)?;
        match (&mut acc, frame) {
            (
                Acc::Bayer {
                    w,
                    h,
                    sum,
                    min,
                    max,
                },
                DecodedFrame::Bayer(b),
            ) => {
                if b.width != *w || b.height != *h {
                    return Err(TlError::DimensionMismatch {
                        expected_w: *w,
                        expected_h: *h,
                        got_w: b.width,
                        got_h: b.height,
                    });
                }
                let wu = *w as usize;
                let blks = b.black_levels;
                if track_extrema {
                    sum.par_chunks_mut(wu)
                        .zip(min.par_chunks_mut(wu))
                        .zip(max.par_chunks_mut(wu))
                        .enumerate()
                        .for_each(|(y, ((s_row, mn_row), mx_row))| {
                            let row_off = y * wu;
                            for x in 0..wu {
                                let p = CfaPattern::phase(x as u32, y as u32);
                                let v = (b.data[row_off + x] - blks[p]).max(0.0);
                                s_row[x] += v;
                                if v < mn_row[x] {
                                    mn_row[x] = v;
                                }
                                if v > mx_row[x] {
                                    mx_row[x] = v;
                                }
                            }
                        });
                } else {
                    sum.par_chunks_mut(wu).enumerate().for_each(|(y, s_row)| {
                        let row_off = y * wu;
                        for x in 0..wu {
                            let p = CfaPattern::phase(x as u32, y as u32);
                            s_row[x] += (b.data[row_off + x] - blks[p]).max(0.0);
                        }
                    });
                }
            }
            (
                Acc::Rgb {
                    w,
                    h,
                    sum,
                    min,
                    max,
                },
                DecodedFrame::LinearRgb(img),
            ) => {
                if img.width != *w || img.height != *h {
                    return Err(TlError::DimensionMismatch {
                        expected_w: *w,
                        expected_h: *h,
                        got_w: img.width,
                        got_h: img.height,
                    });
                }
                const INV: f32 = 1.0 / 65535.0;
                if track_extrema {
                    sum.par_iter_mut()
                        .zip(min.par_iter_mut())
                        .zip(max.par_iter_mut())
                        .zip(img.data.par_iter())
                        .for_each(|(((s, mn), mx), &v)| {
                            *s += v as f32 * INV;
                            if v < *mn {
                                *mn = v;
                            }
                            if v > *mx {
                                *mx = v;
                            }
                        });
                } else {
                    sum.par_iter_mut()
                        .zip(img.data.par_iter())
                        .for_each(|(s, &v)| {
                            *s += v as f32 * INV;
                        });
                }
            }
            _ => {
                return Err(TlError::InvalidConfig(
                    "Calibration frames mix RAW (Bayer) and RGB formats; all frames in a master must have the same type."
                        .into(),
                ));
            }
        }
    }

    match acc {
        Acc::Bayer {
            w,
            h,
            mut sum,
            min,
            max,
        } => {
            finalize_streaming_f32(&mut sum, &min, &max, n_total);
            Ok(finalize_bayer_master_flat(&sum, w, h))
        }
        Acc::Rgb {
            w,
            h,
            mut sum,
            min,
            max,
        } => {
            finalize_streaming_rgb_f32(&mut sum, &min, &max, n_total);
            Ok(finalize_rgb_master_flat(&sum, w, h))
        }
    }
}

fn finalize_streaming_f32(sum: &mut [f32], min: &[f32], max: &[f32], n_total: usize) {
    if n_total == 1 {
        return;
    }
    if n_total == 2 {
        sum.par_iter_mut().for_each(|s| *s *= 0.5);
    } else {
        let inv_n = 1.0 / ((n_total - 2) as f32);
        sum.par_iter_mut()
            .zip(min.par_iter())
            .zip(max.par_iter())
            .for_each(|((s, &mn), &mx)| {
                *s = (*s - mn - mx) * inv_n;
            });
    }
}

fn finalize_streaming_rgb_f32(sum: &mut [f32], min: &[u16], max: &[u16], n_total: usize) {
    if n_total == 1 {
        return;
    }
    if n_total == 2 {
        sum.par_iter_mut().for_each(|s| *s *= 0.5);
    } else {
        const INV: f32 = 1.0 / 65535.0;
        let inv_n = 1.0 / ((n_total - 2) as f32);
        sum.par_iter_mut()
            .zip(min.par_iter())
            .zip(max.par_iter())
            .for_each(|((s, &mn), &mx)| {
                *s = ((*s - (mn as f32 + mx as f32) * INV) * inv_n).max(0.0);
            });
    }
}

fn finalize_bayer_master_flat(combined: &[f32], w: u32, h: u32) -> MasterFlat {
    let n_pix = (w as usize) * (h as usize);
    // Compute median of each Bayer phase by striding whole 2x2 Bayer blocks so all 4 phases are sampled equally
    let mut phase_samples: [Vec<f32>; 4] = Default::default();
    if w >= 2 && h >= 2 {
        let n_blocks = ((w as u64 / 2) * (h as u64 / 2)).max(1);
        let block_stride = ((n_blocks as f64 / 16384.0).sqrt().floor() as u32).max(1);
        let step_px = block_stride * 2;
        let wu = w as usize;
        let mut y = 0u32;
        while y + 1 < h {
            let row0 = (y as usize) * wu;
            let row1 = ((y + 1) as usize) * wu;
            let mut x = 0u32;
            while x + 1 < w {
                let xu = x as usize;
                for (px, py, idx) in [
                    (x, y, row0 + xu),
                    (x + 1, y, row0 + xu + 1),
                    (x, y + 1, row1 + xu),
                    (x + 1, y + 1, row1 + xu + 1),
                ] {
                    let val = combined[idx];
                    if val > 0.0 {
                        phase_samples[CfaPattern::phase(px, py)].push(val);
                    }
                }
                x += step_px;
            }
            y += step_px;
        }
    } else {
        for y in 0..h {
            let row = (y as usize) * (w as usize);
            for x in 0..w {
                let val = combined[row + x as usize];
                if val > 0.0 {
                    phase_samples[CfaPattern::phase(x, y)].push(val);
                }
            }
        }
    }
    let mut phase_med = [1.0f32; 4];
    for p in 0..4 {
        if !phase_samples[p].is_empty() {
            phase_med[p] = fast_median(&mut phase_samples[p]).max(1e-5);
        }
    }

    let mut inv_gain = vec![1.0f32; n_pix];
    inv_gain
        .par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            let base = y * (w as usize);
            for x in 0..w {
                let p = CfaPattern::phase(x, y as u32);
                let norm = combined[base + x as usize] / phase_med[p];
                // Clamp gain to avoid exploding noise in extreme dark corners
                row[x as usize] = if norm > 0.1 {
                    (1.0 / norm).clamp(0.1, 8.0)
                } else {
                    1.0
                };
            }
        });

    MasterFlat::Bayer {
        width: w,
        height: h,
        inv_gain,
    }
}

fn finalize_rgb_master_flat(combined: &[f32], w: u32, h: u32) -> MasterFlat {
    let n_pix = (w as usize) * (h as usize);
    let step = (n_pix / 32768).max(1);
    let mut ch_samples: [Vec<f32>; 3] = Default::default();
    for i in (0..n_pix).step_by(step) {
        for c in 0..3 {
            let v = combined[i * 3 + c];
            if v > 0.0 {
                ch_samples[c].push(v);
            }
        }
    }
    let mut ch_med = [1.0f32; 3];
    for c in 0..3 {
        if !ch_samples[c].is_empty() {
            ch_med[c] = fast_median(&mut ch_samples[c]).max(1e-5);
        }
    }
    let inv_gain: Vec<f32> = combined
        .par_iter()
        .enumerate()
        .map(|(i, &v)| {
            let norm = v / ch_med[i % 3];
            if norm > 0.1 {
                (1.0 / norm).clamp(0.1, 8.0)
            } else {
                1.0
            }
        })
        .collect();

    MasterFlat::Rgb {
        width: w,
        height: h,
        inv_gain,
    }
}

fn combine_median_u16_to_f32(slices: &[&[u16]], len: usize) -> Vec<f32> {
    const INV: f32 = 1.0 / 65535.0;
    let n = slices.len();
    if n == 1 {
        return slices[0].iter().map(|&v| v as f32 * INV).collect();
    }
    let mut out = vec![0.0f32; len];
    out.par_chunks_mut(4096)
        .enumerate()
        .for_each(|(chunk_idx, chunk)| {
            let start = chunk_idx * 4096;
            let mut vals = vec![0.0f32; n];
            for (offset, dst) in chunk.iter_mut().enumerate() {
                let i = start + offset;
                for (k, s) in slices.iter().enumerate() {
                    vals[k] = s[i] as f32 * INV;
                }
                *dst = fast_median(&mut vals);
            }
        });
    out
}

fn combine_bayer_flat_median(bayers: &[&BayerImage], w: u32, h: u32) -> Vec<f32> {
    let wu = w as usize;
    let len = wu * (h as usize);
    let n = bayers.len();
    let mut out = vec![0.0f32; len];
    out.par_chunks_mut(wu)
        .enumerate()
        .for_each(|(y, out_row)| {
            let row_off = y * wu;
            let mut vals = vec![0.0f32; n];
            for x in 0..wu {
                let p = CfaPattern::phase(x as u32, y as u32);
                for (k, b) in bayers.iter().enumerate() {
                    vals[k] = (b.data[row_off + x] - b.black_levels[p]).max(0.0);
                }
                out_row[x] = fast_median(&mut vals);
            }
        });
    out
}

/// Calibrate a Bayer sensor frame in-place (Master Dark, Master Flat, and Hot/Cold Pixel removal).
pub fn calibrate_bayer(
    bayer: &mut BayerImage,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    hot_pixel_sigma: Option<f32>,
) -> Result<()> {
    let w = bayer.width as usize;
    let h = bayer.height as usize;

    // 1. Dark subtraction (already includes sensor black level)
    match dark {
        Some(MasterDark::Bayer {
            width,
            height,
            data,
        }) => {
            if *width != bayer.width || *height != bayer.height {
                return Err(TlError::DimensionMismatch {
                    expected_w: bayer.width,
                    expected_h: bayer.height,
                    got_w: *width,
                    got_h: *height,
                });
            }
            bayer
                .data
                .par_iter_mut()
                .zip(data.par_iter())
                .for_each(|(p, &d)| {
                    // Preserve signed read noise around zero in f32 to avoid positive bias
                    *p -= d;
                });
            for p in 0..4 {
                bayer.white_levels[p] = (bayer.white_levels[p] - bayer.black_levels[p]).max(1.0);
                bayer.black_levels[p] = 0.0;
            }
        }
        Some(MasterDark::Rgb { .. }) => {
            return Err(TlError::InvalidConfig(
                "Master Dark is RGB (TIFF/PNG/JPEG) but light frame is RAW (Bayer); calibration frame types must match."
                    .into(),
            ));
        }
        None => {}
    }

    // 2. Flat field correction (must operate on black-level-subtracted signal)
    match flat {
        Some(MasterFlat::Bayer {
            width,
            height,
            inv_gain,
        }) => {
            if *width != bayer.width || *height != bayer.height {
                return Err(TlError::DimensionMismatch {
                    expected_w: bayer.width,
                    expected_h: bayer.height,
                    got_w: *width,
                    got_h: *height,
                });
            }
            let blks = bayer.black_levels;
            bayer
                .data
                .par_chunks_mut(w)
                .zip(inv_gain.par_chunks(w))
                .enumerate()
                .for_each(|(y, (row, g_row))| {
                    for x in 0..w {
                        let p = CfaPattern::phase(x as u32, y as u32);
                        row[x] = (row[x] - blks[p]) * g_row[x];
                    }
                });
            for p in 0..4 {
                bayer.white_levels[p] = (bayer.white_levels[p] - bayer.black_levels[p]).max(1.0);
                bayer.black_levels[p] = 0.0;
            }
        }
        Some(MasterFlat::Rgb { .. }) => {
            return Err(TlError::InvalidConfig(
                "Master Flat is RGB (TIFF/PNG/JPEG) but light frame is RAW (Bayer); calibration frame types must match."
                    .into(),
            ));
        }
        None => {}
    }

    // 3. Hot / Cold Pixel removal directly on Bayer CFA
    if let Some(sigma) = hot_pixel_sigma {
        if sigma > 0.0 && w >= 5 && h >= 5 {
            remove_hot_pixels_bayer(bayer, sigma);
        }
    }
    Ok(())
}

/// Calibrate an already-RGB linear image (TIFF/PNG/JPEG workflow).
pub fn calibrate_rgb(
    img: &mut LinearImage,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    hot_pixel_sigma: Option<f32>,
) -> Result<()> {
    let w = img.width as usize;
    let h = img.height as usize;
    const INV: f32 = 1.0 / 65535.0;

    match dark {
        Some(MasterDark::Rgb {
            width,
            height,
            data,
        }) => {
            if *width != img.width || *height != img.height {
                return Err(TlError::DimensionMismatch {
                    expected_w: img.width,
                    expected_h: img.height,
                    got_w: *width,
                    got_h: *height,
                });
            }
            img.data
                .par_iter_mut()
                .zip(data.par_iter())
                .for_each(|(p, &d)| {
                    let v = (*p as f32 * INV - d).max(0.0);
                    *p = float_to_u16(v);
                });
        }
        Some(MasterDark::Bayer { .. }) => {
            return Err(TlError::InvalidConfig(
                "Master Dark is RAW (Bayer) but light frame is RGB (TIFF/PNG/JPEG); calibration frame types must match."
                    .into(),
            ));
        }
        None => {}
    }

    match flat {
        Some(MasterFlat::Rgb {
            width,
            height,
            inv_gain,
        }) => {
            if *width != img.width || *height != img.height {
                return Err(TlError::DimensionMismatch {
                    expected_w: img.width,
                    expected_h: img.height,
                    got_w: *width,
                    got_h: *height,
                });
            }
            img.data
                .par_iter_mut()
                .zip(inv_gain.par_iter())
                .for_each(|(p, &g)| {
                    let v = (*p as f32 * INV * g).clamp(0.0, 1.0);
                    *p = float_to_u16(v);
                });
        }
        Some(MasterFlat::Bayer { .. }) => {
            return Err(TlError::InvalidConfig(
                "Master Flat is RAW (Bayer) but light frame is RGB (TIFF/PNG/JPEG); calibration frame types must match."
                    .into(),
            ));
        }
        None => {}
    }

    if let Some(sigma) = hot_pixel_sigma {
        if sigma > 0.0 && w >= 3 && h >= 3 {
            remove_hot_pixels_rgb(img, sigma);
        }
    }
    Ok(())
}

/// True when the four orthogonal neighbours of the Bayer photosite `(x, y)` (other colours,
/// one pixel away) are lifted above their own local background, which a real star does and a
/// stuck photosite does not.
///
/// The same-colour neighbours of a Bayer pixel sit two pixels away, which is farther than the
/// wings of a small star reach, so by themselves they make every sharp star core look like an
/// isolated hot pixel. Without this check the cores of small stars were replaced by the local
/// median and the stars came out hollow, like out-of-focus rings. Each neighbour is judged
/// against the median and spread of its own colour, so the white-balance imbalance between
/// the colours does not matter.
fn star_lifts_neighbours(src: &[f32], w: usize, h: usize, x: usize, y: usize, min_abs_diff: f32) -> bool {
    if x < 3 || y < 3 || x + 3 >= w || y + 3 >= h {
        return false;
    }
    let mut lifted = 0;
    for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
        let mut ring = [
            src[(ny - 2) * w + (nx - 2)],
            src[(ny - 2) * w + nx],
            src[(ny - 2) * w + (nx + 2)],
            src[ny * w + (nx - 2)],
            src[ny * w + (nx + 2)],
            src[(ny + 2) * w + (nx - 2)],
            src[(ny + 2) * w + nx],
            src[(ny + 2) * w + (nx + 2)],
        ];
        ring.sort_unstable_by(|a, b| a.total_cmp(b));
        let med = 0.5 * (ring[3] + ring[4]);
        let sigma = ((ring[6] - ring[1]) * 0.5).max(min_abs_diff * 0.25);
        if src[ny * w + nx] - med > 2.5 * sigma {
            lifted += 1;
        }
    }
    lifted >= 2
}

/// Star-preserving hot/cold pixel filter on a single-channel Bayer CFA image.
/// Examines the 8 same-color neighbors at (x ± 2, y ± 2) and checks isolation against
/// immediate neighbors so sharp stars are preserved while stuck photosites are cleanly replaced.
fn remove_hot_pixels_bayer(bayer: &mut BayerImage, threshold_sigma: f32) {
    let w = bayer.width as usize;
    let h = bayer.height as usize;
    let src = bayer.data.clone();
    let span = (bayer.white_levels[0] - bayer.black_levels[0]).max(1.0);
    let min_abs_diff = span * 0.008;

    bayer
        .data
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, out_row)| {
            if y < 2 || y + 2 >= h {
                return;
            }
            for x in 2..(w - 2) {
                let c = src[y * w + x];
                let mut same = [
                    src[(y - 2) * w + (x - 2)],
                    src[(y - 2) * w + x],
                    src[(y - 2) * w + (x + 2)],
                    src[y * w + (x - 2)],
                    src[y * w + (x + 2)],
                    src[(y + 2) * w + (x - 2)],
                    src[(y + 2) * w + x],
                    src[(y + 2) * w + (x + 2)],
                ];
                same.sort_unstable_by(|a, b| a.total_cmp(b));
                let med = 0.5 * (same[3] + same[4]);
                let iqr_sigma = ((same[6] - same[1]) * 0.5).max(min_abs_diff * 0.25);
                let diff = c - med;

                if diff > (threshold_sigma * iqr_sigma).max(min_abs_diff) {
                    // Verify isolation: if a real star is centered here, its second-brightest
                    // same-color neighbor OR immediate orthogonal neighbors will also be elevated.
                    let max_same = same[7];
                    if (c - max_same) > 0.45 * diff && !star_lifts_neighbours(&src, w, h, x, y, min_abs_diff) {
                        out_row[x] = med;
                    }
                } else if -diff > (threshold_sigma * iqr_sigma).max(min_abs_diff) {
                    // Cold / dead pixel
                    let min_same = same[0];
                    if (min_same - c) > 0.45 * (-diff) {
                        out_row[x] = med;
                    }
                }
            }
        });
}

/// Star-preserving hot/cold pixel filter on an interleaved 16-bit linear RGB image.
fn remove_hot_pixels_rgb(img: &mut LinearImage, threshold_sigma: f32) {
    let w = img.width as usize;
    let h = img.height as usize;
    let src = img.data.clone();
    let min_abs_diff = 500.0f32; // ~0.75% of 16-bit full scale

    img.data
        .par_chunks_mut(w * 3)
        .enumerate()
        .for_each(|(y, out_row)| {
            if y == 0 || y + 1 >= h {
                return;
            }
            for x in 1..(w - 1) {
                for ch in 0..3 {
                    let idx = |px: usize, py: usize| -> f32 { src[(py * w + px) * 3 + ch] as f32 };
                    let c = idx(x, y);
                    let mut nb = [
                        idx(x - 1, y - 1),
                        idx(x, y - 1),
                        idx(x + 1, y - 1),
                        idx(x - 1, y),
                        idx(x + 1, y),
                        idx(x - 1, y + 1),
                        idx(x, y + 1),
                        idx(x + 1, y + 1),
                    ];
                    nb.sort_unstable_by(|a, b| a.total_cmp(b));
                    let med = 0.5 * (nb[3] + nb[4]);
                    let spread = ((nb[6] - nb[1]) * 0.5).max(80.0);
                    let diff = c - med;
                    if diff > (threshold_sigma * spread).max(min_abs_diff) {
                        // Reject single-pixel spike where max neighbor is far below center
                        if (c - nb[7]) > 0.55 * diff {
                            out_row[x * 3 + ch] = med.clamp(0.0, 65535.0) as u16;
                        }
                    } else if -diff > (threshold_sigma * spread).max(min_abs_diff)
                        && (nb[0] - c) > 0.55 * (-diff)
                    {
                        out_row[x * 3 + ch] = med.clamp(0.0, 65535.0) as u16;
                    }
                }
            }
        });
}

fn combine_median_f32(slices: &[&[f32]], len: usize) -> Vec<f32> {
    let n = slices.len();
    if n == 1 {
        return slices[0].to_vec();
    }
    let mut out = vec![0.0f32; len];
    out.par_chunks_mut(4096)
        .enumerate()
        .for_each(|(chunk_idx, chunk)| {
            let start = chunk_idx * 4096;
            let mut vals = vec![0.0f32; n];
            for (offset, dst) in chunk.iter_mut().enumerate() {
                let i = start + offset;
                for (k, s) in slices.iter().enumerate() {
                    vals[k] = s[i];
                }
                *dst = fast_median(&mut vals);
            }
        });
    out
}

pub fn fast_median(vals: &mut [f32]) -> f32 {
    let n = vals.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return vals[0];
    }
    if n == 2 {
        return 0.5 * (vals[0] + vals[1]);
    }
    vals.sort_unstable_by(|a, b| a.total_cmp(b));
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        0.5 * (vals[n / 2 - 1] + vals[n / 2])
    }
}

#[cfg(test)]
mod hot_pixel_tests {
    use super::*;
    use crate::image_buf::CfaPattern;

    fn flat_bayer() -> BayerImage {
        let (w, h) = (40usize, 40usize);
        // Background of about 1000 with a little deterministic texture.
        let data = (0..w * h).map(|i| 1000.0 + ((i * 37) % 11) as f32 * 4.0).collect();
        BayerImage {
            width: w as u32,
            height: h as u32,
            cfa: CfaPattern::Rggb,
            data,
            black_levels: [0.0; 4],
            white_levels: [16000.0; 4],
            wb_multipliers: [1.0; 3],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    #[test]
    fn stuck_pixel_is_removed() {
        let mut img = flat_bayer();
        img.data[20 * 40 + 20] = 8000.0;
        remove_hot_pixels_bayer(&mut img, 5.0);
        assert!(img.data[20 * 40 + 20] < 1200.0, "isolated hot pixel survived");
    }

    #[test]
    fn small_star_core_is_kept() {
        // A star whose light falls off within one pixel: the core is far above its
        // same-colour neighbours (two pixels away), but its direct neighbours are lifted too.
        let mut img = flat_bayer();
        img.data[20 * 40 + 20] = 8000.0;
        for (x, y) in [(19, 20), (21, 20), (20, 19), (20, 21)] {
            img.data[y * 40 + x] = 4000.0;
        }
        remove_hot_pixels_bayer(&mut img, 5.0);
        assert_eq!(img.data[20 * 40 + 20], 8000.0, "star core was replaced by the background");
    }
}
