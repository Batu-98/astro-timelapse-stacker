//! Work along the line of a trail.

use crate::image_buf::SkyMask;

type Point = (f32, f32);

/// The middle line of a trail, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Line {
    pub p0: Point,
    pub p1: Point,
}

impl Line {
    pub(crate) fn length(&self) -> f32 {
        (self.p1.0 - self.p0.0).hypot(self.p1.1 - self.p0.1)
    }

    /// Direction from `p0` to `p1`, of length 1.
    pub(crate) fn dir(&self) -> Point {
        let len = self.length().max(1e-3);
        ((self.p1.0 - self.p0.0) / len, (self.p1.1 - self.p0.1) / len)
    }

    /// The point `along` px from `p0` towards `p1` and `beside` px next to the line.
    pub(crate) fn at(&self, along: f32, beside: f32) -> Point {
        let d = self.dir();
        (self.p0.0 + along * d.0 - beside * d.1, self.p0.1 + along * d.1 + beside * d.0)
    }
}

/// Luminance above the clean background at a point; `None` outside the frame or the sky.
pub(crate) type Sample<'a> = dyn Fn(f32, f32) -> Option<f32> + Sync + 'a;

/// Share of the bright part of the line that is brighter than both sides. The edge of a cloud is
/// brighter than one side only.
pub(crate) fn ridge_share(light: &Sample, line: Line, width_px: f32) -> f32 {
    let (mut bright, mut ridges) = (0, 0);
    for step in steps_along(light, line, width_px) {
        bright += usize::from(step.above_lower_side());
        ridges += usize::from(step.is_ridge());
    }
    if bright == 0 { 0.0 } else { ridges as f32 / bright as f32 }
}

/// How far the brightest part of the line stands out from its sides.
pub(crate) fn peak(light: &Sample, line: Line, width_px: f32) -> f32 {
    steps_along(light, line, width_px).map(|s| s.centre - s.sides.1).fold(0.0, f32::max)
}

/// Length of the pieces a line is measured in.
pub(crate) const STEP: f32 = 16.0;
/// Steps without a trail that do not end it.
const GAP: usize = 2;
/// How far from the line the trail may be found when the line is fitted again.
const DRIFT: f32 = 3.0;

/// One piece of a line.
pub(crate) struct Step {
    centre: f32,
    /// The darker and the brighter side.
    sides: (f32, f32),
    noise: f32,
}

impl Step {
    /// Measures the piece around `along`; `None` when it leaves the sky.
    pub(crate) fn measure(light: &Sample, line: &Line, along: f32, width_px: f32) -> Option<Step> {
        let half = (width_px / 2.0).max(1.5);
        let centre = strip(light, line, along, 0.0, half).filter(|s| s.whole)?.median;
        let beside = 1.5 * width_px + 3.0;
        let side = |sign: f32| strip(light, line, along, sign * beside, 1.5).map(|s| s.median);
        // At the edge of the sky one side is enough.
        let sides = match (side(-1.0), side(1.0)) {
            (Some(a), Some(b)) => (a.min(b), a.max(b)),
            (Some(a), None) | (None, Some(a)) => (a, a),
            (None, None) => return None,
        };
        let first = beside.max(12.0);
        let mut near: Vec<f32> = (0..8)
            .flat_map(|i| [-1.0, 1.0].map(|sign| sign * (first + 4.0 * i as f32)))
            .filter_map(|b| strip(light, line, along, b, half).map(|s| s.median))
            .collect();
        // Too few to know the noise.
        if near.len() < 6 {
            return None;
        }
        let middle = median(&mut near)?;
        near.iter_mut().for_each(|v| *v = (*v - middle).abs());
        Some(Step { centre, sides, noise: 1.4826 * median(&mut near)? })
    }

    pub(crate) fn is_ridge(&self) -> bool {
        self.clearness() > 2.0
    }

    /// How far it stands out from both sides, in units of the noise.
    pub(crate) fn clearness(&self) -> f32 {
        (self.centre - self.sides.1) / self.noise.max(1e-7)
    }

    fn above_lower_side(&self) -> bool {
        self.centre > self.sides.0 + 2.0 * self.noise
    }
}

struct Strip {
    median: f32,
    /// Whether all of it lies in the sky.
    whole: bool,
}

/// The light of a strip of one step, `beside` px next to the line and `half` px to both sides of that.
fn strip(light: &Sample, line: &Line, along: f32, beside: f32, half: f32) -> Option<Strip> {
    let across = (2.0 * half).round() as usize;
    let mut values = Vec::with_capacity(STEP as usize * (across + 1));
    let mut whole = true;
    for i in 0..STEP as usize {
        for j in 0..=across {
            let b = beside - half + 2.0 * half * j as f32 / across as f32;
            let (x, y) = line.at(along - STEP / 2.0 + 0.5 + i as f32, b);
            match light(x, y) {
                Some(v) => values.push(v),
                None => whole = false,
            }
        }
    }
    Some(Strip { median: median(&mut values)?, whole })
}

fn median(values: &mut [f32]) -> Option<f32> {
    let middle = values.len() / 2;
    (!values.is_empty()).then(|| *values.select_nth_unstable_by(middle, f32::total_cmp).1)
}

/// Where the middles of the steps of a line lie.
fn middles(line: &Line) -> impl Iterator<Item = f32> {
    let len = line.length();
    let count = (len / STEP).round().max(1.0) as usize;
    (0..count).map(move |i| len * (i as f32 + 0.5) / count as f32)
}

fn steps_along<'a>(light: &'a Sample, line: Line, width_px: f32) -> impl Iterator<Item = Step> + 'a {
    middles(&line).filter_map(move |along| Step::measure(light, &line, along, width_px))
}

/// The line with both ends moved outward to where the trail disappears, fitted again.
pub(crate) fn extend(light: &Sample, line: Line, width_px: f32) -> Line {
    let (from, to) = walk(light, &line, width_px);
    let whole = Line { p0: line.at(from, 0.0), p1: line.at(to, 0.0) };
    let fitted = fit(light, &whole, width_px);
    // A few steps at one end say nothing about the other.
    let shift = |a: Point, b: Point| (a.0 - b.0).hypot(a.1 - b.1);
    let fitted = if shift(fitted.p0, whole.p0).max(shift(fitted.p1, whole.p1)) <= 2.0 * DRIFT { fitted } else { whole };
    // From the part that was found, now on the better line.
    let start = Line { p0: fitted.at(-from, 0.0), p1: fitted.at(-from + line.length(), 0.0) };
    let (from, to) = walk(light, &start, width_px);
    Line { p0: start.at(from, 0.0), p1: start.at(to, 0.0) }
}

/// Follows the trail outward from both ends: where it starts and ends, in px from `p0`.
fn walk(light: &Sample, line: &Line, width_px: f32) -> (f32, f32) {
    let go = |from: f32, sign: f32| {
        let ridge = |at: f32| Step::measure(light, line, at + sign * STEP / 2.0, width_px).map(|s| s.is_ridge());
        let (mut end, mut missed, mut at) = (from, 0, from);
        while let Some(is_ridge) = ridge(at).filter(|_| missed <= GAP) {
            at += sign * STEP;
            // Behind a gap one step alone may be chance.
            if is_ridge && (missed == 0 || ridge(at) == Some(true)) {
                end = at;
                missed = 0;
            } else {
                missed += 1;
            }
        }
        end
    };
    (go(0.0, -1.0), go(line.length(), 1.0))
}

/// The line through the brightest points across its steps.
pub(crate) fn fit(light: &Sample, line: &Line, width_px: f32) -> Line {
    let half = (width_px / 2.0).max(1.5);
    let mut points = Vec::new();
    for along in middles(line) {
        if !Step::measure(light, line, along, width_px).is_some_and(|s| s.is_ridge()) {
            continue;
        }
        let across = (-6..=6).map(|i| i as f32 * DRIFT / 6.0);
        let best = across
            .filter_map(|b| strip(light, line, along, b, half).map(|s| (b, s.median)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        points.extend(best.map(|(beside, _)| (along, beside)));
    }
    if points.len() < 3 {
        return *line;
    }
    let n = points.len() as f32;
    let mean = |f: fn(&(f32, f32)) -> f32| points.iter().map(f).sum::<f32>() / n;
    let (ma, mb) = (mean(|p| p.0), mean(|p| p.1));
    let spread: f32 = points.iter().map(|p| (p.0 - ma).powi(2)).sum();
    let slope = points.iter().map(|p| (p.0 - ma) * (p.1 - mb)).sum::<f32>() / spread.max(1.0);
    let beside = |along: f32| mb + slope * (along - ma);
    Line { p0: line.at(0.0, beside(0.0)), p1: line.at(line.length(), beside(line.length())) }
}

/// One line for two that lie on each other, at most `reach` px apart.
pub(crate) fn joined(a: Line, b: Line, reach: f32) -> Option<Line> {
    let (long, short) = if a.length() >= b.length() { (a, b) } else { (b, a) };
    let (d, len) = (long.dir(), long.length());
    let place = |p: Point| {
        let v = (p.0 - long.p0.0, p.1 - long.p0.1);
        (v.0 * d.0 + v.1 * d.1, v.1 * d.0 - v.0 * d.1)
    };
    let (s, e) = (place(short.p0), place(short.p1));
    let (from, to) = (s.0.min(e.0), s.0.max(e.0));
    let on_it = s.1.abs() <= reach && e.1.abs() <= reach && from < len && to > 0.0;
    on_it.then(|| Line { p0: long.at(from.min(0.0), 0.0), p1: long.at(to.max(len), 0.0) })
}

/// Whether the line runs along the border of the sky for most of its length, within `reach` px. It
/// is then the sharp edge of the ground that a mask did not follow to the pixel. A trail that ends
/// at the ground is near it only there.
pub(crate) fn follows_the_ground(line: Line, mask: &SkyMask, reach: f32) -> bool {
    let is_ground = |(x, y): Point| {
        let inside = x >= 0.0 && y >= 0.0 && x < mask.width as f32 && y < mask.height as f32;
        inside && mask.get(x as u32, y as u32) < 0.5
    };
    let steps = (line.length() / 4.0).ceil().max(1.0) as usize;
    let near = (0..=steps)
        .filter(|&i| {
            let along = line.length() * i as f32 / steps as f32;
            [-reach, 0.0, reach].into_iter().any(|beside| is_ground(line.at(along, beside)))
        })
        .count();
    near as f32 > 0.6 * (steps + 1) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of noise with a spread of 1, the same in every run.
    struct Sky {
        light: Vec<f32>,
    }
    const W: usize = 1000;
    const H: usize = 200;

    impl Sky {
        fn new(extra: impl Fn(f32, f32) -> f32) -> Self {
            let mut state = 0x2545_F491_4F6C_DD1Du64;
            let mut uniform = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 40) as f32 / (1u64 << 24) as f32
            };
            let noise = |uniform: &mut dyn FnMut() -> f32| (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
            let light = (0..W * H).map(|i| noise(&mut uniform) + extra((i % W) as f32, (i / W) as f32)).collect();
            Sky { light }
        }

        fn sample(&self, x: f32, y: f32) -> Option<f32> {
            if x < 0.0 || y < 0.0 || x >= (W - 1) as f32 || y >= (H - 1) as f32 {
                return None;
            }
            let (x0, y0) = (x as usize, y as usize);
            let (fx, fy) = (x - x0 as f32, y - y0 as f32);
            let row = |y: usize| self.light[y * W + x0] * (1.0 - fx) + self.light[y * W + x0 + 1] * fx;
            Some(row(y0) * (1.0 - fy) + row(y0 + 1) * fy)
        }
    }

    /// A streak along y = 100 from x = 200 to 800, as bright as `height` says at 0..=1 of its length.
    fn streak(sigma: f32, height: impl Fn(f32) -> f32) -> Sky {
        Sky::new(move |x, y| {
            let along = (x - 200.0) / 600.0;
            if (0.0..=1.0).contains(&along) { height(along) * (-0.5 * ((y - 100.0) / sigma).powi(2)).exp() } else { 0.0 }
        })
    }

    fn line(x0: f32, x1: f32) -> Line {
        Line { p0: (x0, 100.0), p1: (x1, 100.0) }
    }

    #[test]
    fn a_cloud_edge_is_no_ridge() {
        let sky = Sky::new(|_, y| 40.0 * ((y - 96.0) / 8.0).clamp(0.0, 1.0));
        let share = ridge_share(&|x, y| sky.sample(x, y), line(200.0, 500.0), 8.0);
        assert!(share < 0.2, "{share}");
    }

    #[test]
    fn a_wide_fireball_is_a_ridge() {
        let sky = streak(6.0, |_| 60.0);
        let share = ridge_share(&|x, y| sky.sample(x, y), line(250.0, 750.0), 14.0);
        assert!(share > 0.9, "{share}");
    }

    #[test]
    fn faint_ends_are_followed() {
        let sky = streak(1.2, |t| 12.0 * (1.0 - (2.0 * t - 1.0).abs()));
        // Found only in the middle, and a little askew.
        let found = Line { p0: (425.0, 99.7), p1: (575.0, 100.3) };
        let whole = extend(&|x, y| sky.sample(x, y), found, 2.5);
        assert!(whole.length() >= 480.0, "{whole:?}");
        assert!(whole.p0.0 >= 168.0 && whole.p1.0 <= 832.0, "{whole:?}");
        assert!((whole.p0.1 - 100.0).abs() < 1.5 && (whole.p1.1 - 100.0).abs() < 1.5, "{whole:?}");
    }

    #[test]
    fn a_narrow_piece_of_sky_is_not_measured() {
        // Noise needs more than a strip or two beside the line.
        let sky = Sky::new(|_, _| 0.0);
        let narrow = |x: f32, y: f32| sky.sample(x, y).filter(|_| (95.0..=114.0).contains(&y));
        assert!(Step::measure(&narrow, &line(200.0, 400.0), 100.0, 2.5).is_none());
    }

    #[test]
    fn pieces_at_one_end_do_not_swing_the_other() {
        // Bright pieces in a row that lie askew, on a line of 600 px.
        let light = |x: f32, y: f32| {
            let beside = y - 100.0 - 0.07 * (x - 240.0);
            Some(if (200.0..280.0).contains(&x) { 30.0 * (-0.5 * (beside / 1.2).powi(2)).exp() } else { 0.0 })
        };
        let whole = extend(&light, line(200.0, 800.0), 2.5);
        assert!((whole.p1.1 - 100.0).abs() < 4.0, "{whole:?}");
    }

    #[test]
    fn a_short_gap_does_not_end_a_trail() {
        let sky = streak(1.2, |t| if (0.60..0.64).contains(&t) { 0.0 } else { 12.0 });
        let whole = extend(&|x, y| sky.sample(x, y), line(300.0, 540.0), 2.5);
        assert!(whole.p1.0 > 768.0, "{whole:?}");
    }

    #[test]
    fn an_end_stops_at_the_mask() {
        let sky = streak(1.2, |_| 12.0);
        let whole = extend(&|x, y| sky.sample(x, y).filter(|_| x < 600.0), line(300.0, 450.0), 2.5);
        assert!((568.0..=600.0).contains(&whole.p1.0), "{whole:?}");
    }

    #[test]
    fn pure_noise_is_not_followed() {
        let sky = Sky::new(|_, _| 0.0);
        for x in [150.0, 300.0, 450.0, 600.0] {
            let whole = extend(&|x, y| sky.sample(x, y), line(x, x + 150.0), 2.5);
            assert!(whole.p0.0 >= x - 32.0 && whole.p1.0 <= x + 182.0, "{whole:?}");
        }
    }

    #[test]
    fn lines_on_each_other_are_joined() {
        let at = |x0, x1, y| Line { p0: (x0, y), p1: (x1, y) };
        let whole = joined(at(100.0, 300.0, 50.0), at(380.0, 250.0, 51.0), 3.0).expect("one line");
        assert!((whole.length() - 280.0).abs() < 1.0, "{whole:?}");
        // Beside each other, behind each other, and crossing.
        assert_eq!(joined(at(100.0, 300.0, 50.0), at(100.0, 300.0, 58.0), 3.0), None);
        assert_eq!(joined(at(100.0, 300.0, 50.0), at(320.0, 400.0, 50.0), 3.0), None);
        assert_eq!(joined(at(100.0, 300.0, 50.0), Line { p0: (200.0, 0.0), p1: (210.0, 100.0) }, 3.0), None);
    }

    #[test]
    fn only_a_line_along_the_ground_follows_it() {
        let mask = SkyMask::from_horizon_line(400, 300, 200.0, 240.0, 0.0);
        let line = |p0, p1| Line { p0, p1 };
        assert!(follows_the_ground(line((50.0, 200.0), (250.0, 220.0)), &mask, 8.0));
        assert!(!follows_the_ground(line((50.0, 150.0), (250.0, 170.0)), &mask, 8.0));
        assert!(!follows_the_ground(line((150.0, 40.0), (200.0, 218.0)), &mask, 8.0));
    }
}
