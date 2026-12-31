//! One frame of a sequence and the frames around it: whether a trail goes on in them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rayon::prelude::*;

use super::trail::{fit, Line, Step, STEP};
use super::{estimate_sky_median_rgb_local, luma, sample_warped_sky_bilinear};
use crate::align::{align_stars, AlignConfig, StarTransform};
use crate::image_buf::{LinearImage, SkyMask};
use crate::stars::Star;

/// How many frames before and after a frame the scan looks at.
pub(crate) const SCAN_REACH: usize = 2;

/// One frame and those up to [`SCAN_REACH`] before and after it that exist.
pub(crate) struct Around<'a> {
    pub frames: Vec<&'a LinearImage>,
    /// Position of the scanned frame in `frames`.
    pub centre: usize,
    /// Maps a pixel of frame `a` to frame `b` (positions); `None` when they cannot be aligned.
    pub between: &'a (dyn Fn(usize, usize) -> Option<Arc<StarTransform>> + Sync),
}

/// `None`: the two frames cannot be aligned.
type Alignment = Option<Arc<StarTransform>>;

/// The alignments the scan uses. They are always measured directly, so that they do not depend on
/// what was stacked before.
pub(crate) struct Alignments {
    cfg: AlignConfig,
    size: (u32, u32),
    pairs: Mutex<HashMap<(usize, usize), Alignment>>,
}

impl Alignments {
    pub(crate) fn new(cfg: AlignConfig, size: (u32, u32)) -> Self {
        Self { cfg, size, pairs: Mutex::default() }
    }

    /// From frame `a` to frame `b`, each given by its number and its stars.
    pub(crate) fn get(&self, a: (usize, &[Star]), b: (usize, &[Star])) -> Option<Arc<StarTransform>> {
        let known = self.pairs.lock().unwrap().get(&(a.0, b.0)).cloned();
        known.unwrap_or_else(|| {
            let found = align_stars(a.1, b.1, self.size.0, self.size.1, &self.cfg).ok().map(Arc::new);
            self.pairs.lock().unwrap().insert((a.0, b.0), found.clone());
            found
        })
    }

    /// Drops the pairs with a frame before `first`.
    pub(crate) fn forget_before(&self, first: usize) {
        self.pairs.lock().unwrap().retain(|&(a, b), _| a >= first && b >= first);
    }
}

/// Whether the trail goes on along its line in another frame, like that of a satellite.
pub(crate) fn continues(around: &Around, line: Line, width_px: f32, mask: Option<&SkyMask>) -> bool {
    let count = around.frames.len();
    let sky: Vec<f32> = around.frames.iter().map(|f| luma(estimate_sky_median_rgb_local(f, mask))).collect();
    let back = Line { p0: line.p1, p1: line.p0 };
    (0..count).filter(|&k| k != around.centre).any(|k| {
        let others: Vec<_> = (0..count)
            .filter(|&j| j != k)
            .filter_map(|j| Some((around.frames[j], (around.between)(k, j)?, sky[k] - sky[j])))
            .collect();
        let far = (3.0 * line.length() + 100.0) * k.abs_diff(around.centre) as f32;
        !others.is_empty()
            && [line, back].iter().any(|way| {
                let strip = Strip::new((around.frames[k], sky[k]), &others, mask, way, far, width_px);
                strip.holds_a_trail(width_px)
            })
    })
}

/// Pixels past the end of a trail that are left out: a glowing train drifts.
const MARGIN: f32 = 32.0;
/// How far a trail may bend away from its line, as a share of the distance: the bend of the lens.
const BEND: f32 = 0.02;
/// Steps in a row that make a trail, and how far they stand out on average, in units of the noise.
const ROW: usize = 4;
const CLEAR: f32 = 4.0;

/// Share of the light of a star cluster by which it may differ between frames.
const UNSTEADY: f32 = 0.2;

/// The light of a frame above the frames around it, along the line of a trail and past its end.
struct Strip {
    /// Along the line from the end of the trail.
    len: usize,
    /// To each side of the line.
    half: usize,
    /// Rows along the line; NaN outside the frame or the sky.
    light: Vec<f32>,
}

impl Strip {
    /// Past `way.p1`, up to `far` px or the border. `others` come with the offset that gives them
    /// the brightness of the frame, which comes with that of its sky.
    fn new(
        (frame, sky): (&LinearImage, f32),
        others: &[(&LinearImage, Arc<StarTransform>, f32)],
        mask: Option<&SkyMask>,
        way: &Line,
        far: f32,
        width_px: f32,
    ) -> Strip {
        let (d, end) = (way.dir(), way.p1);
        let room = |p: f32, d: f32, size: u32| match d {
            d if d > 1e-6 => (size as f32 - p) / d,
            d if d < -1e-6 => -p / d,
            _ => f32::INFINITY,
        };
        let len = far.min(room(end.0, d.0, frame.width)).min(room(end.1, d.1, frame.height)).max(0.0);
        // Room for the noise beside the trail, see `Step::measure`.
        let half = (BEND * len + (1.5 * width_px + 3.0).max(12.0) + 28.0 + width_px + 2.0).ceil() as usize;
        let (len, still) = (len.ceil() as usize, StarTransform::identity());
        let mut light = vec![f32::NAN; len * (2 * half + 1)];
        if len > 0 {
            light.par_chunks_mut(len).enumerate().for_each(|(row, out)| {
                let beside = row as f32 - half as f32;
                for (along, out) in out.iter_mut().enumerate() {
                    let x = end.0 + along as f32 * d.0 - beside * d.1;
                    let y = end.1 + along as f32 * d.1 + beside * d.0;
                    let Some(own) = sample_warped_sky_bilinear(frame, &still, x, y, mask) else { continue };
                    // The brightest of the others: a moving trail is at this place in one frame only,
                    // while a star cluster is in all of them, a little brighter, fainter or shifted.
                    let behind = others.iter().filter_map(|(img, tf, offset)| {
                        Some(luma(sample_warped_sky_bilinear(img, tf, x, y, mask)?) + offset)
                    });
                    if let Some(behind) = behind.reduce(f32::max) {
                        *out = luma(own) - behind - UNSTEADY * (behind - sky).max(0.0);
                    }
                }
            });
        }
        Strip { len, half, light }
    }

    fn at(&self, x: f32, y: f32) -> Option<f32> {
        let y = y + self.half as f32;
        if !(x >= 0.0 && y >= 0.0 && x < self.len as f32 - 1.0 && y < 2.0 * self.half as f32) {
            return None;
        }
        let (x0, y0) = (x as usize, y as usize);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let row = |y: usize| {
            let i = y * self.len + x0;
            self.light[i] * (1.0 - fx) + self.light[i + 1] * fx
        };
        Some(row(y0) * (1.0 - fy) + row(y0 + 1) * fy).filter(|v| !v.is_nan())
    }

    /// Whether a trail runs along the line or along one that bends away from it evenly.
    fn holds_a_trail(&self, width_px: f32) -> bool {
        let len = self.len as f32;
        // Close enough for a trail to be on one of the lines everywhere.
        let bends = (BEND * len / 3.0).ceil() as i32;
        (-bends..=bends).into_par_iter().any(|bend| {
            let slope = BEND * bend as f32 / bends.max(1) as f32;
            let line = Line { p0: (0.0, 0.0), p1: (len, slope * len) };
            let light = |x: f32, y: f32| self.at(x, y);
            let (mut row, mut clear) = (0, 0.0);
            let mut along = MARGIN + STEP / 2.0;
            while along < len {
                let step = Step::measure(&light, &line, along, width_px).filter(Step::is_ridge);
                (row, clear) = step.map_or((0, 0.0), |s| (row + 1, clear + s.clearness()));
                if row >= ROW && clear >= CLEAR * row as f32 {
                    // A trail that only crosses the line runs in another direction.
                    let at = |along: f32| (along, slope * along);
                    let start = along + STEP / 2.0 - row as f32 * STEP;
                    let part = Line { p0: at(start), p1: at(along + STEP / 2.0) };
                    let (dx, dy) = fit(&light, &part, width_px).dir();
                    if dy.abs() <= 2.0 * BEND * dx.abs() {
                        return true;
                    }
                }
                along += STEP;
            }
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::OutputGamma;
    use crate::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity, MeteorTracker, TrailClass};

    const W: u32 = 1400;
    const H: u32 = 260;
    const NOISE: f32 = 0.01;

    /// `count` frames of noise with `light(frame, x)` along y = 130 + 0.1 x.
    fn frames(count: usize, light: impl Fn(usize, f32) -> f32) -> Vec<LinearImage> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut uniform = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let mut picture = |k: usize| {
            let mut img = LinearImage::new_zeroed(W, H);
            for y in 0..H {
                for x in 0..W {
                    let noise = (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
                    let beside = (y as f32 - y_at(x as f32)) / 1.3;
                    let v = 0.1 + NOISE * noise + light(k, x as f32) * (-0.5 * beside * beside).exp();
                    img.set_rgb_f32(x, y, [v; 3]);
                }
            }
            img
        };
        (0..count).map(&mut picture).collect()
    }

    fn y_at(x: f32) -> f32 {
        60.0 + 0.1 * x
    }

    fn line(x0: f32, x1: f32) -> Line {
        Line { p0: (x0, y_at(x0)), p1: (x1, y_at(x1)) }
    }

    fn still(_: usize, _: usize) -> Option<Arc<StarTransform>> {
        Some(Arc::new(StarTransform::identity()))
    }

    fn goes_on(frames: &[LinearImage], centre: usize, line: Line) -> bool {
        let around = Around { frames: frames.iter().collect(), centre, between: &still };
        continues(&around, line, 2.5, None)
    }

    fn labels(
        frames: &[LinearImage],
        centre: usize,
        between: &(dyn Fn(usize, usize) -> Option<Arc<StarTransform>> + Sync),
    ) -> Vec<TrailClass> {
        let cfg = MeteorExportConfig {
            output_path: Default::default(),
            sensitivity: MeteorSensitivity::Medium,
            coord_mode: MeteorCoordMode::Original,
        };
        let mut tracker = MeteorTracker::new(cfg, AlignConfig::default(), W, H, OutputGamma::Linear, 0.0);
        tracker.scan_frame(centre, "", &Around { frames: frames.iter().collect(), centre, between }, None);
        tracker.trails.iter().map(|t| t.class).collect()
    }

    /// 300 px further along the line in each frame, with a pause of 20 px.
    fn satellite(k: usize, x: f32) -> bool {
        (100.0 + 300.0 * k as f32..380.0 + 300.0 * k as f32).contains(&x)
    }

    #[test]
    fn a_flashing_satellite_is_no_meteor() {
        // Bright for 100 px of every 600, else three times the noise.
        let seq = frames(4, |k, x| match satellite(k, x) {
            true if (700.0..800.0).contains(&x) => 40.0 * NOISE,
            true => 3.0 * NOISE,
            false => 0.0,
        });
        assert!(goes_on(&seq, 2, line(700.0, 800.0)));
    }

    #[test]
    fn first_and_last_frame_use_one_side() {
        let seq = frames(4, |k, x| if satellite(k, x) { 10.0 * NOISE } else { 0.0 });
        assert!(goes_on(&seq[..3], 0, line(100.0, 380.0)));
        assert!(goes_on(&seq[1..], 2, line(1000.0, 1280.0)));
    }

    #[test]
    fn a_glowing_train_does_not_make_a_satellite() {
        let seq = frames(5, |k, x| match k {
            2 if (500.0..800.0).contains(&x) => 40.0 * NOISE,
            // It drifts a little.
            3 if (510.0..815.0).contains(&x) => 4.0 * NOISE,
            _ => 0.0,
        });
        assert!(!goes_on(&seq, 2, line(500.0, 800.0)));
    }

    #[test]
    fn a_satellite_that_crosses_the_line_is_no_continuation() {
        let mut seq = frames(5, |k, x| if k == 2 && (300.0..600.0).contains(&x) { 30.0 * NOISE } else { 0.0 });
        // Six degrees askew, across the line at x = 900 of the next frame.
        for x in 750..1050 {
            for y in 0..H {
                let beside = (y as f32 - y_at(900.0) - 0.205 * (x as f32 - 900.0)) / 1.6;
                let light = 80.0 * NOISE * (-0.5 * beside * beside).exp();
                let rgb = seq[3].get_rgb_f32(x, y).map(|v| v + light);
                seq[3].set_rgb_f32(x, y, rgb);
            }
        }
        assert!(!goes_on(&seq, 2, line(300.0, 600.0)));
    }

    #[test]
    fn a_star_cluster_on_the_line_is_no_continuation() {
        // Never quite as bright in two frames.
        let bright = [1.0, 1.08, 1.12];
        let seq = frames(3, |k, x| {
            let cluster = 60.0 * NOISE * bright[k] * (-0.5 * ((x - 700.0) / 50.0).powi(2)).exp();
            cluster + if k == 0 && (300.0..600.0).contains(&x) { 30.0 * NOISE } else { 0.0 }
        });
        assert!(!goes_on(&seq, 0, line(300.0, 600.0)));
    }

    #[test]
    fn noise_is_no_continuation() {
        let seq = frames(5, |_, _| 0.0);
        for (x0, x1) in [(300.0, 400.0), (500.0, 700.0), (700.0, 1100.0)] {
            for centre in 0..5 {
                assert!(!goes_on(&seq, centre, line(x0, x1)), "{x0}-{x1} in {centre}");
            }
        }
    }

    #[test]
    fn an_even_trail_to_the_border_alone_is_a_meteor() {
        let seq = frames(5, |k, x| if k == 2 && x < 700.0 { 30.0 * NOISE } else { 0.0 });
        assert_eq!(labels(&seq, 2, &still), [TrailClass::Meteor]);
    }

    #[test]
    fn a_trail_that_goes_on_is_a_satellite() {
        let seq = frames(4, |k, x| if satellite(k, x) { 20.0 * NOISE } else { 0.0 });
        assert_eq!(labels(&seq, 1, &still), [TrailClass::PossibleSatellite]);
    }

    #[test]
    fn frames_that_cannot_be_aligned_give_no_trails() {
        let seq = frames(3, |k, x| if k == 1 && (500.0..800.0).contains(&x) { 30.0 * NOISE } else { 0.0 });
        assert_eq!(labels(&seq, 1, &|_, _| None), []);
    }
}
