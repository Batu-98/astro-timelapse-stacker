//! Redraws smeared stars as round points with the same light.

use super::draw::draw_stars;
use super::map::SmearMap;
use super::measure::StarMeasure;
use super::{blur, mad, radii, smooth, Mesh, SkyFrame, CORE_R, R};
use crate::image_buf::{float_to_u16, LinearImage};
use rayon::prelude::*;

/// Weaker corrections are left out.
const LEAST: f32 = 0.02;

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
}

/// How much of the correction a star gets: more where the lens smears more, for a surer
/// measurement and for a star that is not lost in the light of others. Bright stars show their
/// smear more, so they are corrected from a smaller smear on.
pub fn strength(smear: f32, near: f32, mean_snr: f32, effective_snr: f32, clip: f32) -> f32 {
    let bright = smooth(100.0, 600.0, mean_snr).max(clip * smooth(30.0, 60.0, mean_snr));
    smooth(0.10, 0.35 - 0.17 * bright, smear) * smooth(5.0, 25.0, effective_snr) * smooth(1.0, 2.5, near)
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
    let clipped = pick(&|f| f.clip > 0.01 && f.mean_snr > 30.0);
    // The smallest error in the shape of a very bright star is larger than the noise. It is
    // replaced as a whole.
    let brightest = pick(&|f| f.mean_snr > 400.0);
    let anew = |f: &StarFix| smooth(400.0, 800.0, f.mean_snr) * smooth(0.1, 0.5, f.strength);
    let clip_near = discs(&clipped, (w, h), (R - 3) as f32, |_| 1.0);
    let bright_near = discs(&brightest, (w, h), (R - 2) as f32, anew);

    // How far each pixel is clipped, close to the clipped stars.
    let mut clip = vec![0.0f32; if clipped.is_empty() { 0 } else { w * h }];
    clip.par_iter_mut().enumerate().for_each(|(i, c)| {
        if clip_near[i] > 0.0 && fade[i] >= 1.0 {
            *c = smooth(0.75, 0.95, around(w, h, i, 1, |k| frame.peak(k)));
        }
    });

    let target = map.target();
    for c in 0..3 {
        let plane = &frame.rgb[c];
        let level = &frame.level[c];
        let noise = Mesh::new((w, h), &frame.sky, |i| plane[i] - level.at(i % w, i / w), mad);
        // Each star is `core` and `wings` times its shape, and `round` parts of its light round.
        let draw = |stars: &[StarFix], parts: &(dyn Fn(&StarFix) -> [f32; 3] + Sync)| {
            let at: Vec<(f32, f32)> = stars.iter().map(|f| (f.x, f.y)).collect();
            draw_stars((w, h), &at, |i, out| {
                let f = &stars[i];
                map.shape_at(f.x, f.y, c + 1, out);
                let [round, core, wings] = parts(f);
                let mut light = 0.0;
                for (v, r) in out.iter_mut().zip(radii()) {
                    let inner = *r < CORE_R;
                    light += *v * f.amps[c][usize::from(!inner)];
                    *v *= if inner { core } else { wings };
                }
                out.iter_mut().zip(target).for_each(|(v, t)| *v += round * light * t);
            })
        };
        let moved = draw(&fixes, &|f| [f.strength, -f.strength * f.amps[c][0], -f.strength * f.amps[c][1]]);
        let redrawn = if clipped.is_empty() {
            Vec::new()
        } else {
            draw(&clipped, &|f| [f.strength, (1.0 - f.strength) * f.amps[c][0], (1.0 - f.strength) * f.amps[c][1]])
        };
        let (own, round, share) = if brightest.is_empty() {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let own = draw(&brightest, &|f| [0.0, f.amps[c][0], f.amps[c][1]]);
            let mut share = vec![0.0f32; w * h];
            share.par_iter_mut().enumerate().for_each(|(i, s)| {
                if bright_near[i] > 0.0 {
                    let seen = around(w, h, i, 2, |k| own[k]) / noise.at(i % w, i / w).max(1e-9);
                    *s = smooth(1.5, 3.0, seen) * bright_near[i];
                }
            });
            let mut share = blur(&share, w, h);
            share.par_iter_mut().zip(&fade).for_each(|(s, f)| *s *= f);
            (own, draw(&brightest, &|_| [1.0, 0.0, 0.0]), share)
        };
        img.data.par_chunks_mut(3 * w).enumerate().for_each(|(y, line)| {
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
                if !redrawn.is_empty() && clip[i] > 0.0 {
                    replaced = clip[i];
                    v = (1.0 - replaced) * v + replaced * (bg[x] + redrawn[i]);
                }
                if !share.is_empty() && share[i] > 0.0 {
                    let rest = (old - bg[x] - own[i]).clamp(-1.5 * sigma[x], 1.5 * sigma[x]);
                    v = (1.0 - share[i]) * v + share[i] * (bg[x] + round[i] + rest);
                    replaced = replaced.max(share[i]);
                }
                if v == old {
                    continue;
                }
                // Never a hole in the sky, and no dark spot in a clipped star that is not redrawn.
                v = v.max(old.min(bg[x] - 2.0 * sigma[x]));
                if v < old && replaced < LEAST && frame.clipped_near(x, y, 2) {
                    v = old;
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

/// A plane with a filled disc around each star; the highest value counts where discs overlap.
fn discs(stars: &[StarFix], (w, h): (usize, usize), radius: f32, value: impl Fn(&StarFix) -> f32) -> Vec<f32> {
    if stars.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0.0f32; w * h];
    for s in stars {
        let (cx, cy, v) = (s.x.round(), s.y.round(), value(s));
        let span = |c: f32, n: usize| ((c - radius).max(0.0) as usize, ((c + radius).max(-1.0) + 1.0) as usize, n);
        let ((x0, x1, _), (y0, y1, _)) = (span(cx, w), span(cy, h));
        for y in y0..y1.min(h) {
            for x in x0..x1.min(w) {
                if (x as f32 - cx).hypot(y as f32 - cy) <= radius {
                    let o = &mut out[y * w + x];
                    *o = o.max(v);
                }
            }
        }
    }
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
    use super::super::testsky::{draw, edge_coma, sky, Shape, TestSky, TrueStar, NOISE};
    use super::super::{median, PartialMap};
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

    /// Light of a colour between two distances from a point, without the sky around it.
    fn light(img: &LinearImage, (x, y): (f32, f32), c: usize, from: f32, to: f32) -> f32 {
        let (mut sum, mut n, mut rim) = (0.0, 0, Vec::new());
        for yy in (y - 24.0) as usize..(y + 25.0) as usize {
            for xx in (x - 24.0) as usize..(x + 25.0) as usize {
                let v = img.data[(yy * img.width as usize + xx) * 3 + c] as f32 / 65535.0;
                let r = (xx as f32 - x).hypot(yy as f32 - y);
                if (from..to).contains(&r) {
                    sum += v;
                    n += 1;
                } else if (16.0..23.0).contains(&r) {
                    rim.push(v);
                }
            }
        }
        sum - n as f32 * median(&mut rim)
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
        assert_eq!(strength(0.35, 10.0, 50.0, 50.0, 0.0), 1.0);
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
