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
    fn dir(&self) -> Point {
        let len = self.length().max(1e-3);
        ((self.p1.0 - self.p0.0) / len, (self.p1.1 - self.p0.1) / len)
    }

    /// The point `along` px from `p0` towards `p1` and `beside` px next to the line.
    fn at(&self, along: f32, beside: f32) -> Point {
        let d = self.dir();
        (self.p0.0 + along * d.0 - beside * d.1, self.p0.1 + along * d.1 + beside * d.0)
    }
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

    #[test]
    fn only_a_line_along_the_ground_follows_it() {
        let mask = SkyMask::from_horizon_line(400, 300, 200.0, 240.0, 0.0);
        let line = |p0, p1| Line { p0, p1 };
        assert!(follows_the_ground(line((50.0, 200.0), (250.0, 220.0)), &mask, 8.0));
        assert!(!follows_the_ground(line((50.0, 150.0), (250.0, 170.0)), &mask, 8.0));
        assert!(!follows_the_ground(line((150.0, 40.0), (200.0, 218.0)), &mask, 8.0));
    }
}
