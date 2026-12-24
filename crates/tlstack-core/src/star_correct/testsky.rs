//! Synthetic skies with a known star list and a known smear.
//!
//! Stars are drawn from sums of Gaussians, so their sub-pixel positions are exact and do not
//! depend on the resampling under test.

use super::{median, AREA, N, R};
use crate::image_buf::{float_to_u16, LinearImage};

/// Noise of one pixel.
pub(crate) const NOISE: f32 = 0.002;
const SKY: [f32; 3] = [0.030, 0.036, 0.045];
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

#[derive(Clone, Copy)]
struct Blob {
    dx: f32,
    dy: f32,
    sigma: f32,
    weight: f32,
}

/// What a point of light looks like somewhere in the frame. Its light adds up to 1.
#[derive(Clone)]
pub(crate) struct Shape(Vec<Blob>);

impl Shape {
    pub(crate) fn round() -> Self {
        Shape(vec![Blob { dx: 0.0, dy: 0.0, sigma: 1.15, weight: 1.0 }])
    }

    /// A round core with `strength` (0..1) of the light in a tail towards `angle`.
    pub(crate) fn coma(strength: f32, angle: f32) -> Self {
        let tail = [(1.8, 1.3, 0.30), (3.3, 1.5, 0.27), (4.8, 1.7, 0.20), (6.4, 1.9, 0.14), (8.0, 2.0, 0.09)];
        let mut blobs = vec![Blob { dx: 0.0, dy: 0.0, sigma: 1.15, weight: 1.0 - strength }];
        blobs.extend(tail.map(|(d, sigma, share)| Blob {
            dx: d * angle.cos(),
            dy: d * angle.sin(),
            sigma,
            weight: strength * share,
        }));
        Shape(blobs)
    }

    /// An even trail, as from a drifting tracker.
    pub(crate) fn trail(length: f32, angle: f32) -> Self {
        Shape(
            (0..9)
                .map(|i| (i as f32 / 8.0 - 0.5) * length)
                .map(|d| Blob { dx: d * angle.cos(), dy: d * angle.sin(), sigma: 1.15, weight: 1.0 / 9.0 })
                .collect(),
        )
    }

    /// Light per square pixel at an offset from the star.
    pub(crate) fn at(&self, dx: f32, dy: f32) -> f32 {
        self.0
            .iter()
            .map(|b| {
                let v = 2.0 * b.sigma * b.sigma;
                b.weight * (-((dx - b.dx).powi(2) + (dy - b.dy).powi(2)) / v).exp() / (std::f32::consts::PI * v)
            })
            .sum()
    }

    /// The shape on the grid of the smear map, moved by a shift.
    pub(crate) fn raster(&self, sx: f32, sy: f32) -> Vec<f32> {
        let r = R as f32;
        let mut out: Vec<f32> =
            (0..AREA).map(|i| self.at((i % N) as f32 - r - sx, (i / N) as f32 - r - sy)).collect();
        let light: f32 = (0..AREA)
            .filter(|i| ((i % N) as f32 - r).hypot((i / N) as f32 - r) < 12.0)
            .map(|i| out[i])
            .sum();
        out.iter_mut().for_each(|v| *v /= light);
        out
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrueStar {
    pub x: f32,
    pub y: f32,
    /// Total light in luminance, and per colour.
    pub flux: f32,
    pub rgb: [f32; 3],
}

impl TrueStar {
    pub(crate) fn new(x: f32, y: f32, flux: f32, colour: [f32; 3]) -> Self {
        let luma: f32 = colour.iter().zip(LUMA).map(|(c, w)| c * w).sum();
        TrueStar { x, y, flux, rgb: colour.map(|c| c * flux / luma) }
    }
}

pub(crate) struct TestSky {
    pub image: LinearImage,
    pub stars: Vec<TrueStar>,
}

pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66)
    }

    /// Evenly spread over 0..1.
    pub(crate) fn unit(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }

    pub(crate) fn gauss(&mut self) -> f32 {
        let r = (-2.0 * self.unit().max(1e-7).ln()).sqrt();
        r * (std::f32::consts::TAU * self.unit()).cos()
    }
}

/// `count` stars, most of them faint. Two in five are bright enough to learn from, more than in a
/// real sky, because these frames are small.
pub(crate) fn random_stars(w: u32, h: u32, count: usize, seed: u64) -> Vec<TrueStar> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|_| {
            let (x, y) = (rng.unit() * (w - 1) as f32, rng.unit() * (h - 1) as f32);
            let (least, u) = (if rng.unit() < 0.4 { 250.0 } else { 25.0 }, rng.unit().max(1e-6));
            let flux = (least * NOISE * u.powf(-1.0 / 1.2)).min(12.0);
            let warm = rng.unit();
            TrueStar::new(x, y, flux, [0.75 + 0.5 * warm, 1.0, 1.25 - 0.5 * warm])
        })
        .collect()
}

/// Draw `stars` on a noisy sky. `smear` takes the place in the frame as 0..1 fractions.
pub(crate) fn draw(w: u32, h: u32, stars: &[TrueStar], seed: u64, smear: impl Fn(f32, f32) -> Shape) -> LinearImage {
    let (wu, hu) = (w as usize, h as usize);
    let mut rng = Rng::new(seed ^ 0xABCD_EF01);
    let mut buf: Vec<f32> = (0..wu * hu * 3).map(|i| SKY[i % 3] + NOISE * rng.gauss()).collect();
    for s in stars {
        let shape = smear(s.x / w as f32, s.y / h as f32);
        let (x0, x1) = ((s.x - 24.0).max(0.0) as usize, ((s.x + 25.0) as usize).min(wu));
        let (y0, y1) = ((s.y - 24.0).max(0.0) as usize, ((s.y + 25.0) as usize).min(hu));
        for y in y0..y1 {
            for x in x0..x1 {
                let v = shape.at(x as f32 - s.x, y as f32 - s.y);
                for c in 0..3 {
                    buf[(y * wu + x) * 3 + c] += v * s.rgb[c];
                }
            }
        }
    }
    LinearImage { width: w, height: h, data: buf.into_iter().map(float_to_u16).collect() }
}

/// A noisy sky with about one star per 2,500 square pixels.
pub(crate) fn sky(w: u32, h: u32, seed: u64, smear: impl Fn(f32, f32) -> Shape) -> TestSky {
    let stars = random_stars(w, h, (w * h / 2500) as usize, seed);
    TestSky { image: draw(w, h, &stars, seed, smear), stars }
}

/// Sharp stars on the left, strong coma on the right. The change from one region to the next is
/// larger than in a real frame, because these frames have only a few regions.
pub(crate) fn side_coma(fx: f32, _fy: f32) -> Shape {
    Shape::coma(0.7 * fx.powf(1.5), 0.6)
}

/// Like [`side_coma`], but even over the right third, so that a map learned there is exact.
pub(crate) fn edge_coma(fx: f32, _fy: f32) -> Shape {
    Shape::coma((1.2 * fx.powf(1.5)).min(0.6), 0.6)
}

/// Light of a colour between two distances from a point, without the sky around it.
pub(crate) fn light(img: &LinearImage, (x, y): (f32, f32), c: usize, from: f32, to: f32) -> f32 {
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
