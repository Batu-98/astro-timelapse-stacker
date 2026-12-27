//! Measures the light of every star, core and wings apart, in each colour.

use super::draw::drawn_value;
use super::find::{draw_found, find_stars, subtract_from, Filters, Found};
use super::map::{SmearMap, LIGHT_R};
use super::{cut, radii, smooth, SkyFrame, AREA, CORE_R, N, NEAR_CLIP, R};
use crate::kdtree::KdTree;
use nalgebra::{Matrix3, Vector3};
use rayon::prelude::*;

/// Stars with less smear are left alone, so their wings need not be measured.
const LEAST_SMEAR: f32 = 0.10;
/// A star may have held this many times the light that is left after clipping.
const MOST_LOST: f32 = 10.0;

/// One star on one stack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StarMeasure {
    pub x: f32,
    pub y: f32,
    /// Light in luminance.
    pub flux: f32,
    pub snr: f32,
    /// Share of its light that the lens smears here.
    pub smear: f32,
    /// Its own peak against the light of other stars at the same place. Low as well for a star so
    /// faint beside a very bright one that it may be a piece of its wings.
    pub near: f32,
    /// 0 for a star that is not clipped, 1 for one that is, between when it is close to that.
    pub clip: f32,
    /// How many times the shape of the map it holds: core and wings for red, green and blue.
    pub amps: [[f32; 2]; 3],
    /// Its light per colour as it is seen: for a clipped star, what clipping left of it.
    pub light: [f32; 3],
}

/// Find and measure all stars, the brightest first.
pub fn measure_stars(frame: &SkyFrame, map: &SmearMap) -> Vec<StarMeasure> {
    let size = (frame.w, frame.h);
    let (found, noise) = find_stars(frame, map);
    let pixel = |s: &Found| {
        ((s.x.round().max(0.0) as usize).min(size.0 - 1), (s.y.round().max(0.0) as usize).min(size.1 - 1))
    };
    let mut stars: Vec<(Found, f32)> = found
        .into_iter()
        .map(|s| {
            let (x, y) = pixel(&s);
            (s, s.flux / noise.at(x, y).max(1e-9))
        })
        .collect();
    stars.sort_by(|(a, _), (b, _)| b.flux.total_cmp(&a.flux).then(a.y.total_cmp(&b.y)).then(a.x.total_cmp(&b.x)));
    drop_wing_pieces(&mut stars, map);
    let found: Vec<Found> = stars.iter().map(|(s, _)| *s).collect();

    let mut model = Vec::new();
    draw_found(&mut model, size, map, 0, &found);
    let sure = beside_bright_ones(&stars);
    let mut out: Vec<StarMeasure> = stars
        .par_iter()
        .zip(sure)
        .map(|((s, snr), sure)| {
            let (px, py) = pixel(s);
            let mut shape = [0.0; AREA];
            map.shape_at(s.x, s.y, 0, &mut shape);
            let own = s.flux * drawn_value(&shape, (s.x, s.y), (px, py));
            let others = model[py * frame.w + px] - own;
            let peak = (py.saturating_sub(2)..(py + 3).min(frame.h))
                .flat_map(|y| (px.saturating_sub(2)..(px + 3).min(frame.w)).map(move |x| y * frame.w + x))
                .map(|i| frame.peak(i))
                .fold(0.0, f32::max);
            StarMeasure {
                x: s.x,
                y: s.y,
                flux: s.flux,
                snr: *snr,
                smear: map.smear_at(s.x, s.y),
                near: (own / others.max(1e-3 * own).max(1e-9)).min(sure) * like_a_star(frame, px, py),
                clip: smooth(0.75, 0.95, peak),
                amps: [[0.0; 2]; 3],
                light: [0.0; 3],
            }
        })
        .collect();
    let mut planes = [model, Vec::new()];
    for c in 0..3 {
        let colour = measure_colour(frame, map, c, &out, &mut planes);
        out.iter_mut().zip(colour).for_each(|(s, (amps, light))| (s.amps[c], s.light[c]) = (amps, light));
    }
    out
}

/// 1 for a star, 0 for the Moon or a lamp, which are clipped over a larger area than any star.
fn like_a_star(frame: &SkyFrame, x: usize, y: usize) -> f32 {
    let row = |yy: usize| yy * frame.w + x.saturating_sub(R)..yy * frame.w + (x + R + 1).min(frame.w);
    let clipped = (y.saturating_sub(R)..(y + R + 1).min(frame.h)).flat_map(row).filter(|i| frame.peak(*i) > NEAR_CLIP);
    1.0 - smooth(150.0, 250.0, clipped.count() as f32)
}

/// Highest value of `near` for each star. The shape of a very bright star is never known exactly:
/// what is left of it looks like stars with up to 2% of its light. From 5% on a star is sure.
fn beside_bright_ones(stars: &[(Found, f32)]) -> Vec<f32> {
    let tree = KdTree::new(stars.iter().map(|(s, _)| [s.x as f64, s.y as f64]).collect());
    let mut most = vec![f32::MAX; stars.len()];
    for (bright, _) in stars.iter().filter(|(_, snr)| *snr > 200.0) {
        for j in tree.within(&[bright.x as f64, bright.y as f64], 20.0) {
            most[j] = most[j].min(50.0 * stars[j].0.flux / bright.flux);
        }
    }
    most
}

/// Take out faint "stars" that are pieces of the wings of a very bright one.
fn drop_wing_pieces(stars: &mut Vec<(Found, f32)>, map: &SmearMap) {
    let tree = KdTree::new(stars.iter().map(|(s, _)| [s.x as f64, s.y as f64]).collect());
    let mut keep = vec![true; stars.len()];
    let mut shape = [0.0; AREA];
    for (bright, _) in stars.iter().filter(|(_, snr)| *snr > 600.0) {
        map.shape_at(bright.x, bright.y, 0, &mut shape);
        let top = shape.iter().copied().fold(0.0, f32::max);
        for j in tree.within(&[bright.x as f64, bright.y as f64], 20.0) {
            let faint = stars[j].0;
            if faint.flux >= bright.flux / 8.0 {
                continue;
            }
            let (dx, dy) = ((faint.x - bright.x).round() as isize, (faint.y - bright.y).round() as isize);
            let wing = (-2..=2)
                .flat_map(|j| (-2..=2).map(move |i| (dx + i + R as isize, dy + j + R as isize)))
                .filter(|(x, y)| (0..N as isize).contains(x) && (0..N as isize).contains(y))
                .map(|(x, y)| shape[y as usize * N + x as usize])
                .fold(0.0, f32::max);
            if bright.flux * wing > 0.3 * faint.flux * top {
                keep[j] = false;
            }
        }
    }
    let mut kept = keep.iter();
    stars.retain(|_| *kept.next().expect("one flag per star"));
}

/// Core and wings of every star in a colour, and its light as it is seen. The two planes are
/// memory to work in.
fn measure_colour(
    frame: &SkyFrame,
    map: &SmearMap,
    c: usize,
    stars: &[StarMeasure],
    [plane, rest]: &mut [Vec<f32>; 2],
) -> Vec<([f32; 2], f32)> {
    let size = (frame.w, frame.h);
    plane.resize(frame.w * frame.h, 0.0);
    plane.par_chunks_mut(frame.w).enumerate().for_each(|(y, line)| {
        frame.level[c].row(y, line);
        let row = y * frame.w;
        for (x, v) in line.iter_mut().enumerate() {
            *v = if frame.sky[row + x] { frame.rgb[c][row + x] - *v } else { 0.0 };
        }
    });
    let filters = Filters::new(map, c + 1);
    let mut light: Vec<Found> = stars.iter().map(|s| Found { x: s.x, y: s.y, flux: 0.0 }).collect();
    for (k, step) in [1.0, 0.8, 0.8].into_iter().enumerate() {
        let left = if k == 0 { &*plane } else { &*rest };
        light.par_iter_mut().for_each(|s| s.flux = (s.flux + step * filters.sample(left, size, s.x, s.y)).max(0.0));
        draw_found(rest, size, map, c + 1, &light);
        subtract_from(frame, plane, rest);
    }
    stars
        .par_iter()
        .zip(&light)
        .map(|(star, light)| {
            let sure = smooth(30.0, 60.0, star.snr);
            if sure <= 0.0 || star.smear <= LEAST_SMEAR {
                return ([light.flux; 2], light.flux);
            }
            // The star alone: what is left without any star, plus its own light.
            let (mut shape, mut alone) = ([0.0; AREA], [0.0; AREA]);
            map.shape_at(star.x, star.y, c + 1, &mut shape);
            cut(rest, size, star.x, star.y, &mut alone);
            alone.iter_mut().zip(&shape).for_each(|(a, p)| *a += light.flux * p);
            let near = |reach: f32| alone.iter().zip(radii()).filter(move |(_, r)| **r < reach).map(|(v, _)| *v);
            let seen = near(LIGHT_R).sum::<f32>().max(0.0);
            let mut fit = [0.0f32; 2];
            if star.clip < 1.0 {
                let [core, wings] = fit_core_and_wings(&shape, &alone);
                let core = core.max(0.0);
                fit = [core, wings.clamp(0.4 * core, 1.8 * core)].map(|v| (1.0 - star.clip) * v);
            }
            if star.clip > 0.0 {
                let level = frame.level[c].at((star.x.max(0.0) as usize).min(frame.w - 1), (star.y.max(0.0) as usize).min(frame.h - 1));
                let top = near(CORE_R).fold(0.0, f32::max).min(1.0 - level);
                fit = fit.map(|v| v + star.clip * light_before_clipping(&shape, top, seen));
            }
            // Counting the light is surest for a bright star, fitting its shape for a faint one.
            let counted = star.clip.max(smooth(200.0, 600.0, star.snr));
            let fitted: f32 = shape.iter().zip(radii()).map(|(p, r)| p * fit[usize::from(*r >= CORE_R)]).sum();
            let all = (1.0 - counted) * fitted + counted * seen;
            (fit.map(|v| (1.0 - sure) * light.flux + sure * v), (1.0 - sure) * light.flux + sure * all)
        })
        .collect()
}

/// Least squares: how much of the core and of the wings of `shape` is in `star`, on a level
/// background.
fn fit_core_and_wings(shape: &[f32; AREA], star: &[f32; AREA]) -> [f32; 2] {
    let (mut m, mut v) = (Matrix3::<f64>::zeros(), Vector3::<f64>::zeros());
    for (i, r) in radii().iter().enumerate().filter(|(_, r)| **r < (R - 2) as f32) {
        let p = shape[i] as f64;
        let row = if *r < CORE_R { Vector3::new(p, 0.0, 1.0) } else { Vector3::new(0.0, p, 1.0) };
        m += row * row.transpose();
        v += row * star[i] as f64;
    }
    m.lu().solve(&v).map_or([0.0; 2], |s| [s[0] as f32, s[1] as f32])
}

/// The light of a star of this shape that is cut off at `top` above the sky, when `seen` of it is
/// left.
pub(crate) fn light_before_clipping(shape: &[f32], top: f32, seen: f32) -> f32 {
    let left = |light: f32| {
        shape.iter().zip(radii()).filter(|(_, r)| **r < LIGHT_R).map(|(p, _)| (light * p).min(top)).sum::<f32>()
    };
    let (mut low, mut high) = (seen, MOST_LOST * seen);
    for _ in 0..24 {
        let middle = 0.5 * (low + high);
        if left(middle) < seen {
            low = middle;
        } else {
            high = middle;
        }
    }
    0.5 * (low + high)
}

#[cfg(test)]
mod tests {
    use super::super::testsky::{draw, side_coma, sky, Shape, TestSky, TrueStar, NOISE};
    use super::super::{strength, PartialMap};
    use super::*;
    use crate::image_buf::LinearImage;

    const W: u32 = 1344;
    const H: u32 = 1008;

    fn learned(img: &LinearImage) -> (SkyFrame, SmearMap) {
        let frame = SkyFrame::new(img, None);
        let map = SmearMap::merge(&[PartialMap::learn(&frame)]).unwrap();
        (frame, map)
    }

    /// Light of the core and of the wings of the shape at a point.
    fn core_and_wings(map: &SmearMap, x: f32, y: f32, channel: usize) -> [f32; 2] {
        let mut shape = [0.0; AREA];
        map.shape_at(x, y, channel, &mut shape);
        let light = |core: bool| shape.iter().zip(radii()).filter(|(_, r)| (**r < CORE_R) == core).map(|(v, _)| v).sum();
        [light(true), light(false)]
    }

    /// Signal to noise of a true star, for a filter of its own shape.
    fn true_snr(s: &TrueStar) -> f32 {
        let p = side_coma(s.x / W as f32, 0.0).raster(0.0, 0.0);
        let near: Vec<f32> = p.iter().zip(radii()).filter(|(_, r)| **r < 9.0).map(|(v, _)| *v).collect();
        let mean = near.iter().sum::<f32>() / near.len() as f32;
        // The noise of three colours mixed to luminance.
        let noise = NOISE * (0.2126f32.powi(2) + 0.7152f32.powi(2) + 0.0722f32.powi(2)).sqrt();
        s.flux * near.iter().map(|v| (v - mean).powi(2)).sum::<f32>().sqrt() / noise
    }

    /// The found star at the place of a true one.
    fn match_of<'a>(found: &'a [StarMeasure], s: &TrueStar, reach: f32) -> Option<&'a StarMeasure> {
        found
            .iter()
            .map(|f| ((f.x - s.x).hypot(f.y - s.y), f))
            .filter(|(d, _)| *d < reach)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, f)| f)
    }

    #[test]
    fn finds_faint_smeared_stars() {
        let TestSky { image, stars } = sky(W, H, 21, side_coma);
        let (frame, map) = learned(&image);
        let found = measure_stars(&frame, &map);
        let visible: Vec<&TrueStar> = stars.iter().filter(|s| true_snr(s) > 8.0).collect();
        let hits = visible.iter().filter(|s| match_of(&found, s, 0.7).is_some()).count();
        assert!(hits * 10 >= visible.len() * 9, "{hits} of {}", visible.len());
        let wrong = found.iter().filter(|f| stars.iter().all(|s| (f.x - s.x).hypot(f.y - s.y) > 2.0)).count();
        assert!(wrong * 50 <= found.len(), "{wrong} of {} are no stars", found.len());
        assert!(found.windows(2).all(|p| p[0].flux >= p[1].flux));
    }

    #[test]
    fn a_real_neighbour_stays_and_a_wing_piece_goes() {
        let (_, map) = learned(&sky(W, H, 27, side_coma).image);
        // Bright stars on the smeared side; every second one has a faint neighbour.
        let white = [1.0; 3];
        let mut stars = Vec::new();
        for k in 0..24 {
            let (x, y) = (960.3 + 66.0 * (k % 6) as f32, 150.6 + 200.0 * (k / 6) as f32);
            stars.push(TrueStar::new(x, y, 11.0, white));
            if k % 2 == 0 {
                stars.push(TrueStar::new(x - 6.0, y + 8.0, 0.6, white));
            }
        }
        // Their tails are not quite what the map says, as on real frames.
        let bent = |fx: f32, _: f32| Shape::coma(0.7 * fx, 0.35);
        let found = measure_stars(&SkyFrame::new(&draw(W, H, &stars, 28, bent), None), &map);
        for s in &stars {
            let f = match_of(&found, s, 1.0).unwrap_or_else(|| panic!("{s:?} is lost"));
            assert!((f.flux / s.flux - 1.0).abs() < 0.25, "{s:?} {f:?}");
        }
        // After many windows the signal to noise counts 2.4 times.
        let corrected = |f: &StarMeasure| strength(f.smear, f.near, f.snr, 2.4 * f.snr, f.clip);
        let away = |f: &StarMeasure, s: &TrueStar| (f.x - s.x).hypot(f.y - s.y);
        assert!(stars.iter().all(|s| corrected(match_of(&found, s, 1.0).unwrap()) > 0.5));
        let pieces = found.iter().filter(|f| stars.iter().all(|s| away(f, s) > 1.0));
        let pieces: Vec<f32> =
            pieces.filter(|f| stars.iter().any(|s| s.flux > 1.0 && away(f, s) < 20.0)).map(corrected).collect();
        assert!(pieces.len() > 10, "this sky is too easy");
        let wrong = pieces.iter().filter(|s| **s > 0.1).count();
        assert!(wrong < 3, "{wrong} of {} pieces are corrected", pieces.len());
    }

    /// Total light of a measured star in a colour.
    fn light(map: &SmearMap, s: &StarMeasure, c: usize) -> f32 {
        let [core, wings] = core_and_wings(map, s.x, s.y, c + 1);
        s.amps[c][0] * core + s.amps[c][1] * wings
    }

    #[test]
    fn measures_light_within_five_percent() {
        let TestSky { image, stars } = sky(W, H, 22, side_coma);
        let (frame, map) = learned(&image);
        let found = measure_stars(&frame, &map);
        for c in 0..3 {
            let mut off: Vec<f32> = stars
                .iter()
                .filter(|s| true_snr(s) > 40.0)
                .filter_map(|s| match_of(&found, s, 1.0).map(|f| (light(&map, f, c) / s.rgb[c] - 1.0).abs()))
                .collect();
            assert!(off.len() > 80);
            let middle = super::super::median(&mut off);
            assert!(middle < 0.05, "colour {c}: {middle}");
        }
    }

    #[test]
    fn clipped_stars_have_no_jump() {
        let (_, map) = learned(&sky(W, H, 23, side_coma).image);
        let (x, y) = (560.4, 420.7);
        let shape = |_: f32, _: f32| side_coma(0.85, 0.5);
        // A map for the whole frame, but only a small piece of sky around the star.
        let top = shape(0.0, 0.0).at(0.4, 0.3);
        let mut last: Option<(f32, f32)> = None;
        for step in 0..=30 {
            let peak = 0.70 + 0.02 * step as f32;
            let flux = peak / top;
            let star = TrueStar::new(x + 600.0, y, flux, [1.0; 3]);
            let img = draw(W, H, &[star], 23, shape);
            let found = measure_stars(&SkyFrame::new(&img, None), &map);
            let f = match_of(&found, &star, 1.5).unwrap_or_else(|| panic!("lost at a peak of {peak}"));
            let ratio = light(&map, f, 1) / flux;
            if let Some((before, _)) = last {
                assert!((ratio / before - 1.0).abs() < 0.03, "peak {peak}: {before} to {ratio}");
            }
            last = Some((ratio, peak));
        }
    }

    #[test]
    fn same_result_for_any_thread_count() {
        let image = sky(W, H, 24, side_coma).image;
        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let (frame, map) = learned(&image);
                measure_stars(&frame, &map)
            })
        };
        let one = run(1);
        assert!(one.len() > 300);
        assert!(one == run(8));
    }

    #[test]
    fn a_frame_without_stars_gives_none() {
        let (_, map) = learned(&sky(W, H, 25, side_coma).image);
        let found = measure_stars(&SkyFrame::new(&draw(W, H, &[], 25, side_coma), None), &map);
        // Noise alone passes 5 sigma now and then.
        assert!(found.len() < 5, "{}", found.len());
    }
}
