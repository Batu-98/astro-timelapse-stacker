//! Stretch: opens the faint sky of a stack without clipping its stars.
//!
//! One fixed arcsinh curve for the whole sequence. It is never measured again per frame, so it adds
//! no flicker of its own and real changes of brightness stay. The black level is taken off first;
//! it multiplies the relative flicker of the sky by `sky / (sky - black)`, which is why it is
//! limited to a share of the *darkest* sky.

use crate::cache::downsample_to;
use crate::dehaze::apply_dehaze;
use crate::develop::DevelopConfig;
use crate::image_buf::{srgb_to_linear, LinearImage, SkyMask};
use rayon::prelude::*;

/// Steepness of the curve at full slider: faint tones become this much brighter, divided by
/// `asinh(MAX_STEEPNESS)`.
const MAX_STEEPNESS: f32 = 1000.0;
/// Largest share of the darkest sky that may be taken for black, in percent.
pub const MAX_SKY_BLACK: f32 = 80.0;
/// Share that [`DevelopConfig::auto_stretch`] takes, in percent.
const AUTO_SKY_BLACK: f32 = 50.0;
/// Display brightness (sRGB, 0..1) that Auto gives the middle of the sky.
const AUTO_SKY: f32 = 0.30;
/// Tiles across and down in which the darkest sky is searched.
const TILES: (usize, usize) = (12, 8);
/// Longest edge of the copy that is measured. A picture of this size gives the same result as the
/// full one, so a caller that measures often can keep a small copy.
pub const SKY_MEASURE_EDGE: u32 = 1200;

/// `asinh(k x) / asinh(k)` with the steepness `k` of slider position `amount` (`0..=100`).
struct Curve {
    k: f32,
    norm: f32,
}

impl Curve {
    fn new(amount: f32) -> Self {
        let k = (1.0 + MAX_STEEPNESS).powf(amount.clamp(0.0, 100.0) / 100.0) - 1.0;
        Self { k, norm: k.asinh() }
    }

    /// New brightness divided by the old one.
    #[inline]
    fn gain(&self, x: f32) -> f32 {
        if self.k < 1e-6 {
            1.0
        } else if x < 1e-7 {
            self.k / self.norm
        } else {
            (self.k * x).asinh() / (self.norm * x)
        }
    }
}

/// Take `black` (linear, 0..1) off and stretch by `amount` (`0..=100`), in place. All channels of a
/// pixel get the same gain, so colours stay. Uses rayon: call from inside the bounded pool.
pub(crate) fn apply_stretch(img: &mut LinearImage, amount: f32, black: f32) {
    let curve = Curve::new(amount.max(0.0)); // `max` also turns NaN into 0
    let black = black.clamp(0.0, 0.5);
    let scale = 1.0 / (65535.0 * (1.0 - black));
    img.data.par_chunks_mut(3 << 14).for_each(|chunk| {
        for px in chunk.chunks_mut(3) {
            let rgb = [px[0], px[1], px[2]].map(|v| (v as f32 - black * 65535.0).max(0.0) * scale);
            let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            let peak = rgb[0].max(rgb[1]).max(rgb[2]);
            // The whole pixel is held back, not only the channel that would clip.
            let gain = curve.gain(luma).min(1.0 / peak.max(1e-7));
            for (out, v) in px.iter_mut().zip(rgb) {
                *out = (v * gain * 65535.0 + 0.5) as u16;
            }
        }
    });
}

/// Linear brightness of the sky of one picture.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SkyLevels {
    middle: f32,
    /// Median of the darkest tile, usually a corner darkened by the lens.
    darkest: f32,
}

fn median(values: &mut [f32]) -> f32 {
    crate::calibration::fast_median(values)
}

/// `None` when no tile of the picture is mostly sky.
fn measure_sky(img: &LinearImage, mask: Option<&SkyMask>) -> Option<SkyLevels> {
    let (w, h) = (img.width as usize, img.height as usize);
    let mask = mask.filter(|m| m.width > 0 && m.height > 0);
    let is_sky = |x: usize, y: usize| {
        mask.is_none_or(|m| {
            let mx = (x * m.width as usize + m.width as usize / 2) / w;
            let my = (y * m.height as usize + m.height as usize / 2) / h;
            m.get(mx as u32, my as u32) >= 0.7
        })
    };
    let mut all = Vec::new();
    let mut darkest = f32::INFINITY;
    for ty in 0..TILES.1 {
        for tx in 0..TILES.0 {
            let (xs, ys) = (tx * w / TILES.0..(tx + 1) * w / TILES.0, ty * h / TILES.1..(ty + 1) * h / TILES.1);
            let size = xs.len() * ys.len();
            let mut sky: Vec<f32> = ys
                .flat_map(|y| xs.clone().map(move |x| (x, y)))
                .filter(|(x, y)| is_sky(*x, *y))
                .map(|(x, y)| {
                    let rgb = img.get_rgb_f32(x as u32, y as u32);
                    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
                })
                .collect();
            all.extend_from_slice(&sky);
            if !sky.is_empty() && sky.len() * 10 >= size * 9 {
                darkest = darkest.min(median(&mut sky));
            }
        }
    }
    darkest.is_finite().then(|| SkyLevels { middle: median(&mut all), darkest })
}

/// Whole slider position that brings the sky level `middle` to [`AUTO_SKY`] after `black` is gone.
fn amount_for(middle: f32, black: f32) -> f32 {
    let x = ((middle - black) / (1.0 - black)).max(0.0);
    let target = srgb_to_linear(AUTO_SKY);
    (0..=100).map(|a| a as f32).find(|a| x * Curve::new(*a).gain(x) >= target).unwrap_or(100.0)
}

impl DevelopConfig {
    /// Linear level that Stretch takes for black.
    pub(crate) fn stretch_black(&self) -> f32 {
        let black = self.sky_black.clamp(0.0, MAX_SKY_BLACK) / 100.0 * self.sky_level.clamp(0.0, 0.5);
        // `max` also turns NaN into 0.
        black.max(0.0)
    }

    /// The sky of `img` as Stretch gets it: without the haze that the settings remove.
    fn sky_before_stretch(&self, img: &LinearImage, mask: Option<&SkyMask>) -> Option<SkyLevels> {
        let mut small = downsample_to(img, SKY_MEASURE_EDGE);
        if self.dehaze > 0.0 {
            apply_dehaze(&mut small, self.dehaze);
        }
        measure_sky(&small, mask)
    }

    /// Choose Stretch, Sky black and the sky level for the stack `img` (sensor orientation, not
    /// developed). Returns `false`, and changes nothing, when there is not enough sky.
    pub fn auto_stretch(&mut self, img: &LinearImage, mask: Option<&SkyMask>) -> bool {
        let Some(sky) = self.sky_before_stretch(img, mask) else {
            return false;
        };
        self.sky_level = sky.darkest;
        self.sky_black = AUTO_SKY_BLACK;
        self.stretch = amount_for(sky.middle, self.stretch_black());
        true
    }

    /// Measure the sky level again, after the haze removal has changed: a level from before would
    /// turn dark sky black. Returns `false`, and leaves the level alone, when there is not enough sky.
    pub fn update_sky_level(&mut self, img: &LinearImage, mask: Option<&SkyMask>) -> bool {
        let sky = self.sky_before_stretch(img, mask);
        if let Some(sky) = sky {
            self.sky_level = sky.darkest;
        }
        sky.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::develop::apply_develop;
    use crate::image_buf::linear_to_srgb;

    fn flat(w: u32, h: u32, rgb: [f32; 3]) -> LinearImage {
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set_rgb_f32(x, y, rgb);
            }
        }
        img
    }

    /// Night sky that is three times darker in the corners, above black ground.
    fn night() -> (LinearImage, SkyMask) {
        let (w, h) = (360u32, 240u32);
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..200 {
            for x in 0..w {
                let (dx, dy) = (x as f32 / 180.0 - 1.0, y as f32 / 100.0 - 1.0);
                let v = 0.013 / (1.0 + (dx * dx + dy * dy));
                img.set_rgb_f32(x, y, [v * 1.1, v, v * 0.8]);
            }
        }
        (img, SkyMask::from_horizon_line(w, h, 200.0, 200.0, 0.0))
    }

    fn on(stretch: f32, sky_black: f32, sky_level: f32) -> DevelopConfig {
        DevelopConfig { enabled: true, stretch, sky_black, sky_level, ..Default::default() }
    }

    #[test]
    fn nothing_to_do_leaves_the_picture_alone() {
        let (src, _) = night();
        // Without a measured level Sky black has nothing to take off.
        for cfg in [on(0.0, 0.0, 0.01), on(0.0, 50.0, 0.0)] {
            assert!(!cfg.is_active());
            let mut img = src.clone();
            apply_develop(&mut img, &cfg, None);
            assert!(img.data == src.data);
        }
    }

    #[test]
    fn black_alone_is_a_plain_subtraction() {
        let mut img = flat(4, 4, [0.10, 0.08, 0.06]);
        apply_develop(&mut img, &on(0.0, 50.0, 0.04), None);
        let got = img.get_rgb_f32(1, 1);
        for (g, v) in got.iter().zip([0.10, 0.08, 0.06]) {
            assert!((g - (v - 0.02) / 0.98).abs() < 2e-5, "{got:?}");
        }
    }

    #[test]
    fn the_curve_rises_and_keeps_both_ends() {
        for amount in [1.0, 40.0, 100.0] {
            let mut ramp = LinearImage::new_zeroed(256, 256);
            for (i, px) in ramp.data.chunks_mut(3).enumerate() {
                px.fill(i as u16);
            }
            apply_stretch(&mut ramp, amount, 0.0);
            let v: Vec<u16> = ramp.data.chunks(3).map(|p| p[0]).collect();
            assert_eq!((v[0], v[65535]), (0, 65535));
            assert!(v.windows(2).all(|w| w[0] <= w[1]), "amount {amount}");
            assert!(v.iter().enumerate().all(|(i, v)| *v as usize + 1 >= i), "amount {amount}");
        }
    }

    #[test]
    fn colours_stay_and_bright_stars_do_not_lose_one_channel() {
        for rgb in [[0.004, 0.010, 0.020], [0.3, 0.5, 0.95]] {
            let mut img = flat(2, 2, rgb);
            apply_stretch(&mut img, 60.0, 0.0);
            let got = img.get_rgb_f32(0, 0);
            assert!(got[1] > rgb[1] && got[2] <= 1.0);
            assert!((got[0] / got[2] - rgb[0] / rgb[2]).abs() < 2e-3, "{rgb:?} became {got:?}");
        }
    }

    #[test]
    fn values_out_of_range_are_limited() {
        let cfg = on(500.0, 400.0, 0.01);
        assert!((cfg.stretch_black() - 0.008).abs() < 1e-6);
        let (mut wild, mut most) = (night().0, night().0);
        apply_develop(&mut wild, &cfg, None);
        apply_develop(&mut most, &on(100.0, MAX_SKY_BLACK, 0.01), None);
        assert!(wild.data == most.data);

        assert!(!on(f32::NAN, 50.0, f32::NAN).is_active());
        let (mut nan, mut plain) = (night().0, night().0);
        apply_develop(&mut nan, &on(50.0, f32::NAN, 0.01), None);
        apply_develop(&mut plain, &on(50.0, 0.0, 0.01), None);
        assert!(nan.data == plain.data);
    }

    #[test]
    fn auto_opens_the_sky_and_turns_none_of_it_black() {
        let (img, mask) = night();
        for dehaze in [0.0, 60.0] {
            let mut cfg = on(0.0, 0.0, 0.0);
            cfg.dehaze = dehaze;
            assert!(cfg.auto_stretch(&img, Some(&mask)));
            assert_eq!((cfg.sky_black, cfg.dehaze), (AUTO_SKY_BLACK, dehaze));
            let mut from_small = on(0.0, 0.0, 0.0);
            from_small.dehaze = dehaze;
            from_small.auto_stretch(&downsample_to(&img, 180), Some(&mask));
            assert!((from_small.sky_level / cfg.sky_level - 1.0).abs() < 0.03, "dehaze {dehaze}");
            let mut out = img.clone();
            apply_develop(&mut out, &cfg, None);
            let sky = measure_sky(&out, Some(&mask)).unwrap();
            let shown = linear_to_srgb(sky.middle);
            assert!((shown - AUTO_SKY).abs() < 0.015, "dehaze {dehaze}: sky at {shown}");
            let black = out.data[..360 * 195 * 3].chunks(3).filter(|p| p[1] == 0).count();
            assert_eq!(black, 0, "dehaze {dehaze}");
        }
    }

    #[test]
    fn the_sky_level_follows_the_haze_removal() {
        let (img, mask) = night();
        let mut cfg = on(0.0, 0.0, 0.0);
        assert!(cfg.auto_stretch(&img, Some(&mask)));
        let (level, amount) = (cfg.sky_level, cfg.stretch);
        cfg.dehaze = 80.0;
        assert!(cfg.update_sky_level(&img, Some(&mask)));
        assert!(cfg.sky_level < level && cfg.stretch == amount, "{} from {level}", cfg.sky_level);
    }

    #[test]
    fn auto_needs_sky_and_leaves_bright_sky_alone() {
        let before = on(12.0, 34.0, 0.005);
        let mut cfg = before.clone();
        let ground = SkyMask { width: 4, height: 4, alpha: vec![0.0; 16] };
        assert!(!cfg.auto_stretch(&night().0, Some(&ground)));
        assert!(!cfg.update_sky_level(&night().0, Some(&ground)));
        assert!(!cfg.auto_stretch(&LinearImage::new_zeroed(0, 0), None));
        assert_eq!(cfg, before);
        assert!(cfg.auto_stretch(&flat(120, 80, [0.4; 3]), None));
        assert_eq!(cfg.stretch, 0.0);
    }

    #[test]
    fn a_change_of_brightness_stays_in_the_picture() {
        // Fixed curve: a frame 1% brighter is still brighter, but not by more than before.
        let (img, mask) = night();
        let mut cfg = on(0.0, 0.0, 0.0);
        cfg.auto_stretch(&img, Some(&mask));
        let level = |gain: f32| {
            let mut out = img.clone();
            crate::flicker::apply_gain_in_place(&mut out, gain);
            apply_develop(&mut out, &cfg, None);
            linear_to_srgb(measure_sky(&out, Some(&mask)).unwrap().middle)
        };
        let step = level(1.03) / level(1.0) - 1.0;
        assert!(step > 0.004 && step < 0.03, "3% became {step}");
    }
}
