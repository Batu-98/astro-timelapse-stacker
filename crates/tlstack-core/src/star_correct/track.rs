//! Follows every star through the stacks of a sequence, so that faint stars are corrected with
//! the light of many frames and strengths do not jump.

use super::apply::{strength, StarFix};
use super::measure::StarMeasure;
use super::median;
use crate::align::{align_stars, AlignConfig, StarTransform};
use crate::kdtree::KdTree;
use crate::stars::Star;
use nalgebra::{SMatrix, SVector};
use rayon::prelude::*;

/// Averages reach back over this many windows' worth of new frames.
const MEMORY: f32 = 5.8;
/// A star is the same one if it is this close to where it should be (px).
const REACH: f64 = 1.2;
/// A star with more signal than this is found in every window: one that is missing is gone.
const ALWAYS_FOUND: f32 = 8.0;
/// Stars of a stack to align with when those of the reference frame do not fit.
const ALIGN_WITH: usize = 400;
/// Regions of the brightness changes by clouds.
const CLOUD_COLS: usize = 6;
const CLOUD_ROWS: usize = 4;

/// A star over the windows seen so far. Light is in units of the first window.
#[derive(Clone, Debug)]
struct Track {
    /// Place in the newest window.
    x: f32,
    y: f32,
    snr: f32,
    near: f32,
    clip: f32,
    smear: f32,
    flux: f32,
    amps: [[f32; 2]; 3],
    round: [f32; 3],
    /// New frames seen so far, in windows.
    support: f32,
    /// Windows it was found in.
    seen: usize,
    /// 1 while it is found, falling to 0 when it stays away.
    presence: f32,
    /// Part of the first window after a start, not a visitor.
    from_start: bool,
    found: bool,
}

/// Follows the stars from window to window.
pub(crate) struct Tracker {
    size: (u32, u32),
    tracks: Vec<Track>,
    ref_stars: Vec<Star>,
    /// Places of the brightest stars of the last window.
    brightest: Vec<(f32, f32)>,
    /// Loss of presence in the last window.
    fade: f32,
}

impl Tracker {
    pub(crate) fn new(w: u32, h: u32) -> Self {
        Tracker { size: (w, h), tracks: Vec::new(), ref_stars: Vec::new(), brightest: Vec::new(), fade: 1.0 }
    }

    /// A window without stars.
    pub(crate) fn skip(&mut self) {
        let fade = self.fade;
        self.tracks.iter_mut().for_each(|t| (t.presence, t.found) = (t.presence - fade, false));
        self.tracks.retain(Track::is_there);
    }

    /// Take in the stars of the next window. `new_share` is the share of its frames that were
    /// not in the window before, `frames_share` its number of frames against a full window.
    pub(crate) fn update(
        &mut self,
        stars: &[StarMeasure],
        ref_stars: &[Star],
        new_share: f32,
        frames_share: f32,
    ) -> Vec<StarFix> {
        let new_share = new_share.clamp(0.01, 1.0);
        self.fade = 1.0 / (1.2 / new_share).round().clamp(3.0, 6.0);
        // Fewer frames have more noise. Count as if the window were full.
        let full = 1.0 / frames_share.clamp(0.01, 1.0).sqrt();
        let brightest = |n: usize| stars.iter().take(n).map(|s| (s.x, s.y)).collect::<Vec<_>>();
        let light = if self.tracks.is_empty() {
            self.tracks = stars.iter().map(|s| Track::new(s, 1.0, full, true)).collect();
            vec![1.0; stars.len()]
        } else if let Some(moved) = self.align(ref_stars, &brightest(ALIGN_WITH)) {
            self.follow(stars, &Movement::new(moved, &self.brightest, &brightest(1500), self.size), new_share, full)
        } else {
            // Correct this window on its own. The history waits for the next one, and fades if the
            // sky stays another one.
            self.skip();
            return stars.iter().map(|s| Track::new(s, 1.0, full, true).fix(1.0)).collect();
        };
        self.ref_stars = ref_stars.to_vec();
        self.brightest = brightest(1200);
        self.tracks.iter().zip(light).map(|(t, light)| t.fix(light)).collect()
    }

    /// How the sky moved since the last window. A trail or thin clouds in the reference frame can
    /// spoil its stars; then the brightest stars of the stacks are used.
    fn align(&self, ref_stars: &[Star], brightest: &[(f32, f32)]) -> Option<StarTransform> {
        let (w, h) = self.size;
        let align = |before: &[Star], now: &[Star]| align_stars(before, now, w, h, &AlignConfig::default()).ok();
        let as_stars = |at: &[(f32, f32)]| -> Vec<Star> {
            at.iter().take(ALIGN_WITH).map(|(x, y)| Star { x: *x, y: *y, flux: 1.0, peak: 1.0, snr: 1.0 }).collect()
        };
        align(&self.ref_stars, ref_stars).or_else(|| align(&as_stars(&self.brightest), &as_stars(brightest)))
    }

    /// Update the tracks. Returns how bright each one's part of the sky is now.
    fn follow(&mut self, stars: &[StarMeasure], movement: &Movement, new_share: f32, full: f32) -> Vec<f32> {
        self.tracks.par_iter_mut().for_each(|t| (t.x, t.y) = movement.to(t.x, t.y));
        let tree = KdTree::new(stars.iter().map(|s| [s.x as f64, s.y as f64]).collect());
        let mut pairs: Vec<(f64, usize, usize)> = self
            .tracks
            .par_iter()
            .enumerate()
            .filter_map(|(k, t)| tree.nearest(&[t.x as f64, t.y as f64], REACH).map(|(j, d)| (d, k, j)))
            .collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut taken = vec![false; stars.len()];
        pairs.retain(|(_, _, j)| !std::mem::replace(&mut taken[*j], true));

        let known = self.tracks.iter().map(|t| t.seen).max().unwrap_or(0).min(3);
        let change: Vec<(f32, f32, f32)> = pairs
            .iter()
            .map(|(_, k, j)| (&self.tracks[*k], &stars[*j]))
            .filter(|(t, _)| t.snr > 25.0 && t.seen >= known && t.flux > 0.0)
            .map(|(t, s)| (t.x, t.y, s.flux / t.flux))
            .collect();
        let clouds = Clouds::new(&change, self.size);

        self.tracks.iter_mut().for_each(|t| t.found = false);
        for (_, k, j) in pairs {
            let light = clouds.at(self.tracks[k].x, self.tracks[k].y);
            self.tracks[k].take_in(&stars[j], light, new_share, full);
        }
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        for t in &mut self.tracks {
            t.presence = if t.found { (t.presence + self.fade).min(1.0) } else { t.presence - self.fade };
        }
        self.tracks.retain(|t| t.is_there() && t.x > 0.0 && t.y > 0.0 && t.x < w - 1.0 && t.y < h - 1.0);
        let new = stars.iter().zip(&taken).filter(|(_, taken)| !**taken);
        self.tracks.extend(new.map(|(s, _)| Track::new(s, clouds.at(s.x, s.y), full, false)));
        self.tracks.iter().map(|t| clouds.at(t.x, t.y)).collect()
    }
}

impl Track {
    fn new(s: &StarMeasure, light: f32, full: f32, from_start: bool) -> Self {
        Track {
            x: s.x,
            y: s.y,
            snr: Self::clear_snr(s, light, full),
            near: s.near.min(20.0),
            clip: s.clip,
            smear: s.smear,
            flux: s.flux / light,
            amps: s.amps.map(|c| c.map(|a| a / light)),
            round: s.light.map(|v| v / light),
            support: 1.0,
            seen: 1,
            presence: 1.0,
            from_start,
            found: true,
        }
    }

    /// Signal to noise without the clouds. A sky that got better than at the start counts as it is.
    fn clear_snr(s: &StarMeasure, light: f32, full: f32) -> f32 {
        s.snr * full / light.min(1.0)
    }

    fn is_there(&self) -> bool {
        self.presence > 1e-3
    }

    fn take_in(&mut self, s: &StarMeasure, light: f32, new_share: f32, full: f32) {
        self.support = (self.support + new_share).min(MEMORY);
        let weight = new_share / self.support;
        let mix = |old: &mut f32, new: f32| *old += weight * (new - *old);
        mix(&mut self.snr, Self::clear_snr(s, light, full));
        mix(&mut self.near, s.near.min(20.0));
        mix(&mut self.clip, s.clip);
        mix(&mut self.flux, s.flux / light);
        for (old, new) in self.amps.iter_mut().flatten().zip(s.amps.iter().flatten()) {
            mix(old, new / light);
        }
        for (old, new) in self.round.iter_mut().zip(s.light) {
            mix(old, new / light);
        }
        let step = weight.max(0.2);
        self.x += step * (s.x - self.x);
        self.y += step * (s.y - self.y);
        self.smear = s.smear;
        self.seen += 1;
        self.found = true;
    }

    fn fix(&self, light: f32) -> StarFix {
        // A plane or satellite is seen in one or two windows.
        let stays = if self.from_start { 1.0 } else { ((self.seen as f32 - 2.0) / 3.0).clamp(0.0, 1.0) };
        let effective = self.snr * self.support.sqrt();
        // The most light a star can have that was not found.
        let left = if self.found { 1.0 } else { (ALWAYS_FOUND / self.snr.max(1e-3)).min(1.0) };
        StarFix {
            x: self.x,
            y: self.y,
            strength: strength(self.smear, self.near, self.snr, effective, self.clip) * stays * self.presence,
            mean_snr: self.snr,
            clip: self.clip,
            amps: self.amps.map(|c| c.map(|a| a * light * left)),
            light: self.round.map(|v| v * light * left),
        }
    }
}

const TERMS: usize = 15;

/// Where the stars of the last window are now: the alignment, and what it leaves over as a
/// polynomial of degree 4.
struct Movement {
    aligned: StarTransform,
    rest: SMatrix<f64, TERMS, 2>,
    size: (u32, u32),
}

impl Movement {
    fn new(aligned: StarTransform, before: &[(f32, f32)], now: &[(f32, f32)], size: (u32, u32)) -> Self {
        let mut movement = Movement { aligned, rest: SMatrix::zeros(), size };
        let tree = KdTree::new(now.iter().map(|(x, y)| [*x as f64, *y as f64]).collect());
        let mut pairs: Vec<(SVector<f64, TERMS>, [f64; 2])> = before
            .iter()
            .filter_map(|(x, y)| {
                let (mx, my) = movement.aligned.map_point(*x, *y);
                let (j, _) = tree.nearest(&[mx as f64, my as f64], 4.0)?;
                Some((movement.terms(mx, my), [(now[j].0 - mx) as f64, (now[j].1 - my) as f64]))
            })
            .collect();
        for tolerance in [3.0, 1.0, 0.6] {
            let Some(rest) = fit(&pairs) else {
                movement.rest = SMatrix::zeros();
                return movement;
            };
            movement.rest = rest;
            pairs.retain(|(terms, d)| {
                let at = rest.transpose() * terms;
                (d[0] - at[0]).hypot(d[1] - at[1]) < tolerance
            });
        }
        movement
    }

    fn terms(&self, x: f32, y: f32) -> SVector<f64, TERMS> {
        let u = x as f64 / self.size.0 as f64 * 2.0 - 1.0;
        let v = y as f64 / self.size.1 as f64 * 2.0 - 1.0;
        let powers = (0..5i32).flat_map(|i| (0..5 - i).map(move |j| u.powi(i) * v.powi(j)));
        SVector::from_iterator(powers)
    }

    fn to(&self, x: f32, y: f32) -> (f32, f32) {
        let (x, y) = self.aligned.map_point(x, y);
        let rest = self.rest.transpose() * self.terms(x, y);
        // Where no star held the polynomial it may run away.
        let part = (3.0 / rest.norm().max(1e-9)).min(1.0);
        (x + (rest[0] * part) as f32, y + (rest[1] * part) as f32)
    }
}

/// Least squares. `None` with too few stars.
fn fit(pairs: &[(SVector<f64, TERMS>, [f64; 2])]) -> Option<SMatrix<f64, TERMS, 2>> {
    if pairs.len() < 4 * TERMS {
        return None;
    }
    let (mut m, mut v) = (SMatrix::<f64, TERMS, TERMS>::zeros(), SMatrix::<f64, TERMS, 2>::zeros());
    for (t, d) in pairs {
        m += t * t.transpose();
        v += t * SMatrix::<f64, 1, 2>::new(d[0], d[1]);
    }
    m.cholesky().map(|c| c.solve(&v))
}

/// How much brighter or darker the stars are than on average, over the frame.
struct Clouds {
    grid: [f32; CLOUD_COLS * CLOUD_ROWS],
    size: (u32, u32),
}

impl Clouds {
    fn new(change: &[(f32, f32, f32)], size: (u32, u32)) -> Self {
        let mut all: Vec<f32> = change.iter().map(|c| c.2).collect();
        let overall = if all.is_empty() { 1.0 } else { median(&mut all).max(1e-3) };
        let mut clouds = Clouds { grid: [overall; CLOUD_COLS * CLOUD_ROWS], size };
        for k in 0..clouds.grid.len() {
            let (col, row) = ((k % CLOUD_COLS) as f32, (k / CLOUD_COLS) as f32);
            let near = |x: f32, y: f32| {
                let (gx, gy) = clouds.place(x, y);
                (gx - col).abs() < 1.0 && (gy - row).abs() < 1.0
            };
            let mut here: Vec<f32> = change.iter().filter(|c| near(c.0, c.1)).map(|c| c.2).collect();
            if here.len() >= 8 {
                clouds.grid[k] = median(&mut here).max(1e-3);
            }
        }
        clouds
    }

    /// Position in cells, 0 at the middle of the first one.
    fn place(&self, x: f32, y: f32) -> (f32, f32) {
        (x / self.size.0 as f32 * CLOUD_COLS as f32 - 0.5, y / self.size.1 as f32 * CLOUD_ROWS as f32 - 0.5)
    }

    /// Between the middles of the cells a mix of them. The trend goes on up to the frame's edge,
    /// where the smeared stars are.
    fn at(&self, x: f32, y: f32) -> f32 {
        let (gx, gy) = self.place(x, y);
        let split = |g: f32, n: usize| {
            let g = g.clamp(-0.5, n as f32 - 0.5);
            let i = (g.max(0.0) as usize).min(n - 2);
            (i, g - i as f32)
        };
        let ((i, a), (j, b)) = (split(gx, CLOUD_COLS), split(gy, CLOUD_ROWS));
        let v = |j: usize, i: usize| self.grid[j * CLOUD_COLS + i];
        let least = v(j, i).min(v(j, i + 1)).min(v(j + 1, i)).min(v(j + 1, i + 1));
        let mixed =
            (1.0 - b) * ((1.0 - a) * v(j, i) + a * v(j, i + 1)) + b * ((1.0 - a) * v(j + 1, i) + a * v(j + 1, i + 1));
        mixed.max(0.5 * least)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsky::Rng;
    use super::*;

    const W: u32 = 6000;
    const H: u32 = 4000;

    /// Stars spread over a field larger than the frame, the brightest first.
    struct Field {
        stars: Vec<(f32, f32, f32)>,
        rng: Rng,
    }

    /// What the camera sees in one window.
    #[derive(Clone, Copy)]
    struct View {
        shift: (f32, f32),
        angle: f32,
        /// Brightness of the left and of the right side.
        light: (f32, f32),
        frames_share: f32,
    }

    const STILL: View = View { shift: (0.0, 0.0), angle: 0.0, light: (1.0, 1.0), frames_share: 1.0 };

    impl Field {
        fn new(count: usize) -> Self {
            let mut rng = Rng::new(11);
            let mut stars: Vec<_> = (0..count)
                .map(|i| {
                    let (x, y) = (rng.unit() * 8000.0 - 1000.0, rng.unit() * 6000.0 - 1000.0);
                    // 400 bright stars to align with, the others from SNR 8 to 60.
                    let snr = if i < 400 { 100.0 + 400.0 * rng.unit() } else { 8.0 * 7.5f32.powf(rng.unit()) };
                    (x, y, snr)
                })
                .collect();
            stars.sort_by(|a, b| b.2.total_cmp(&a.2));
            Field { stars, rng }
        }

        /// Measured stars, in the order of the field, and the stars to align with. `None` in the
        /// first list is a star outside of the frame.
        fn see(&mut self, v: View) -> (Vec<StarMeasure>, Vec<Star>, Vec<Option<usize>>) {
            let (sin, cos) = v.angle.sin_cos();
            let (mut stars, mut index) = (Vec::new(), Vec::new());
            for (x, y, snr) in &self.stars {
                let (dx, dy) = (x - W as f32 / 2.0, y - H as f32 / 2.0);
                let x = W as f32 / 2.0 + cos * dx - sin * dy + v.shift.0;
                let y = H as f32 / 2.0 + sin * dx + cos * dy + v.shift.1;
                if !(5.0..W as f32 - 5.0).contains(&x) || !(5.0..H as f32 - 5.0).contains(&y) {
                    index.push(None);
                    continue;
                }
                let side = x / W as f32;
                let light = (1.0 - side) * v.light.0 + side * v.light.1;
                let snr = snr * light * v.frames_share.sqrt();
                let flux = snr / v.frames_share.sqrt() * 0.001 * (1.0 + self.rng.gauss() / snr);
                let at = |rng: &mut Rng| 0.6 / snr.max(6.0) * rng.gauss();
                index.push(Some(stars.len()));
                stars.push(StarMeasure {
                    x: x + at(&mut self.rng),
                    y: y + at(&mut self.rng),
                    flux,
                    snr: flux / 0.001 * v.frames_share.sqrt(),
                    smear: 0.4,
                    near: 20.0,
                    clip: 0.0,
                    amps: [[flux; 2]; 3],
                    light: [flux; 3],
                });
            }
            let refs = stars.iter().take(300).map(|s| Star { x: s.x, y: s.y, flux: s.flux, peak: s.flux, snr: s.snr });
            let refs = refs.collect();
            (stars, refs, index)
        }

        fn step(&mut self, t: &mut Tracker, v: View, new_share: f32) -> (Vec<StarFix>, Vec<StarMeasure>) {
            let (stars, refs, _) = self.see(v);
            (t.update(&stars, &refs, new_share, v.frames_share), stars)
        }
    }

    fn fix_at(fixes: &[StarFix], x: f32, y: f32) -> Option<StarFix> {
        fixes.iter().copied().find(|f| (f.x - x).hypot(f.y - y) < 1.0)
    }

    fn tracker() -> Tracker {
        Tracker::new(W, H)
    }

    /// Fed with the stars the test script measured on 30 windows of a real night, the tracker
    /// corrects as many smeared stars as the script did.
    ///
    /// ```text
    /// TLSTACK_STAR_REF=<folder> cargo test --release -p tlstack-core --lib tl02_tracking -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs the reference folder"]
    fn tl02_tracking_matches_the_test_script() {
        let Some(dir) = std::env::var_os("TLSTACK_STAR_REF").map(std::path::PathBuf::from) else {
            eprintln!("skipping: TLSTACK_STAR_REF not set");
            return;
        };
        let rows = |name: String| -> Vec<[f32; 13]> {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            let npy = crate::npy::read_npy(&bytes).unwrap();
            let values: Vec<f32> = npy.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            values.as_chunks::<13>().0.to_vec()
        };
        let mut t = Tracker::new(6048, 4024);
        let mut fixes = Vec::new();
        for k in 1..=30 {
            let mut stars: Vec<StarMeasure> = rows(format!("m{k:02}.npy"))
                .iter()
                .map(|r| StarMeasure {
                    x: r[0],
                    y: r[1],
                    flux: r[2],
                    snr: r[3],
                    smear: r[4],
                    near: r[5],
                    clip: super::super::smooth(0.75, 0.95, r[6]),
                    amps: [[r[7], r[8]], [r[9], r[10]], [r[11], r[12]]],
                    light: [0.0; 3],
                })
                .collect();
            stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
            let bright = stars.iter().take(300);
            let refs: Vec<Star> =
                bright.map(|s| Star { x: s.x, y: s.y, flux: s.flux, peak: s.flux, snr: s.snr }).collect();
            let start = std::time::Instant::now();
            fixes = t.update(&stars, &refs, 0.2, 1.0);
            if k % 10 == 0 {
                eprintln!("window {k}: {} tracks, {:.2} s", fixes.len(), start.elapsed().as_secs_f32());
            }
        }
        let smears = t.tracks.iter().map(|t| t.smear);
        // The script gives the full correction from a smear of 0.35, the program from 0.25. Take
        // that intended difference out, so that only the tracking is compared.
        let as_script = |f: &StarFix, smear: f32| {
            let smooth = super::super::smooth;
            let bright = smooth(100.0, 600.0, f.mean_snr).max(f.clip * smooth(30.0, 60.0, f.mean_snr));
            f.strength * smooth(0.10, 0.35 - 0.17 * bright, smear) / smooth(0.10, 0.25 - 0.07 * bright, smear)
        };
        let ours = fixes.iter().zip(smears).filter(|(f, smear)| *smear > 0.20 && as_script(f, *smear) > 0.5).count();
        // x, y, strength, snr, clip, smear, windows, light.
        let theirs = rows("trk30.npy".into()).iter().filter(|r| r[5] > 0.20 && r[2] > 0.5).count();
        eprintln!("corrected by more than half: {ours}, script {theirs}");
        assert!((ours as f32 / theirs as f32 - 1.0).abs() < 0.05);
    }

    #[test]
    fn faint_stars_gain_strength_with_history() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        let (first, _) = field.step(&mut t, STILL, 1.0);
        for _ in 0..5 {
            field.step(&mut t, STILL, 1.0);
        }
        let of = |fixes: &[StarFix]| {
            let s: Vec<f32> = fixes.iter().filter(|f| (7.5..8.5).contains(&f.mean_snr)).map(|f| f.strength).collect();
            assert!(s.len() > 20);
            s.iter().sum::<f32>() / s.len() as f32
        };
        let (last, _) = field.step(&mut t, STILL, 0.2);
        // SNR 8 alone gives a strength of 0.06, an effective SNR of 17 gives 0.64.
        assert!(of(&first) < 0.1, "{}", of(&first));
        assert!(of(&last) >= super::super::smooth(5.0, 25.0, 17.0), "{}", of(&last));
    }

    #[test]
    fn tracks_survive_large_steps() {
        let (mut t, mut field) = (tracker(), Field::new(5000));
        let mut inside: Option<Vec<bool>> = None;
        for k in 0..10 {
            let v = View { shift: (30.0 * k as f32, -8.0 * k as f32), angle: 0.004 * k as f32, ..STILL };
            let (stars, refs, index) = field.see(v);
            let here: Vec<bool> = index.iter().map(Option::is_some).collect();
            let all = inside.take().map_or(here.clone(), |old| old.iter().zip(&here).map(|(a, b)| *a && *b).collect());
            inside = Some(all.clone());
            let fixes = t.update(&stars, &refs, 1.0, 1.0);
            if k < 9 {
                continue;
            }
            let always: Vec<_> = all.iter().zip(&index).filter(|(a, _)| **a).map(|(_, i)| stars[i.unwrap()]).collect();
            // A track that was lost on the way starts anew and is seen fewer times.
            let kept = always
                .iter()
                .filter(|s| t.tracks.iter().any(|t| t.seen == 10 && (t.x - s.x).hypot(t.y - s.y) < 1.0))
                .count();
            assert!(always.len() > 1500);
            assert!(kept as f32 >= 0.95 * always.len() as f32, "{kept} of {}", always.len());
            assert!(fixes.len() >= kept);
        }
    }

    #[test]
    fn strength_is_steady() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let mut last: Option<Vec<StarFix>> = None;
        for _ in 0..10 {
            let (fixes, _) = field.step(&mut t, STILL, 0.2);
            if let Some(old) = &last {
                for f in fixes.iter().filter(|f| (14.0..16.0).contains(&f.mean_snr)) {
                    let before = fix_at(old, f.x, f.y).expect("the star was there before");
                    assert!((f.strength - before.strength).abs() < 0.05, "{before:?} {f:?}");
                }
            }
            last = Some(fixes);
        }
    }

    #[test]
    fn a_cloud_does_not_make_stars_pulse() {
        let (mut t, mut field) = (tracker(), Field::new(5000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let mut last: Vec<StarFix> = Vec::new();
        for k in 0..=20i32 {
            let light = 1.0 - 0.6 * (1.0 - (k - 10).abs() as f32 / 10.0);
            let (stars, refs, index) = field.see(View { light: (light, 1.0), ..STILL });
            let fixes = t.update(&stars, &refs, 0.2, 1.0);
            let mut apart = Vec::new();
            for ((x, _, snr), i) in field.stars.iter().zip(&index) {
                let Some(s) = i.map(|i| stars[i]).filter(|s| s.snr > 25.0) else { continue };
                let f = fix_at(&fixes, s.x, s.y).expect("a clear star is tracked");
                let side = x / W as f32;
                let truth = snr * 0.001 * ((1.0 - side) * light + side);
                apart.push(f.amps[1][0] / truth - 1.0);
                if let Some(before) = fix_at(&last, s.x, s.y) {
                    assert!((f.strength - before.strength).abs() < 0.10, "window {k}: {before:?} {f:?}");
                }
            }
            let n = apart.len();
            assert!(n > 500);
            let far = apart.iter().filter(|a| a.abs() > 0.10).count();
            assert!(far < n / 100, "window {k}: {far} of {n} amplitudes are off by more than 10%");
            last = fixes;
        }
    }

    #[test]
    fn a_night_that_gets_darker_gains_strength() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        // Twilight: the stars have a third of their later signal.
        for k in 0..60 {
            let light = (0.33 + k as f32 / 30.0).min(1.0);
            field.step(&mut t, View { light: (light, light), ..STILL }, 0.2);
        }
        let (fixes, _) = field.step(&mut t, STILL, 0.2);
        let typical = field.stars.iter().filter(|s| (20.0..30.0).contains(&s.2));
        let mut ratio: Vec<f32> =
            typical.filter_map(|(x, y, snr)| fix_at(&fixes, *x, *y).map(|f| f.mean_snr / snr)).collect();
        assert!(ratio.len() > 100);
        assert!(super::super::median(&mut ratio) > 0.8, "the old twilight SNR is still used");
    }

    #[test]
    fn a_star_behind_a_tree_fades_out() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let (fixes, stars) = field.step(&mut t, STILL, 0.2);
        let s = *stars.iter().find(|s| (39.0..60.0).contains(&s.snr)).unwrap();
        let start = fix_at(&fixes, s.x, s.y).unwrap();
        assert!(start.strength > 0.9);
        let mut last = start.strength;
        for k in 1..=6 {
            let (mut stars, refs, _) = field.see(STILL);
            stars.retain(|o| (o.x - s.x).hypot(o.y - s.y) > 1.5);
            let now = fix_at(&t.update(&stars, &refs, 0.2, 1.0), s.x, s.y);
            let strength = now.map_or(0.0, |f| f.strength);
            assert!(strength < last && last - strength <= 0.20, "window {k}: {last} to {strength}");
            if let Some(f) = now {
                // It would have been found with more light than this.
                assert!(f.amps[1][0] <= 0.3 * start.amps[1][0], "{f:?}");
            }
            last = strength;
        }
        assert_eq!(last, 0.0, "gone after 6 windows");
    }

    #[test]
    fn a_short_visitor_is_not_corrected() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        for k in 0..6 {
            let (mut stars, refs, _) = field.see(STILL);
            stars.retain(|s| (s.x - 3000.0).hypot(s.y - 2000.0) > 5.0);
            if k < 2 {
                stars.push(StarMeasure { x: 3000.0, y: 2000.0, snr: 80.0, flux: 0.08, ..stars[0] });
            }
            let f = fix_at(&t.update(&stars, &refs, 0.2, 1.0), 3000.0, 2000.0);
            assert_eq!(f.map_or(0.0, |f| f.strength), 0.0, "window {k}");
        }
        // One that stays is a star.
        for k in 0..6 {
            let (mut stars, refs, _) = field.see(STILL);
            stars.push(StarMeasure { x: 3000.0, y: 2000.0, snr: 80.0, flux: 0.08, ..stars[0] });
            let f = fix_at(&t.update(&stars, &refs, 0.2, 1.0), 3000.0, 2000.0);
            assert!(k < 5 || f.unwrap().strength > 0.9);
        }
    }

    #[test]
    fn a_short_sequence_is_corrected_from_the_first_window() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..2 {
            let (fixes, stars) = field.step(&mut t, STILL, 1.0);
            let bright = stars.iter().filter(|s| s.snr > 40.0).count();
            assert!(fixes.iter().filter(|f| f.strength > 0.9).count() >= bright);
        }
    }

    #[test]
    fn daylight_gap_restarts_cleanly() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        for _ in 0..20 {
            t.skip();
        }
        // Far away and turned: nothing of the old tracks may be used.
        let v = View { shift: (700.0, 300.0), angle: 0.4, ..STILL };
        let (fixes, stars) = field.step(&mut t, v, 1.0);
        assert_eq!(fixes.len(), stars.len());
        for (f, s) in fixes.iter().zip(&stars) {
            assert_eq!((f.x, f.y, f.mean_snr, f.amps), (s.x, s.y, s.snr, s.amps));
        }
        assert!(fixes.iter().zip(&stars).all(|(f, s)| s.snr < 30.0 || f.strength > 0.9));
    }

    #[test]
    fn one_lost_window_keeps_the_history() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let count = |fixes: &[StarFix]| fixes.iter().filter(|f| f.strength > 0.5).count() as f32;
        let before = count(&field.step(&mut t, STILL, 0.2).0);
        t.skip();
        let after = count(&field.step(&mut t, STILL, 0.2).0);
        assert!(after > 0.8 * before, "{before} to {after}");
    }

    /// Alignment stars that are not in the sky, as from a frame spoiled by a trail.
    fn wrong_refs() -> Vec<Star> {
        let mut rng = Rng::new(99);
        let mut at = |size: u32| rng.unit() * size as f32;
        (0..300).map(|_| Star { x: at(W), y: at(H), flux: 1.0, peak: 1.0, snr: 100.0 }).collect()
    }

    #[test]
    fn wrong_alignment_stars_do_not_change_the_correction() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let count = |fixes: &[StarFix]| fixes.iter().filter(|f| f.strength > 0.5).count() as f32;
        let before = count(&field.step(&mut t, STILL, 0.2).0);
        let v = View { shift: (12.0, -5.0), ..STILL };
        let (stars, _, _) = field.see(v);
        let during = count(&t.update(&stars, &wrong_refs(), 0.2, 1.0));
        let after = count(&field.step(&mut t, v, 0.2).0);
        assert!(during > 0.95 * before && after > 0.95 * before, "{before}, {during}, {after}");
    }

    #[test]
    fn a_window_that_cannot_be_aligned_keeps_the_history() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..6 {
            field.step(&mut t, STILL, 1.0);
        }
        let count = |fixes: &[StarFix]| fixes.iter().filter(|f| f.strength > 0.5).count() as f32;
        let before = count(&field.step(&mut t, STILL, 0.2).0);
        // Another part of the sky: its stars are corrected on their own.
        let (stars, refs, _) = other_sky().see(STILL);
        let fixes = t.update(&stars, &refs, 0.2, 1.0);
        assert_eq!(fixes.len(), stars.len());
        assert!(fixes.iter().zip(&stars).all(|(f, s)| (f.x, f.y, f.mean_snr) == (s.x, s.y, s.snr)));
        let after = count(&field.step(&mut t, STILL, 0.2).0);
        assert!(after > 0.8 * before, "{before} to {after}");
        // When it stays that way, the tracker starts anew with the new stars.
        let mut other = other_sky();
        for _ in 0..12 {
            other.step(&mut t, STILL, 0.2);
        }
        assert!(t.tracks.iter().filter(|t| t.seen >= 5).count() > 500);
    }

    /// Stars that have nothing to do with those of [`Field::new`].
    fn other_sky() -> Field {
        let mut field = Field::new(3000);
        field.stars.iter_mut().for_each(|s| (s.0, s.1) = (field.rng.unit() * 8000.0 - 1000.0, field.rng.unit() * 6000.0 - 1000.0));
        field
    }

    #[test]
    fn shorter_edge_windows_do_not_change_strength() {
        let (mut t, mut field) = (tracker(), Field::new(3000));
        for _ in 0..5 {
            field.step(&mut t, STILL, 1.0);
        }
        let mut last: Option<Vec<StarFix>> = None;
        for frames in [3.0, 4.0, 5.0] {
            let v = View { frames_share: frames / 5.0, ..STILL };
            let (fixes, _) = field.step(&mut t, v, 0.2);
            if let Some(old) = &last {
                let close = |f: &&StarFix| fix_at(old, f.x, f.y).is_none_or(|o| (o.strength - f.strength).abs() < 0.05);
                let n = fixes.iter().filter(close).count();
                assert!(n as f32 > 0.99 * fixes.len() as f32, "{n} of {}", fixes.len());
            }
            last = Some(fixes);
        }
    }
}
