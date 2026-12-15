use crate::image_buf::{float_to_u16, BayerImage, CfaPattern, LinearImage};
use rayon::prelude::*;

/// High-quality linear Malvar-He-Cutler (2004) gradient-corrected Bayer demosaicing.
/// Applies black/white normalization, camera white-balance multipliers, and 3x3 cam-to-sRGB
/// color matrix directly in linear floating-point space, outputting compact 16-bit linear RGB.
pub fn demosaic_bayer(bayer: &BayerImage) -> LinearImage {
    let w = bayer.width as usize;
    let h = bayer.height as usize;

    // Step 1: Normalize sensor values to linear space with per-phase black/white levels,
    // preserving negative read noise through the linear MHC filter while clamping saturated
    // highlights uniformly across channels so star cores stay neutral white instead of magenta.
    let clip_limit = bayer.wb_multipliers[0]
        .min(bayer.wb_multipliers[1])
        .min(bayer.wb_multipliers[2])
        .max(1e-3);
    let mut norm = vec![0.0f32; w * h];
    norm.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let base = y * w;
        for x in 0..w {
            let phase = CfaPattern::phase(x as u32, y as u32);
            let blk = bayer.black_levels[phase];
            let span = (bayer.white_levels[phase] - blk).max(1.0);
            let c = bayer.cfa.color_at(x as u32, y as u32) as usize;
            let val = (((bayer.data[base + x] - blk) / span) * bayer.wb_multipliers[c])
                .min(clip_limit);
            row[x] = val;
        }
    });

    let mut out = vec![0u16; w * h * 3];
    let m = bayer.cam_to_srgb;
    let cfa = bayer.cfa;

    let sample = |x: isize, y: isize| -> f32 {
        let cx = x.clamp(0, w as isize - 1) as usize;
        let cy = y.clamp(0, h as isize - 1) as usize;
        norm[cy * w + cx]
    };

    out.par_chunks_mut(w * 3).enumerate().for_each(|(y, out_row)| {
        let yi = y as isize;

        let shade_border = |x: usize, out_row: &mut [u16]| {
            let xi = x as isize;
            let color = cfa.color_at(x as u32, y as u32);
            let c0 = sample(xi, yi);

            let (r, g, b) = match color {
                0 => {
                    let g_val = (4.0 * c0
                        + 2.0 * (sample(xi - 1, yi) + sample(xi + 1, yi) + sample(xi, yi - 1) + sample(xi, yi + 1))
                        - (sample(xi - 2, yi) + sample(xi + 2, yi) + sample(xi, yi - 2) + sample(xi, yi + 2)))
                        * 0.125;
                    let b_val = (6.0 * c0
                        + 2.0 * (sample(xi - 1, yi - 1) + sample(xi + 1, yi - 1) + sample(xi - 1, yi + 1) + sample(xi + 1, yi + 1))
                        - 1.5 * (sample(xi - 2, yi) + sample(xi + 2, yi) + sample(xi, yi - 2) + sample(xi, yi + 2)))
                        * 0.125;
                    (c0, g_val, b_val)
                }
                2 => {
                    let g_val = (4.0 * c0
                        + 2.0 * (sample(xi - 1, yi) + sample(xi + 1, yi) + sample(xi, yi - 1) + sample(xi, yi + 1))
                        - (sample(xi - 2, yi) + sample(xi + 2, yi) + sample(xi, yi - 2) + sample(xi, yi + 2)))
                        * 0.125;
                    let r_val = (6.0 * c0
                        + 2.0 * (sample(xi - 1, yi - 1) + sample(xi + 1, yi - 1) + sample(xi - 1, yi + 1) + sample(xi + 1, yi + 1))
                        - 1.5 * (sample(xi - 2, yi) + sample(xi + 2, yi) + sample(xi, yi - 2) + sample(xi, yi + 2)))
                        * 0.125;
                    (r_val, g_val, c0)
                }
                _ => {
                    let horiz_is_red = cfa.color_at((x as u32) ^ 1, y as u32) == 0;
                    let horiz = (5.0 * c0
                        + 4.0 * (sample(xi - 1, yi) + sample(xi + 1, yi))
                        - (sample(xi - 1, yi - 1)
                            + sample(xi + 1, yi - 1)
                            + sample(xi - 1, yi + 1)
                            + sample(xi + 1, yi + 1)
                            + sample(xi - 2, yi)
                            + sample(xi + 2, yi))
                        + 0.5 * (sample(xi, yi - 2) + sample(xi, yi + 2)))
                        * 0.125;
                    let vert = (5.0 * c0
                        + 4.0 * (sample(xi, yi - 1) + sample(xi, yi + 1))
                        - (sample(xi - 1, yi - 1)
                            + sample(xi + 1, yi - 1)
                            + sample(xi - 1, yi + 1)
                            + sample(xi + 1, yi + 1)
                            + sample(xi, yi - 2)
                            + sample(xi, yi + 2))
                        + 0.5 * (sample(xi - 2, yi) + sample(xi + 2, yi)))
                        * 0.125;
                    if horiz_is_red {
                        (horiz, c0, vert)
                    } else {
                        (vert, c0, horiz)
                    }
                }
            };

            let (r, g, b) = (r.min(clip_limit), g.min(clip_limit), b.min(clip_limit));
            let sr = (m[0][0] * r + m[0][1] * g + m[0][2] * b).clamp(0.0, 1.0);
            let sg = (m[1][0] * r + m[1][1] * g + m[1][2] * b).clamp(0.0, 1.0);
            let sb = (m[2][0] * r + m[2][1] * g + m[2][2] * b).clamp(0.0, 1.0);

            let dst = x * 3;
            out_row[dst] = float_to_u16(sr);
            out_row[dst + 1] = float_to_u16(sg);
            out_row[dst + 2] = float_to_u16(sb);
        };

        if w < 5 || y < 2 || y + 2 >= h {
            for x in 0..w {
                shade_border(x, out_row);
            }
            return;
        }

        // Fast interior path: row slices guarantee all 5x5 offsets are in-bounds without clamping
        shade_border(0, out_row);
        shade_border(1, out_row);

        let r_m2 = &norm[(y - 2) * w..(y - 1) * w];
        let r_m1 = &norm[(y - 1) * w..y * w];
        let r_0 = &norm[y * w..(y + 1) * w];
        let r_p1 = &norm[(y + 1) * w..(y + 2) * w];
        let r_p2 = &norm[(y + 2) * w..(y + 3) * w];

        let c_even = cfa.color_at(0, y as u32);
        let c_odd = cfa.color_at(1, y as u32);
        let horiz_is_red_even = c_odd == 0;
        let horiz_is_red_odd = c_even == 0;

        for x in 2..(w - 2) {
            let is_odd = (x & 1) != 0;
            let color = if is_odd { c_odd } else { c_even };
            let c0 = r_0[x];

            let (r, g, b) = match color {
                0 => {
                    let g_val = (4.0 * c0
                        + 2.0 * (r_0[x - 1] + r_0[x + 1] + r_m1[x] + r_p1[x])
                        - (r_0[x - 2] + r_0[x + 2] + r_m2[x] + r_p2[x]))
                        * 0.125;
                    let b_val = (6.0 * c0
                        + 2.0 * (r_m1[x - 1] + r_m1[x + 1] + r_p1[x - 1] + r_p1[x + 1])
                        - 1.5 * (r_0[x - 2] + r_0[x + 2] + r_m2[x] + r_p2[x]))
                        * 0.125;
                    (c0, g_val, b_val)
                }
                2 => {
                    let g_val = (4.0 * c0
                        + 2.0 * (r_0[x - 1] + r_0[x + 1] + r_m1[x] + r_p1[x])
                        - (r_0[x - 2] + r_0[x + 2] + r_m2[x] + r_p2[x]))
                        * 0.125;
                    let r_val = (6.0 * c0
                        + 2.0 * (r_m1[x - 1] + r_m1[x + 1] + r_p1[x - 1] + r_p1[x + 1])
                        - 1.5 * (r_0[x - 2] + r_0[x + 2] + r_m2[x] + r_p2[x]))
                        * 0.125;
                    (r_val, g_val, c0)
                }
                _ => {
                    let diag = r_m1[x - 1] + r_m1[x + 1] + r_p1[x - 1] + r_p1[x + 1];
                    let horiz = (5.0 * c0
                        + 4.0 * (r_0[x - 1] + r_0[x + 1])
                        - (diag + r_0[x - 2] + r_0[x + 2])
                        + 0.5 * (r_m2[x] + r_p2[x]))
                        * 0.125;
                    let vert = (5.0 * c0
                        + 4.0 * (r_m1[x] + r_p1[x])
                        - (diag + r_m2[x] + r_p2[x])
                        + 0.5 * (r_0[x - 2] + r_0[x + 2]))
                        * 0.125;
                    let horiz_is_red = if is_odd { horiz_is_red_odd } else { horiz_is_red_even };
                    if horiz_is_red {
                        (horiz, c0, vert)
                    } else {
                        (vert, c0, horiz)
                    }
                }
            };

            // Clamp any MHC highlight overshoot to uniform neutral saturation before 3x3 cam->sRGB matrix
            let (r, g, b) = (r.min(clip_limit), g.min(clip_limit), b.min(clip_limit));
            let sr = (m[0][0] * r + m[0][1] * g + m[0][2] * b).clamp(0.0, 1.0);
            let sg = (m[1][0] * r + m[1][1] * g + m[1][2] * b).clamp(0.0, 1.0);
            let sb = (m[2][0] * r + m[2][1] * g + m[2][2] * b).clamp(0.0, 1.0);

            let dst = x * 3;
            out_row[dst] = float_to_u16(sr);
            out_row[dst + 1] = float_to_u16(sg);
            out_row[dst + 2] = float_to_u16(sb);
        }

        shade_border(w - 2, out_row);
        shade_border(w - 1, out_row);
    });

    LinearImage {
        width: bayer.width,
        height: bayer.height,
        data: out,
    }
}
