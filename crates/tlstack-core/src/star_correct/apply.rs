//! Redraws smeared stars as round points with the same light.

use super::draw::{covers, draw_stars};
use super::map::SmearMap;
use super::measure::{light_before_clipping, StarMeasure};
use super::{blur, cut, mad, radii, smooth, Mesh, SkyFrame, AREA, CORE_R, N, R};
use crate::image_buf::{float_to_u16, LinearImage};
use rayon::prelude::*;

/// Weaker corrections are left out.
const LEAST: f32 = 0.02;

/// From the first SNR to the second, a star changes from "smear out, round light in" to being
/// replaced as a whole: the smallest error in the shape of a bright star is larger than the noise,
/// and what is left of the smear shows as a dark or bright ring.
const WHOLE: (f32, f32) = (100.0, 300.0);

/// How far a corrected spot may fall below the sky, in units of the noise: one pixel, and the
/// mean of 3 x 3 pixels. The first alone would let a whole area sink that far.
const DARKEST: (f32, f32) = (2.0, 0.7);

/// The round star may hold this many times the light of the smeared one, to look as bright after
/// clipping. More would only widen its faint rim.
const MOST_ADDED: f32 = 4.0;

/// What to do with one star.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StarFix {
    pub x: f32,
    pub y: f32,
    /// 0 leaves the star alone, 1 redraws it.
    pub strength: f32,
    /// Signal to noise on one stack, averaged over the stacks seen.
    pub mean_snr: f32,
    pub clip: f32,
    /// As in [`StarMeasure::amps`].
    pub amps: [[f32; 2]; 3],
    /// As in [`StarMeasure::light`].
    pub light: [f32; 3],
}

/// How much of the correction a star gets: more where the lens smears more, for a surer
/// measurement and for a star that is not lost in the light of others. Bright stars show their
/// smear more, so they are corrected from a smaller smear on.
pub fn strength(smear: f32, near: f32, mean_snr: f32, effective_snr: f32, clip: f32) -> f32 {
    let bright = smooth(100.0, 600.0, mean_snr).max(clip * smooth(30.0, 60.0, mean_snr));
    smooth(0.10, 0.25 - 0.07 * bright, smear) * smooth(5.0, 25.0, effective_snr) * smooth(1.0, 2.5, near)
}

/// The corrections when there is only one stack.
pub fn fixes_from_one_frame(stars: &[StarMeasure]) -> Vec<StarFix> {
    stars
        .iter()
        .map(|s| StarFix {
            x: s.x,
            y: s.y,
            strength: strength(s.smear, s.near, s.snr, s.snr, s.clip),
            mean_snr: s.snr,
            clip: s.clip,
            amps: s.amps,
            light: s.light,
        })
        .collect()
}

/// Mix of two versions of a picture. 0 and 1 give exactly one of them.
pub fn blend(plain: &LinearImage, corrected: &LinearImage, amount: f32) -> LinearImage {
    if amount <= 0.0 {
        return plain.clone();
    }
    if amount >= 1.0 {
        return corrected.clone();
    }
    let mut out = plain.clone();
    out.data.par_iter_mut().zip(&corrected.data).for_each(|(p, c)| {
        *p = (*p as f32 + amount * (*c as f32 - *p as f32)).round() as u16;
    });
    out
}

/// Correct `img`, the picture `frame` was made from. Ground pixels stay as they are.
pub fn apply_fixes(img: &mut LinearImage, frame: &SkyFrame, map: &SmearMap, fixes: &[StarFix]) {
    let fixes: Vec<StarFix> = fixes.iter().copied().filter(|f| f.strength > LEAST).collect();
    if fixes.is_empty() {
        return;
    }
    let (w, h) = (frame.w, frame.h);
    let fade = ridge_fade(&frame.sky, w, h);
    let pick = |keep: &dyn Fn(&StarFix) -> bool| fixes.iter().copied().filter(|f| keep(f)).collect::<Vec<_>>();
    // The clipped part of a star says nothing about its light: there the star is drawn anew.
    let is_clipped = |f: &StarFix| f.clip > 0.01 && f.mean_snr > 30.0;
    let clipped = pick(&is_clipped);
    // A correction of half the strength is half way between the old picture and the full one,
    // everywhere. If a weak one did more, a star would jump when its correction starts.
    let brightest = pick(&|f| f.mean_snr > WHOLE.0);
    let anew = |f: &StarFix| smooth(WHOLE.0, WHOLE.1, f.mean_snr) * f.strength;
    let clip_near = discs(&clipped, (w, h), (R - 3) as f32, |f| f.strength);
    let bright_near = discs(&brightest, (w, h), (R - 2) as f32, anew);

    // How far each pixel is clipped, close to the clipped stars.
    let mut clip = vec![0.0f32; if clipped.is_empty() { 0 } else { w * h }];
    clip.par_iter_mut().enumerate().for_each(|(i, c)| {
        if clip_near[i] > 0.0 && fade[i] >= 1.0 {
            *c = smooth(0.75, 0.95, around(w, h, i, 1, |k| frame.peak(k)));
        }
    });

    let target = map.target();
    // Planes that are filled again for each colour.
    let (mut moved, mut redrawn, mut own, mut all, mut new) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for c in 0..3 {
        let plane = &frame.rgb[c];
        let level = &frame.level[c];
        // The round star is higher and loses more to clipping, so it needs more light to look the
        // same. How much depends on its place between the pixels.
        let height = target.iter().copied().fold(0.0, f32::max);
        let mut fixes = fixes.clone();
        let whiter: Vec<bool> = fixes
            .par_iter_mut()
            .map(|f| {
                let seen = f.light[c];
                let white = 1.0 - level.at((f.x.max(0.0) as usize).min(w - 1), (f.y.max(0.0) as usize).min(h - 1));
                if seen * height <= 0.9 * white {
                    return false;
                }
                let mut placed = [0.0; AREA];
                cut(target, (N, N), R as f32 - f.x.fract(), R as f32 - f.y.fract(), &mut placed);
                let most = MOST_ADDED * f.amps[c][0].max(f.amps[c][1]);
                f.light[c] = light_before_clipping(&placed, white, seen).min(most);
                true
            })
            .collect();
        let clipped: Vec<StarFix> = fixes.iter().copied().filter(is_clipped).collect();
        // These are clipped first and then mixed in by their strength.
        let mut white = Vec::new();
        for (f, _) in fixes.iter_mut().zip(whiter).filter(|(_, whiter)| *whiter) {
            white.push(*f);
            f.light[c] = 0.0;
        }
        let noise = Mesh::new((w, h), &frame.sky, |i| plane[i] - level.at(i % w, i / w), mad);
        // Each star is `core` and `wings` times its shape, and `round` parts of its light round.
        let draw = |out: &mut Vec<f32>, stars: &[StarFix], parts: &(dyn Fn(&StarFix) -> [f32; 3] + Sync)| {
            let at: Vec<(f32, f32)> = stars.iter().map(|f| (f.x, f.y)).collect();
            draw_stars(out, (w, h), &at, |i, out| {
                let f = &stars[i];
                map.shape_at(f.x, f.y, c + 1, out);
                let [round, core, wings] = parts(f);
                for ((v, r), t) in out.iter_mut().zip(radii()).zip(target) {
                    *v = *v * if *r < CORE_R { core } else { wings } + round * f.light[c] * t;
                }
            });
        };
        draw(&mut moved, &fixes, &|f| [f.strength, -f.strength * f.amps[c][0], -f.strength * f.amps[c][1]]);
        let whole = |round: &mut Vec<f32>, stars: &[StarFix]| {
            draw(round, stars, &|_| [1.0, 0.0, 0.0]);
            // Where nothing is drawn, nothing can be too bright.
            round.par_iter_mut().enumerate().filter(|(_, v)| **v != 0.0).for_each(|(i, v)| {
                *v = v.min(1.0 - level.at(i % w, i / w));
            });
        };
        if !white.is_empty() {
            let near = discs(&white, (w, h), (R + 1) as f32, |f| f.strength);
            whole(&mut own, &white);
            moved.par_iter_mut().zip(&own).zip(near).for_each(|((m, r), s)| *m += s * r);
        }
        if !clipped.is_empty() {
            whole(&mut redrawn, &clipped);
        }
        let share = if brightest.is_empty() {
            Vec::new()
        } else {
            draw(&mut own, &brightest, &|f| [0.0, f.amps[c][0], f.amps[c][1]]);
            let mut share = vec![0.0f32; w * h];
            share.par_iter_mut().enumerate().for_each(|(i, s)| {
                if bright_near[i] > 0.0 {
                    let seen = around(w, h, i, 2, |k| own[k]) / noise.at(i % w, i / w).max(1e-9);
                    *s = smooth(1.5, 3.0, seen) * bright_near[i];
                }
            });
            let mut share = blur(&share, w, h);
            share.par_iter_mut().zip(&fade).for_each(|(s, f)| *s *= f);
            // Fainter stars in the same place are drawn as well.
            let there: Vec<StarFix> =
                fixes.par_iter().copied().filter(|f| covers((w, h), (f.x, f.y), |i| share[i] > 0.0)).collect();
            draw(&mut all, &there, &|f| [0.0, f.amps[c][0], f.amps[c][1]]);
            share
        };
        new.resize(w * h, 0.0);
        new.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
            line.copy_from_slice(&plane[y * w..][..w]);
            let (mut bg, mut sigma) = (vec![0.0; w], vec![0.0; w]);
            level.row(y, &mut bg);
            noise.row(y, &mut sigma);
            for x in 0..w {
                let i = y * w + x;
                if !frame.sky[i] {
                    continue;
                }
                let old = plane[i];
                let mut v = old + moved[i] * fade[i];
                let mut replaced = 0.0f32;
                if !share.is_empty() && share[i] > 0.0 {
                    // What neither the smeared nor the round stars explain.
                    let rest = old - bg[x] - all[i];
                    v += share[i] * (rest.clamp(-1.5 * sigma[x], 1.5 * sigma[x]) - rest);
                    replaced = share[i];
                }
                if !clip.is_empty() && clip[i] > 0.0 {
                    v += clip[i] * (old + clip_near[i] * (bg[x] + redrawn[i] - old) - v);
                    replaced = replaced.max(clip[i]);
                }
                if v == old {
                    continue;
                }
                // Never a hole in the sky, and no dark spot in a clipped star that is not redrawn.
                v = v.max(old.min(bg[x] - DARKEST.0 * sigma[x]));
                if v < old && replaced < LEAST && frame.clipped_near(x, y, 2) {
                    v = old;
                }
                line[x] = v;
            }
        });
        img.data.par_chunks_mut(3 * w).enumerate().for_each(|(y, line)| {
            let (mut bg, mut sigma) = (vec![0.0; w], vec![0.0; w]);
            level.row(y, &mut bg);
            noise.row(y, &mut sigma);
            for x in 0..w {
                let (old, mut v) = (plane[y * w + x], new[y * w + x]);
                if v == old {
                    continue;
                }
                if v < old {
                    let missing = bg[x] - DARKEST.1 * sigma[x] - mean_around(&new, (w, h), (x, y));
                    v = (v + missing.max(0.0)).min(old);
                }
                line[3 * x + c] = float_to_u16(v);
            }
        });
    }
}

/// The highest value within `reach` pixels (a square) of pixel `i`.
fn around(w: usize, h: usize, i: usize, reach: usize, value: impl Fn(usize) -> f32) -> f32 {
    let (x, y) = (i % w, i / w);
    let mut top = f32::MIN;
    for yy in y.saturating_sub(reach)..(y + reach + 1).min(h) {
        for xx in x.saturating_sub(reach)..(x + reach + 1).min(w) {
            top = top.max(value(yy * w + xx));
        }
    }
    top
}

/// The mean of the 3 x 3 pixels around a place, fewer at the edge of the frame.
fn mean_around(plane: &[f32], (w, h): (usize, usize), (x, y): (usize, usize)) -> f32 {
    let (across, down) = (x.saturating_sub(1)..(x + 2).min(w), y.saturating_sub(1)..(y + 2).min(h));
    let count = across.len() * down.len();
    down.map(|yy| plane[yy * w + across.start..yy * w + across.end].iter().sum::<f32>()).sum::<f32>() / count as f32
}

/// A plane with a filled disc around each star; the highest value counts where discs overlap.
fn discs(stars: &[StarFix], (w, h): (usize, usize), radius: f32, value: impl Fn(&StarFix) -> f32) -> Vec<f32> {
    if stars.is_empty() {
        return Vec::new();
    }
    let stars: Vec<(f32, f32, f32)> = stars.iter().map(|s| (s.x.round(), s.y.round(), value(s))).collect();
    let span = |c: f32| (c - radius).max(0.0) as usize..((c + radius).max(-1.0) + 1.0) as usize;
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(64 * w).enumerate().for_each(|(band, rows)| {
        let (first, end) = (64 * band, 64 * band + rows.len() / w);
        for &(cx, cy, v) in &stars {
            let (across, down) = (span(cx), span(cy));
            for y in down.start.max(first)..down.end.min(end) {
                for x in across.start..across.end.min(w) {
                    if (x as f32 - cx).hypot(y as f32 - cy) <= radius {
                        let o = &mut rows[(y - first) * w + x];
                        *o = o.max(v);
                    }
                }
            }
        }
    });
    out
}

/// 0 up to 4 px from the ground, 1 from 24 px on.
fn ridge_fade(sky: &[bool], w: usize, h: usize) -> Vec<f32> {
    const FAR: usize = 24;
    if sky.par_iter().all(|s| *s) {
        return vec![1.0; w * h];
    }
    // Squared distance to the ground along the row, then over the rows around.
    let most = ((FAR + 1) * (FAR + 1)) as u16;
    let mut across = vec![most; w * h];
    across.par_chunks_mut(w).zip(sky.par_chunks(w)).for_each(|(out, line)| {
        for back in [false, true] {
            let mut d = FAR + 1;
            for k in 0..w {
                let x = if back { w - 1 - k } else { k };
                d = if line[x] { (d + 1).min(FAR + 1) } else { 0 };
                out[x] = out[x].min((d * d) as u16);
            }
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, line)| {
        let mut best = vec![most; w];
        for yy in y.saturating_sub(FAR)..(y + FAR + 1).min(h) {
            let down = (y.abs_diff(yy) * y.abs_diff(yy)) as u16;
            best.iter_mut().zip(&across[yy * w..]).for_each(|(b, a)| *b = (*b).min(a + down));
        }
        line.iter_mut().zip(best).for_each(|(o, b)| *o = (((b as f32).sqrt() - 4.0) / 20.0).clamp(0.0, 1.0));
    });
    out
}

#[cfg(test)]
mod tests {
    use super::super::measure::measure_stars;
    use super::super::testsky::{draw, edge_coma, light, sky, Shape, TestSky, TrueStar, NOISE};
    use super::super::PartialMap;
    use super::*;
    use crate::image_buf::SkyMask;

    const W: u32 = 1344;
    const H: u32 = 1008;

    fn map_of(img: &LinearImage) -> SmearMap {
        SmearMap::merge(&[PartialMap::learn(&SkyFrame::new(img, None))]).unwrap()
    }

    fn correct(img: &LinearImage, mask: Option<&SkyMask>, map: &SmearMap) -> LinearImage {
        let frame = SkyFrame::new(img, mask);
        let mut out = img.clone();
        apply_fixes(&mut out, &frame, map, &fixes_from_one_frame(&measure_stars(&frame, map)));
        out
    }

    /// Lone stars in the smeared part of a sky, brighter than `least`.
    fn lone(stars: &[TrueStar], least: f32) -> Vec<TrueStar> {
        let inside = |s: &TrueStar| s.x > 0.75 * W as f32 && s.x < W as f32 - 30.0 && s.y > 30.0 && s.y < H as f32 - 30.0;
        stars
            .iter()
            .filter(|s| s.flux > least && inside(s))
            .filter(|s| {
                let close = |o: &&TrueStar| (o.x - s.x).hypot(o.y - s.y) < 30.0;
                stars.iter().filter(close).map(|o| o.flux).sum::<f32>() < 1.05 * s.flux
            })
            .copied()
            .collect()
    }

    #[test]
    fn wings_go_back_into_the_star() {
        // Summed over the stars: the wings of one star are only a few times above the noise.
        let (mut checked, mut wings, mut left, mut all, mut now) = (0, 0.0, 0.0, 0.0, 0.0);
        for seed in 310..313 {
            let TestSky { image, stars } = sky(W, H, seed, edge_coma);
            let map = map_of(&image);
            let after = correct(&image, None, &map);
            for s in lone(&stars, 0.5).iter().filter(|s| map.smear_at(s.x, s.y) > 0.30) {
                let at = (s.x, s.y);
                wings += light(&image, at, 1, 4.0, 12.0) / s.flux;
                left += light(&after, at, 1, 4.0, 12.0) / s.flux;
                all += light(&image, at, 1, 0.0, 14.0) / s.flux;
                now += light(&after, at, 1, 0.0, 14.0) / s.flux;
                checked += 1;
            }
        }
        assert!(checked >= 12, "{checked}");
        assert!(left < 0.3 * wings, "wings {wings} to {left}");
        assert!((now / all - 1.0).abs() < 0.05, "light {all} to {now}");
    }

    #[test]
    fn no_new_stars_and_no_holes() {
        let TestSky { image, stars } = sky(W, H, 32, edge_coma);
        let map = map_of(&image);
        let after = correct(&image, None, &map);
        let (frame, changed) = (SkyFrame::new(&image, None), SkyFrame::new(&after, None));
        // Look for round points: the corrected stars no longer have the shapes of the map.
        let regions = map.cols * map.rows;
        let round = SmearMap::from_raw(W as usize, H as usize, map.target().repeat(4 * regions), map.target(), vec![0.0; regions]);
        let before = measure_stars(&frame, &round);
        let found = measure_stars(&changed, &round);
        assert!(found.len() > 300);
        let new: Vec<f32> = found
            .iter()
            .filter(|s| {
                let near = |x: f32, y: f32| (x - s.x).hypot(y - s.y) < 3.0;
                !stars.iter().any(|t| near(t.x, t.y)) && !before.iter().any(|b| near(b.x, b.y))
            })
            .map(|s| s.snr)
            .collect();
        // A bump of the noise may just pass the limit of the finder.
        assert!(new.len() * 100 <= found.len() && new.iter().all(|snr| *snr < 8.0), "new stars: {new:?}");
        for c in 0..3 {
            for (i, (old, new)) in frame.rgb[c].iter().zip(&changed.rgb[c]).enumerate() {
                let floor = frame.level[c].at(i % W as usize, i / W as usize) - 3.0 * NOISE;
                assert!(*new >= floor.min(*old) - 2e-5, "a hole at pixel {i}: {old} to {new}");
            }
        }
    }

    #[test]
    fn ground_is_bit_identical() {
        let image = sky(W, H, 33, edge_coma).image;
        // The ridge falls from the left edge to the right one, through the smeared stars.
        let mask = SkyMask::from_horizon_line(W, H, 950.0, 420.0, 3.0);
        let after = correct(&image, Some(&mask), &map_of(&image));
        let mut changed = 0;
        for (i, (old, new)) in image.data.chunks(3).zip(after.data.chunks(3)).enumerate() {
            if old != new {
                changed += 1;
                assert!(mask.alpha[i] >= 0.70, "ground pixel {i} changed");
            }
        }
        assert!(changed > 1000);
    }

    #[test]
    fn clipped_star_is_round_and_clean() {
        // From several stacks, as in an export: for a star this bright the noise of the map counts.
        let parts: Vec<PartialMap> = (340..344)
            .map(|seed| PartialMap::learn(&SkyFrame::new(&sky(W, H, seed, edge_coma).image, None)))
            .collect();
        let map = SmearMap::merge(&parts).unwrap();
        let shape = |_: f32, _: f32| edge_coma(0.88, 0.5);
        let (x, y) = (1180.3f32, 500.6f32);
        let star = TrueStar::new(x, y, 2.0 / shape(0.0, 0.0).at(0.0, 0.0), [1.0; 3]);
        let image = draw(W, H, &[star], 34, shape);
        assert!(image.data.contains(&u16::MAX));
        let soft = |img: &LinearImage| {
            let frame = SkyFrame::new(img, None);
            blur(&frame.light, frame.w, frame.h)
        };
        let (soft, empty, w) = (soft(&correct(&image, None, &map)), soft(&draw(W, H, &[], 34, shape)), W as usize);
        let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
        let (mut mx, mut my, mut sum) = (0.0, 0.0, 0.0);
        for pass in 0..2 {
            for py in 480..522usize {
                for px in 1160..1202usize {
                    let r = (px as f32 - x).hypot(py as f32 - y);
                    let v = soft[py * w + px];
                    if r < 20.0 {
                        // Smoothed, against the same sky without the star, in units of the pixel noise.
                        let dark = (empty[py * w + px] - v) / NOISE;
                        assert!(dark < 1.5, "dark at {px},{py}: {dark}");
                    }
                    if r < 7.0 && pass == 0 {
                        mx += v * px as f32;
                        my += v * py as f32;
                        sum += v;
                    } else if r < 7.0 {
                        let (dx, dy) = (px as f32 - mx / sum, py as f32 - my / sum);
                        xx += v * dx * dx;
                        yy += v * dy * dy;
                        xy += v * dx * dy;
                    }
                }
            }
        }
        let uneven = ((xx - yy).powi(2) + 4.0 * xy * xy).sqrt() / (xx + yy);
        assert!(uneven < 0.12, "ellipticity {uneven}");
    }

    #[test]
    fn a_smear_unlike_the_map_leaves_no_dark_ring() {
        // The map knows the mean of a region; a star inside it is smeared in a slightly other direction.
        let map = map_of(&sky(W, H, 41, edge_coma).image);
        let turned = |_: f32, _: f32| Shape::coma(0.55, 0.5);
        let stars: Vec<TrueStar> = (0..12)
            .map(|k| TrueStar::new(1130.3 + 60.0 * (k % 3) as f32, 200.4 + 150.0 * (k / 3) as f32, 0.6 + 0.3 * k as f32, [1.0; 3]))
            .collect();
        let soft = |img: &LinearImage| {
            let frame = SkyFrame::new(img, None);
            blur(&frame.light, frame.w, frame.h)
        };
        let after = correct(&draw(W, H, &stars, 42, turned), None, &map);
        let (soft, empty) = (soft(&after), soft(&draw(W, H, &[], 42, turned)));
        let darkest = |s: &TrueStar| {
            let near = |i: &usize| ((i % W as usize) as f32 - s.x).hypot((i / W as usize) as f32 - s.y) < 16.0;
            (0..soft.len()).filter(near).map(|i| (empty[i] - soft[i]) / NOISE).fold(0.0, f32::max)
        };
        let dark: Vec<f32> = stars.iter().map(darkest).collect();
        assert!(dark.iter().all(|d| *d < 1.1), "darker than the sky, in units of the noise: {dark:.2?}");
    }

    /// A map from several stacks, as in an export: for very bright stars its noise counts.
    fn sure_map() -> SmearMap {
        let parts: Vec<PartialMap> = (340..344)
            .map(|seed| PartialMap::learn(&SkyFrame::new(&sky(W, H, seed, edge_coma).image, None)))
            .collect();
        SmearMap::merge(&parts).unwrap()
    }

    #[test]
    fn clipped_stars_keep_their_light_and_colour() {
        let map = sure_map();
        let top = edge_coma(0.88, 0.5).at(0.0, 0.0);
        for (k, peak) in [1.5, 3.0, 6.0, 12.0, 25.0].into_iter().enumerate() {
            for colour in [[1.0; 3], [1.6, 1.0, 0.5], [0.6, 1.0, 1.5]] {
                let star = TrueStar::new(1180.3, 500.6, peak / top, colour);
                let image = draw(W, H, &[star], 50 + k as u64, |_, _| edge_coma(0.88, 0.5));
                let after = correct(&image, None, &map);
                assert!(image.data != after.data);
                for c in 0..3 {
                    let [a, b] = [&image, &after].map(|img| light(img, (star.x, star.y), c, 0.0, 14.0));
                    assert!((b / a - 1.0).abs() < 0.08, "peak {peak} {colour:?}, colour {c}: light {a} to {b}");
                }
            }
        }
    }

    #[test]
    fn clipped_light_does_not_depend_on_the_place_between_pixels() {
        // In a sequence a star moves over the pixels. Its round version is higher than the smeared
        // one, so more of it is clipped, and more so on the middle of a pixel.
        let map = sure_map();
        let shape = |_: f32, _: f32| edge_coma(0.88, 0.5);
        for peak in [0.7, 1.0, 1.6, 4.0] {
            let mut kept = Vec::new();
            for (dx, dy) in [(0.0, 0.0), (0.25, 0.0), (0.5, 0.0), (0.25, 0.25), (0.5, 0.25), (0.5, 0.5)] {
                let star = TrueStar::new(1180.0 + dx, 500.0 + dy, peak / shape(0.0, 0.0).at(0.0, 0.0), [1.0; 3]);
                let image = draw(W, H, &[star], 70, shape);
                let mut fixes = fixes_from_one_frame(&measure_stars(&SkyFrame::new(&image, None), &map));
                fixes.retain(|f| (f.x - star.x).hypot(f.y - star.y) < 2.0);
                let mut after = image.clone();
                apply_fixes(&mut after, &SkyFrame::new(&image, None), &map, &fixes);
                kept.push(light(&after, (star.x, star.y), 1, 0.0, 6.0) / light(&image, (star.x, star.y), 1, 0.0, 14.0));
            }
            let (low, high) = (kept.iter().copied().fold(f32::MAX, f32::min), kept.iter().copied().fold(0.0, f32::max));
            assert!(high - low < 0.02, "peak {peak}: {kept:.3?}");
        }
    }

    #[test]
    fn a_faint_star_in_the_tail_of_a_bright_one_stays() {
        let map = sure_map();
        let shape = |_: f32, _: f32| edge_coma(0.88, 0.5);
        let bright = TrueStar::new(1180.3, 500.6, 4.0, [1.0; 3]);
        let faint = TrueStar::new(1180.3 + 9.0 * 0.6f32.cos(), 500.6 + 9.0 * 0.6f32.sin(), 0.4, [1.0; 3]);
        let [with, without] = [&[bright, faint][..], &[bright]].map(|s| correct(&draw(W, H, s, 61, shape), None, &map));
        let kept = light(&with, (faint.x, faint.y), 1, 0.0, 4.0) - light(&without, (faint.x, faint.y), 1, 0.0, 4.0);
        assert!((0.75..1.25).contains(&(kept / faint.flux)), "{kept} of {}", faint.flux);
    }

    #[test]
    fn half_a_correction_of_a_bright_star_is_half() {
        let map = sure_map();
        let star = TrueStar::new(1180.3, 500.6, 4.0, [1.0; 3]);
        let image = draw(W, H, &[star], 62, |_, _| edge_coma(0.88, 0.5));
        let frame = SkyFrame::new(&image, None);
        let wings = |strength: f32| {
            let mut fixes = fixes_from_one_frame(&measure_stars(&frame, &map));
            fixes.iter_mut().for_each(|f| f.strength = f.strength.min(strength));
            let mut out = image.clone();
            apply_fixes(&mut out, &frame, &map, &fixes);
            light(&out, (star.x, star.y), 1, 4.0, 12.0)
        };
        let share = (wings(0.0) - wings(0.5)) / (wings(0.0) - wings(1.0));
        assert!((0.4..0.6).contains(&share), "{share}");
    }

    #[test]
    fn a_weak_correction_is_a_mix_of_before_and_after() {
        // Strengths change slowly along the frame. If a weak one did more than its share, a star
        // would jump when its correction starts.
        let map = sure_map();
        let turned = |_: f32, _: f32| Shape::coma(0.55, 0.5);
        for peak in [0.5, 0.9, 1.6, 4.0] {
            let star = TrueStar::new(1180.3, 500.6, peak / turned(0.0, 0.0).at(0.0, 0.0), [1.4, 1.0, 0.7]);
            let image = draw(W, H, &[star], 66, turned);
            let frame = SkyFrame::new(&image, None);
            let mut fixes = fixes_from_one_frame(&measure_stars(&frame, &map));
            fixes.retain(|f| (f.x - star.x).hypot(f.y - star.y) < 2.0);
            let mut with = |strength: f32| {
                fixes.iter_mut().for_each(|f| f.strength = strength);
                let mut out = image.clone();
                apply_fixes(&mut out, &frame, &map, &fixes);
                out
            };
            let full = with(1.0);
            for strength in [0.03, 0.1, 0.3, 0.6] {
                let (part, mix) = (with(strength), blend(&image, &full, strength));
                let off = part.data.iter().zip(&mix.data).map(|(a, b)| a.abs_diff(*b)).max().unwrap() as f32 / 65535.0;
                assert!(off < 4.0 * NOISE, "peak {peak}, strength {strength}: {off}");
            }
        }
    }

    #[test]
    fn the_moon_is_left_alone() {
        let map = sure_map();
        for radius in [12.0f32, 45.0] {
            let mut image = draw(W, H, &[], 63, edge_coma);
            for (i, p) in image.data.chunks_mut(3).enumerate() {
                let r = ((i % W as usize) as f32 - 1180.0).hypot((i / W as usize) as f32 - 500.0);
                // White, with a soft edge.
                p.iter_mut().for_each(|v| *v = (*v).max(float_to_u16((radius + 1.0 - r) / 2.0)));
            }
            let after = correct(&image, None, &map);
            let changed = (0..image.data.len())
                .filter(|i| ((i / 3 % W as usize) as f32 - 1180.0).hypot((i / 3 / W as usize) as f32 - 500.0) < radius + 1.0)
                .filter(|i| image.data[*i] != after.data[*i])
                .count();
            assert_eq!(changed, 0, "radius {radius}");
        }
    }

    #[test]
    fn a_colour_without_starlight_stays_as_it_is() {
        // As through a narrowband filter: the stars are in red and green, blue holds only noise.
        let no_blue = |s: &TrueStar| TrueStar { rgb: [s.rgb[0], s.rgb[1], 0.0], ..*s };
        for blank in [false, true] {
            let stars: Vec<TrueStar> = sky(W, H, 64, edge_coma).stars.iter().map(no_blue).collect();
            let mut image = draw(W, H, &stars, 64, edge_coma);
            if blank {
                image.data.iter_mut().skip(2).step_by(3).for_each(|v| *v = 0);
            }
            let after = correct(&image, None, &map_of(&image));
            assert!(image.data != after.data);
            // The map of that colour is noise, so a pixel in some thousands may move a little.
            let moved = |limit: f32| {
                let far = |i: &usize| image.data[*i].abs_diff(after.data[*i]) as f32 / 65535.0 > limit * NOISE;
                (2..image.data.len()).step_by(3).filter(far).count()
            };
            assert!(moved(1.0) < 140 && moved(4.0) == 0, "blank {blank}: {} pixels", moved(1.0));
        }
    }

    #[test]
    fn colour_is_kept() {
        let map = map_of(&sky(W, H, 35, edge_coma).image);
        for (k, colour) in [[1.5, 1.0, 0.6], [0.7, 1.0, 1.5]].into_iter().enumerate() {
            let star = TrueStar::new(1150.4, 300.7, 1.5, colour);
            let image = draw(W, H, &[star], 35 + k as u64, edge_coma);
            let after = correct(&image, None, &map);
            assert!(image.data != after.data);
            let ratio = |img: &LinearImage, c: usize| light(img, (star.x, star.y), c, 0.0, 14.0) / light(img, (star.x, star.y), 1, 0.0, 14.0);
            for c in [0, 2] {
                let (a, b) = (ratio(&image, c), ratio(&after, c));
                assert!((b / a - 1.0).abs() < 0.02, "colour {c}: {a} to {b}");
            }
        }
    }

    #[test]
    fn strength_follows_smear_noise_and_neighbours() {
        assert_eq!(strength(0.10, 10.0, 50.0, 50.0, 0.0), 0.0);
        // A quarter of the light out of place is plain to see (14 mm lens, corners).
        assert_eq!(strength(0.25, 10.0, 50.0, 50.0, 0.0), 1.0);
        assert_eq!(strength(0.35, 10.0, 5.0, 5.0, 0.0), 0.0);
        assert_eq!(strength(0.35, 1.0, 50.0, 50.0, 0.0), 0.0);
        // History makes a faint star sure, and a bright star is corrected from a smaller smear on.
        assert!(strength(0.35, 10.0, 8.0, 18.0, 0.0) > strength(0.35, 10.0, 8.0, 8.0, 0.0) + 0.3);
        assert!(strength(0.18, 10.0, 700.0, 700.0, 0.0) > strength(0.18, 10.0, 90.0, 90.0, 0.0) + 0.3);
    }

    #[test]
    fn blend_mixes_and_keeps_the_ends() {
        let make = |v: u16| LinearImage { width: 2, height: 1, data: vec![v, 0, 100, 7, 65535, v] };
        let (a, b) = (make(1000), make(3001));
        assert_eq!(blend(&a, &b, 0.0).data, a.data);
        assert_eq!(blend(&a, &b, 1.0).data, b.data);
        assert_eq!(blend(&a, &b, 0.5).data, [2001, 0, 100, 7, 65535, 2001]);
    }

    #[test]
    fn a_frame_of_round_stars_stays_nearly_untouched() {
        let map = map_of(&sky(W, H, 37, edge_coma).image);
        // The left third is sharp, so nothing there may change visibly.
        let image = sky(W, H, 38, |_, _| Shape::round()).image;
        let after = correct(&image, None, &map);
        for y in 0..H as usize {
            for x in 0..W as usize / 4 {
                let i = (y * W as usize + x) * 3 + 1;
                let d = (image.data[i] as f32 - after.data[i] as f32).abs() / 65535.0;
                assert!(d < 3.0 * NOISE, "{x},{y}: {d}");
            }
        }
    }
}
