//! Astro stage: star saturation, star reduction, star colour calibration and star-protected
//! chroma denoise. Every option is an independent ON/OFF switch. The settings also hold the star
//! shape correction, which runs earlier: see [`crate::star_correct`].
//!
//! The stage runs on the stacked output frame, in place, before orientation. All spatial sizes
//! go through [`ScaledRadius`], so a 1600 px proxy and a 6000 px export look the same. The
//! only full-frame scratch memory is a one-byte star mask and two half-resolution chroma
//! planes; the star tools work on small per-star patches.

use crate::cache::{downsample_proxy, ScaledRadius, MAX_PROXY_DIM};
use crate::calibration::fast_median;
use crate::image_buf::{float_to_u16, LinearImage, SkyMask};
use crate::star_color::{fit_cast, StarColorRefs};
use crate::stars::{detect_stars, Star, StarDetectConfig};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// How star colour calibration finds the colour cast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StarColorMode {
    /// The median star of the field is taken as white.
    #[default]
    CatalogFree,
    /// Measured colours are compared with the Gaia colours of the same stars. Needs a plate
    /// solution; a frame without one uses the catalog-free estimate.
    Photometric,
}

/// What star colour calibration did on one frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct StarColorResult {
    /// `None`: too few stars for either estimate; the previous gains fade towards neutral.
    pub method: Option<StarColorMode>,
    /// Stars behind the estimate.
    pub stars: usize,
    /// Red, green and blue gains applied to star light, after smoothing over time.
    pub gain: [f32; 3],
}

/// Settings of the `Astro Settings` card. Everything is off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AstroConfig {
    /// Star Masking & Star Saturation.
    pub star_saturation_enabled: bool,
    /// Colour saturation multiplier applied to star light only (`1.0` = unchanged).
    pub star_saturation: f32,
    /// Soft edge of the star mask, in pixels at a 1600 px short edge.
    pub star_mask_feather: f32,
    /// Star Shape Correction: put the light smeared by the lens back into the star. Runs before
    /// the astro stage.
    pub star_shape_enabled: bool,
    /// `0.0..=1.0`: mix of the plain and the corrected frame.
    pub star_shape_strength: f32,
    /// Star Reduction.
    pub star_reduction_enabled: bool,
    /// `0.0..=1.0`: how far star halos are pulled in.
    pub star_reduction_strength: f32,
    /// Star colour calibration.
    pub color_calibration_enabled: bool,
    /// Where star colour calibration takes its reference from.
    pub star_color_mode: StarColorMode,
    /// Classical chroma denoise.
    pub chroma_denoise_enabled: bool,
    /// `0.0..=1.0`.
    pub chroma_denoise_strength: f32,
}

impl Default for AstroConfig {
    fn default() -> Self {
        Self {
            star_saturation_enabled: false,
            star_saturation: 1.5,
            star_mask_feather: 3.0,
            star_shape_enabled: false,
            star_shape_strength: 1.0,
            star_reduction_enabled: false,
            star_reduction_strength: 0.5,
            color_calibration_enabled: false,
            star_color_mode: StarColorMode::CatalogFree,
            chroma_denoise_enabled: false,
            chroma_denoise_strength: 0.5,
        }
    }
}

impl AstroConfig {
    /// True when at least one option of the astro stage would change the image. The star shape
    /// correction does not count: it is not part of the stage.
    pub fn is_active(&self) -> bool {
        (self.star_saturation_enabled && (self.star_saturation - 1.0).abs() > 1e-3)
            || (self.star_reduction_enabled && self.star_reduction_strength > 1e-3)
            || self.color_calibration_enabled
            || (self.chroma_denoise_enabled && self.chroma_denoise_strength > 1e-3)
    }

    /// True when star colour calibration wants a plate solution.
    pub fn wants_plate_solution(&self) -> bool {
        self.color_calibration_enabled && self.star_color_mode == StarColorMode::Photometric
    }

    /// Stable key of the astro stage for proxy caching (`f32` fields hashed by bit pattern).
    pub fn cache_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            self.star_saturation_enabled,
            self.star_saturation.to_bits(),
            self.star_mask_feather.to_bits(),
            self.star_reduction_enabled,
            self.star_reduction_strength.to_bits(),
            self.color_calibration_enabled,
            self.chroma_denoise_enabled,
            self.chroma_denoise_strength.to_bits(),
            self.star_color_mode,
        )
            .hash(&mut h);
        h.finish()
    }
}

/// State carried from one output frame to the next so per-frame estimates do not flicker.
#[derive(Clone, Copy, Debug, Default)]
pub struct AstroState {
    color_gain: Option<[f32; 3]>,
    star_color: Option<StarColorResult>,
    frames_seen: usize,
}

impl AstroState {
    /// White-balance gains currently in effect (`None` before the first calibrated frame).
    pub fn color_gain(&self) -> Option<[f32; 3]> {
        self.color_gain
    }

    /// What star colour calibration did on the last frame (`None` when it did not run).
    pub fn star_color(&self) -> Option<StarColorResult> {
        self.star_color
    }
}

/// Stars used for a colour estimate must number at least this many.
const MIN_COLOR_STARS: usize = 15;
/// Rows per parallel band when star colour gains are applied.
const GAIN_BAND_ROWS: usize = 64;
/// Share of a new colour estimate blended in per frame.
const COLOR_SMOOTHING: f32 = 0.15;
/// Largest radial magnification of the star-reduction warp; below 1.5 the mapping stays
/// monotonic, which is what rules out a dark ring.
const MAX_REDUCTION_K: f32 = 0.45;

#[inline]
pub(crate) fn luma(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

#[inline]
pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How strongly a star of this detection SNR is processed: nothing at the detection limit,
/// fully from twice that. A star hovering at the limit therefore fades in and out over a
/// sequence instead of switching on and off from frame to frame.
#[inline]
pub(crate) fn snr_weight(snr: f32) -> f32 {
    smoothstep(6.0, 12.0, snr)
}

/// Measured shape of one star.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StarShape {
    pub(crate) cx: f32,
    pub(crate) cy: f32,
    /// Local sky background around the star.
    pub(crate) bg: [f32; 3],
    /// Half width at half maximum in pixels.
    pub(crate) hwhm: f32,
}

/// Largest star radius considered, proportional to the frame.
pub(crate) fn max_star_radius(w: u32, h: u32) -> f32 {
    ScaledRadius::from_px_at_ref(24.0, ScaledRadius::DEFAULT_REF_DIM)
        .px_for(w, h)
        .max(8.0)
}

/// A detected star plus how far its true centre may be from the listed position (stars found
/// on a downsampled copy are only known to about one proxy pixel).
#[derive(Clone, Copy, Debug)]
pub(crate) struct AstroStar {
    pub(crate) star: Star,
    pub(crate) search: i32,
}

/// Measure every star once (in parallel); the result is shared by the tools that follow.
pub(crate) fn measure_stars(img: &LinearImage, stars: &[AstroStar], rmax: f32) -> Vec<Option<StarShape>> {
    stars.par_iter().map(|s| measure_star(img, s, rmax)).collect()
}

fn measure_star(img: &LinearImage, astro_star: &AstroStar, rmax: f32) -> Option<StarShape> {
    let (w, h) = (img.width as i32, img.height as i32);
    let star = &astro_star.star;
    let (mut cx, mut cy) = (star.x, star.y);
    let (mut ix, mut iy) = (cx.round() as i32, cy.round() as i32);
    let ring = (rmax.ceil() as i32 + 2).max(5);
    // Only the centroid window has to fit; ring and profile samples clamp at the frame edge,
    // so stars close to the border are still handled.
    let margin = astro_star.search + 3;
    if ix < margin || iy < margin || ix >= w - margin || iy >= h - margin {
        return None;
    }

    if astro_star.search > 0 {
        // Re-centre at full resolution: brightest pixel nearby, then a 5x5 centroid.
        let s = astro_star.search;
        let (mut best, mut bx, mut by) = (f32::MIN, ix, iy);
        for dy in -s..=s {
            for dx in -s..=s {
                let v = luma(img.get_rgb_f32((ix + dx) as u32, (iy + dy) as u32));
                if v > best {
                    (best, bx, by) = (v, ix + dx, iy + dy);
                }
            }
        }
        let mut floor = f32::MAX;
        for dy in -2..=2 {
            for dx in -2..=2 {
                floor = floor.min(luma(img.get_rgb_f32((bx + dx) as u32, (by + dy) as u32)));
            }
        }
        let (mut sw, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32);
        for dy in -2..=2 {
            for dx in -2..=2 {
                let v = luma(img.get_rgb_f32((bx + dx) as u32, (by + dy) as u32)) - floor;
                sw += v;
                sx += v * (bx + dx) as f32;
                sy += v * (by + dy) as f32;
            }
        }
        if sw > 0.0 {
            (cx, cy) = (sx / sw, sy / sw);
        } else {
            (cx, cy) = (bx as f32, by as f32);
        }
        (ix, iy) = (cx.round() as i32, cy.round() as i32);
    }

    // Background: per-channel median on a ring just outside the largest star radius.
    let mut samples: [Vec<f32>; 3] = [Vec::with_capacity(24), Vec::with_capacity(24), Vec::with_capacity(24)];
    for k in 0..24 {
        let a = k as f32 * std::f32::consts::TAU / 24.0;
        let px = (cx + a.cos() * ring as f32).round() as i32;
        let py = (cy + a.sin() * ring as f32).round() as i32;
        let rgb = img.get_rgb_f32(px.clamp(0, w - 1) as u32, py.clamp(0, h - 1) as u32);
        for c in 0..3 {
            samples[c].push(rgb[c]);
        }
    }
    // Pixel noise from neighbouring samples: a ridge crossing the ring makes only two jumps.
    let ring_luma: Vec<f32> = (0..24).map(|k| luma([samples[0][k], samples[1][k], samples[2][k]])).collect();
    let mut steps: Vec<f32> = (0..24).map(|k| (ring_luma[(k + 1) % 24] - ring_luma[k]).abs()).collect();
    let ring_noise = fast_median(&mut steps);
    let bg = [
        fast_median(&mut samples[0]),
        fast_median(&mut samples[1]),
        fast_median(&mut samples[2]),
    ];
    let bg_l = luma(bg);

    let mut peak = 0.0f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            peak = peak.max(luma(img.get_rgb_f32((ix + dx) as u32, (iy + dy) as u32)));
        }
    }
    let amp = peak - bg_l;
    if amp <= 1e-4 {
        return None;
    }

    // Half width at half maximum, averaged over eight directions.
    let half = bg_l + 0.5 * amp;
    let mut sum = 0.0f32;
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::FRAC_PI_4;
        let (dx, dy) = (a.cos(), a.sin());
        let mut r = 0.5f32;
        let mut prev = peak;
        let mut hit = rmax;
        while r <= rmax {
            let v = luma(sample_bilinear(img, cx + dx * r, cy + dy * r));
            if v < half {
                // Linear interpolation between the last two samples.
                let t = if (prev - v).abs() > 1e-9 { (prev - half) / (prev - v) } else { 0.0 };
                hit = (r - 0.5) + 0.5 * t.clamp(0.0, 1.0);
                break;
            }
            prev = v;
            r += 0.5;
        }
        sum += hit;
    }
    let hwhm = (sum / 8.0).max(0.5);
    if hwhm >= rmax * 0.95 {
        // Not a star: the moon, a cloud edge, a lamp.
        return None;
    }

    // Next to a ridge the ring lies partly or mostly on the ground, and the whole sky around
    // the star would count as star light. Real star light is gone three half widths out: when
    // a third of the directions are still brighter there, or a fifth (a gap in the ridge) are
    // much brighter, `bg` is not the background of this star.
    let far = (3.0 * hwhm + 2.0).min(ring as f32);
    let mut around: Vec<f32> = (0..24)
        .map(|k| {
            let a = k as f32 * std::f32::consts::TAU / 24.0;
            luma(sample_bilinear(img, cx + a.cos() * far, cy + a.sin() * far)) - bg_l
        })
        .collect();
    around.sort_unstable_by(f32::total_cmp);
    if around[16] > (2.0 * ring_noise).max(0.1 * amp) || around[19] > (4.0 * ring_noise).max(0.2 * amp) {
        return None;
    }
    Some(StarShape { cx, cy, bg, hwhm })
}

#[inline]
pub(crate) fn sample_bilinear(img: &LinearImage, x: f32, y: f32) -> [f32; 3] {
    let maxx = (img.width - 1) as f32;
    let maxy = (img.height - 1) as f32;
    let x = x.clamp(0.0, maxx);
    let y = y.clamp(0.0, maxy);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(img.width - 1);
    let y1 = (y0 + 1).min(img.height - 1);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (a, b, c, d) = (
        img.get_rgb_f32(x0, y0),
        img.get_rgb_f32(x1, y0),
        img.get_rgb_f32(x0, y1),
        img.get_rgb_f32(x1, y1),
    );
    let mut out = [0.0f32; 3];
    for i in 0..3 {
        let top = a[i] + (b[i] - a[i]) * fx;
        let bot = c[i] + (d[i] - c[i]) * fx;
        out[i] = top + (bot - top) * fy;
    }
    out
}

/// Dense star list for the astro tools (the alignment list is capped and grid-thinned).
///
/// Frames larger than the proxy size are searched on a downsampled copy: the detector only
/// accepts compact peaks, and at full resolution a bright star is wider than it allows. It
/// also means the preview proxy and the export pick the same stars.
pub(crate) fn detect_astro_stars(img: &LinearImage, mask: Option<&SkyMask>) -> Vec<AstroStar> {
    let cfg = StarDetectConfig {
        threshold_sigma: 5.0,
        max_stars: 20_000,
        min_mask_alpha: 0.7,
    };
    if img.width.max(img.height) <= MAX_PROXY_DIM {
        return detect_stars(img, mask, &cfg)
            .into_iter()
            .map(|star| AstroStar { star, search: 0 })
            .collect();
    }
    let proxy = downsample_proxy(img, MAX_PROXY_DIM);
    let sx = img.width as f32 / proxy.width as f32;
    let sy = img.height as f32 / proxy.height as f32;
    let search = sx.max(sy).ceil() as i32 + 1;
    detect_stars(&proxy, mask, &cfg)
        .into_iter()
        .map(|mut star| {
            star.x = (star.x + 0.5) * sx - 0.5;
            star.y = (star.y + 0.5) * sy - 0.5;
            AstroStar { star, search }
        })
        .collect()
}

/// Run every enabled astro option on `img` in place.
///
/// `mask` (same orientation as `img`, any resolution) limits star work to the sky.
/// `state` carries the smoothed colour gains between consecutive output frames; pass a fresh
/// `AstroState` for a single preview frame.
pub fn apply_astro(
    img: &mut LinearImage,
    mask: Option<&SkyMask>,
    cfg: &AstroConfig,
    state: &mut AstroState,
) {
    apply_astro_with_refs(img, mask, cfg, state, None)
}

/// [`apply_astro`] with the catalog stars of the frame for photometric star colour. `refs` may
/// come from the full-size frame when `img` is a proxy of it.
pub fn apply_astro_with_refs(
    img: &mut LinearImage,
    mask: Option<&SkyMask>,
    cfg: &AstroConfig,
    state: &mut AstroState,
    refs: Option<&StarColorRefs>,
) {
    state.star_color = None;
    if !cfg.is_active() || img.width < 32 || img.height < 32 {
        return;
    }
    let stars = detect_astro_stars(img, mask);
    let rmax = max_star_radius(img.width, img.height);
    // Centre and width of each star, measured once. Colour calibration and chroma denoise
    // do not move or resize stars, so the first three tools share it; saturation measures
    // again because star reduction has changed the widths by then.
    let shapes = measure_stars(img, &stars, rmax);

    if cfg.color_calibration_enabled {
        let photometric = refs
            .filter(|_| cfg.star_color_mode == StarColorMode::Photometric)
            .and_then(|refs| estimate_photometric_gains(img, &stars, &shapes, refs))
            .map(|(gain, n)| (StarColorMode::Photometric, gain, n));
        let estimate = photometric.or_else(|| {
            let colors = measure_star_colors(img, &stars, &shapes, 2);
            estimate_star_white_balance(&colors).map(|gain| (StarColorMode::CatalogFree, gain, colors.len()))
        });
        let gain = state.advance_color_gain(estimate.map(|e| e.1));
        state.star_color = Some(StarColorResult {
            method: estimate.map(|e| e.0),
            stars: estimate.map_or(0, |e| e.2),
            gain,
        });
        apply_star_color_gain(img, mask, &stars, &shapes, cfg.star_mask_feather, gain);
    }
    state.frames_seen += 1;

    if cfg.chroma_denoise_enabled && cfg.chroma_denoise_strength > 1e-3 {
        let protect = build_star_mask(img, &shapes, cfg.star_mask_feather);
        chroma_denoise(img, &protect, cfg.chroma_denoise_strength.clamp(0.0, 1.0));
    }
    if cfg.star_reduction_enabled && cfg.star_reduction_strength > 1e-3 {
        reduce_stars(img, mask, &stars, &shapes, rmax, cfg.star_reduction_strength.clamp(0.0, 1.0));
    }
    if cfg.star_saturation_enabled && (cfg.star_saturation - 1.0).abs() > 1e-3 {
        saturate_stars(
            img,
            mask,
            &stars,
            rmax,
            cfg.star_saturation.clamp(0.0, 4.0),
            cfg.star_mask_feather,
        );
    }
}

impl AstroState {
    /// Blend a new per-frame estimate into the running gains. The first frame of a sequence
    /// adopts its estimate directly; later frames move towards theirs (or back towards
    /// neutral when a frame has too few stars), so the colour never jumps between frames.
    fn advance_color_gain(&mut self, estimate: Option<[f32; 3]>) -> [f32; 3] {
        const NEUTRAL: [f32; 3] = [1.0, 1.0, 1.0];
        let next = match (self.color_gain, estimate) {
            (None, Some(e)) if self.frames_seen == 0 => e,
            (prev, target) => {
                let prev = prev.unwrap_or(NEUTRAL);
                let target = target.unwrap_or(NEUTRAL);
                [
                    prev[0] + COLOR_SMOOTHING * (target[0] - prev[0]),
                    prev[1] + COLOR_SMOOTHING * (target[1] - prev[1]),
                    prev[2] + COLOR_SMOOTHING * (target[2] - prev[2]),
                ]
            }
        };
        self.color_gain = Some(next);
        next
    }
}

/// Colour of one star as measured on the image.
#[derive(Clone, Copy, Debug)]
struct MeasuredColor {
    x: f32,
    y: f32,
    /// `ln(R/G)` of the background-subtracted flux.
    rg: f32,
    /// `ln(B/G)` of the background-subtracted flux.
    bg: f32,
}

/// Background-subtracted colours of the unsaturated, clearly detected stars, from a window of
/// `half` pixels to each side of the star.
fn measure_star_colors(
    img: &LinearImage,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    half: i32,
) -> Vec<MeasuredColor> {
    let (w, h) = (img.width as i32, img.height as i32);
    let mut out = Vec::new();
    for (star, shape) in stars.iter().zip(shapes) {
        let Some(shape) = shape.filter(|_| star.star.snr >= 8.0) else {
            continue;
        };
        let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
        // Re-centring can leave a star so close to the border that its window would not fit;
        // it is not used for the colour estimate.
        if ix < half || iy < half || ix >= w - half || iy >= h - half {
            continue;
        }
        let mut flux = [0.0f32; 3];
        let mut clipped = false;
        for dy in -half..=half {
            for dx in -half..=half {
                let rgb = img.get_rgb_f32((ix + dx) as u32, (iy + dy) as u32);
                if rgb.iter().any(|&v| v > 0.92) {
                    clipped = true;
                }
                for c in 0..3 {
                    flux[c] += rgb[c] - shape.bg[c];
                }
            }
        }
        if clipped || flux.iter().any(|&f| f <= 1e-4) {
            continue;
        }
        out.push(MeasuredColor {
            x: shape.cx,
            y: shape.cy,
            rg: (flux[0] / flux[1]).ln(),
            bg: (flux[2] / flux[1]).ln(),
        });
    }
    out
}

/// Half size of the flux window for photometric colour: two pixels on a proxy, and the same
/// share of the picture at full size. A lens spreads red and blue light wider than green, so a
/// window fixed in pixels would measure a different colour at each size.
fn flux_half_window(w: u32, h: u32) -> i32 {
    ((2.5 * w.max(h) as f32 / MAX_PROXY_DIM as f32 - 0.5).round() as i32).max(2)
}

/// White-balance gains that make the median star neutral.
///
/// The light of a field of stars averages out close to white, while skyglow, light pollution
/// and atmospheric extinction tint everything alike. The median star colour (background
/// subtracted, unsaturated stars only) therefore measures the cast on star light. Gains are
/// normalised so luminance is unchanged, and [`apply_star_color_gain`] applies them only to
/// star excess light above the local sky background so sky and foreground remain untouched.
fn estimate_star_white_balance(colors: &[MeasuredColor]) -> Option<[f32; 3]> {
    if colors.len() < MIN_COLOR_STARS {
        return None;
    }
    let mut log_rg: Vec<f32> = colors.iter().map(|c| c.rg).collect();
    let mut log_bg: Vec<f32> = colors.iter().map(|c| c.bg).collect();
    Some(gains_from_cast(fast_median(&mut log_rg), fast_median(&mut log_bg)))
}

/// Gains that give matched stars their catalog colours, with the number of stars used.
fn estimate_photometric_gains(
    img: &LinearImage,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    refs: &StarColorRefs,
) -> Option<([f32; 3], usize)> {
    let half = flux_half_window(img.width, img.height);
    let colors = measure_star_colors(img, stars, shapes, half);
    let positions: Vec<(f32, f32)> = colors.iter().map(|c| (c.x, c.y)).collect();
    let pairs: Vec<([f32; 2], [f32; 2])> = refs
        .match_colors(&positions, img.width, img.height, half)
        .into_iter()
        .zip(&colors)
        .filter_map(|(expected, c)| Some((expected?, [c.rg, c.bg])))
        .collect();
    if pairs.len() < MIN_COLOR_STARS {
        return None;
    }
    let [rg, bg] = fit_cast(&pairs);
    Some((gains_from_cast(rg, bg), pairs.len()))
}

/// Luminance-preserving gains that remove a cast given as `ln(R/G)` and `ln(B/G)`.
fn gains_from_cast(rg: f32, bg: f32) -> [f32; 3] {
    let gr = (-rg).exp().clamp(0.5, 2.0);
    let gb = (-bg).exp().clamp(0.5, 2.0);
    let norm = 1.0 / (0.2126 * gr + 0.7152 + 0.0722 * gb);
    [gr * norm, norm, gb * norm]
}

/// Share of sky at a pixel of a `w` x `h` picture; `1.0` without a mask. The mask may have any size.
fn sky_alpha(mask: Option<&SkyMask>, w: u32, h: u32) -> impl Fn(u32, u32) -> f32 + Sync + '_ {
    move |x, y| match mask {
        Some(m) if m.width > 0 && m.height > 0 => {
            // Outside the outer pixel centres of a small mask its border values go on.
            let mx = ((x as f32 + 0.5) * (m.width as f32 / w as f32) - 0.5).clamp(0.0, (m.width - 1) as f32);
            let my = ((y as f32 + 0.5) * (m.height as f32 / h as f32) - 0.5).clamp(0.0, (m.height - 1) as f32);
            m.sample_bilinear(mx, my).clamp(0.0, 1.0)
        }
        _ => 1.0,
    }
}

/// True when [`sky_alpha`] is exactly `1.0` at every pixel up to `r` px from `(x, y)`, so that a
/// star far from the ground needs no look at the mask for each of its pixels.
fn only_sky(mask: Option<&SkyMask>, w: u32, h: u32, (x, y): (i32, i32), r: i32) -> bool {
    let Some(m) = mask.filter(|m| m.width > 0 && m.height > 0) else { return true };
    // Mask pixels that the samples read, with one more on each side against rounding.
    let span = |at: i32, size: u32, mask_size: u32| {
        let place = |v: i32| (v as f32 + 0.5) * (mask_size as f32 / size as f32) - 0.5;
        let last = mask_size as i32 - 1;
        let low = (place(at - r).floor() as i32 - 1).clamp(0, last);
        let high = (place(at + r).ceil() as i32 + 1).clamp(0, last);
        (low as usize, high as usize)
    };
    let ((x0, x1), (y0, y1)) = (span(x, w, m.width), span(y, h, m.height));
    let row = m.width as usize;
    (y0..=y1).all(|y| m.alpha[y * row + x0..=y * row + x1].iter().all(|&a| a == 1.0))
}

/// Apply `gain` strictly to star discs (excess light above each star's local sky background),
/// leaving the sky background, foreground/ground, and clipped star cores untouched.
fn apply_star_color_gain(
    img: &mut LinearImage,
    mask: Option<&SkyMask>,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    feather_ref_px: f32,
    gain: [f32; 3],
) {
    if gain.iter().all(|g| (g - 1.0).abs() < 1e-4) {
        return;
    }
    let (img_w, img_h) = (img.width, img.height);
    let (w, h) = (img_w as i32, img_h as i32);
    let feather = ScaledRadius::from_px_at_ref(feather_ref_px.max(0.0), ScaledRadius::DEFAULT_REF_DIM)
        .px_for(img_w, img_h)
        .max(1.0);
    let sky_alpha = sky_alpha(mask, img_w, img_h);

    let mut max_w = vec![0u8; img_w as usize * img_h as usize];
    let active: Vec<(&AstroStar, StarShape)> = stars
        .iter()
        .zip(shapes)
        .filter(|(s, _)| snr_weight(s.star.snr) > 0.0)
        .filter_map(|(s, sh)| sh.map(|shape| (s, shape)))
        .collect();

    // Every pixel only depends on the stars whose disc covers it, taken in star order. The
    // frame is therefore cut into bands of rows that are processed in parallel; each band
    // visits its own stars in the original order and touches only its own rows, which gives
    // the same result as one serial sweep, bit for bit.
    let (img_wu, img_hu) = (img_w as usize, img_h as usize);
    let in_sky: Vec<bool> = active
        .iter()
        .map(|(_, shape)| {
            let r = (2.0 * shape.hwhm + 1.0 + feather).ceil() as i32;
            only_sky(mask, img_w, img_h, (shape.cx.round() as i32, shape.cy.round() as i32), r)
        })
        .collect();
    let n_bands = img_hu.div_ceil(GAIN_BAND_ROWS);
    let mut band_stars: Vec<Vec<usize>> = vec![Vec::new(); n_bands];
    for (i, (_, shape)) in active.iter().enumerate() {
        let r = (2.0 * shape.hwhm + 1.0 + feather).ceil() as i32;
        let iy = shape.cy.round() as i32;
        let (lo, hi) = ((iy - r).max(0), (iy + r).min(h - 1));
        if lo > hi {
            continue;
        }
        let (first, last) = (lo as usize / GAIN_BAND_ROWS, hi as usize / GAIN_BAND_ROWS);
        for members in &mut band_stars[first..=last] {
            members.push(i);
        }
    }

    img.data
        .par_chunks_mut(GAIN_BAND_ROWS * img_wu * 3)
        .zip(max_w.par_chunks_mut(GAIN_BAND_ROWS * img_wu))
        .zip(band_stars.par_iter())
        .enumerate()
        .for_each(|(band, ((data, band_w), members))| {
            let y_lo = (band * GAIN_BAND_ROWS) as i32;
            let y_hi = y_lo + (band_w.len() / img_wu) as i32;
            // Pass 1: record the highest star-mask weight at every pixel so overlapping
            // discs are only adjusted once (using the strongest star's weight).
            // Pass 2: calibrate each pixel at most once (on the star achieving that weight).
            for pass in 0..2 {
                for &i in members {
                    let (star, shape) = &active[i];
                    let snr_w = snr_weight(star.star.snr);
                    let core = 2.0 * shape.hwhm + 1.0;
                    let outer = core + feather;
                    let r = outer.ceil() as i32;
                    let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
                    for dy in -r..=r {
                        let y = iy + dy;
                        if y < y_lo || y >= y_hi {
                            continue;
                        }
                        for dx in -r..=r {
                            let x = ix + dx;
                            if x < 0 || x >= w {
                                continue;
                            }
                            let d = ((x as f32 - shape.cx).powi(2) + (y as f32 - shape.cy).powi(2)).sqrt();
                            let sky = if in_sky[i] { 1.0 } else { sky_alpha(x as u32, y as u32) };
                            let w_f = (1.0 - smoothstep(core, outer, d)) * snr_w * sky;
                            let w_u8 = (w_f * 255.0).round().clamp(0.0, 255.0) as u8;
                            if w_u8 == 0 {
                                continue;
                            }
                            let pix = (y - y_lo) as usize * img_wu + x as usize;
                            if pass == 0 {
                                band_w[pix] = band_w[pix].max(w_u8);
                                continue;
                            }
                            if w_u8 != band_w[pix] {
                                continue;
                            }
                            band_w[pix] = 0;

                            const INV: f32 = 1.0 / 65535.0;
                            let px = &mut data[pix * 3..pix * 3 + 3];
                            let rgb = [px[0] as f32 * INV, px[1] as f32 * INV, px[2] as f32 * INV];
                            let excess = [
                                (rgb[0] - shape.bg[0]).max(0.0),
                                (rgb[1] - shape.bg[1]).max(0.0),
                                (rgb[2] - shape.bg[2]).max(0.0),
                            ];
                            if luma(excess) <= 1e-6 {
                                continue;
                            }
                            // Clipped highlights have lost their colour; fade gains out towards
                            // them so a blown-out star core stays white instead of taking on a tint.
                            let peak = rgb[0].max(rgb[1]).max(rgb[2]);
                            let keep = smoothstep(0.90, 0.99, peak);
                            let blend = (1.0 - keep) * (w_u8 as f32 / 255.0);
                            for c in 0..3 {
                                let eff_g = 1.0 + (gain[c] - 1.0) * blend;
                                px[c] = float_to_u16((rgb[c] + excess[c] * (eff_g - 1.0)).clamp(0.0, 1.0));
                            }
                        }
                    }
                }
            }
        });
}

/// One-byte soft star mask (`255` = star) used to protect stars from chroma denoise.
fn build_star_mask(img: &LinearImage, shapes: &[Option<StarShape>], feather_ref_px: f32) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let feather = ScaledRadius::from_px_at_ref(feather_ref_px.max(0.0), ScaledRadius::DEFAULT_REF_DIM)
        .px_for(img.width, img.height)
        .max(1.0);
    let mut mask = vec![0u8; w * h];
    for shape in shapes.iter().flatten() {
        let core = 2.0 * shape.hwhm + 1.0;
        let outer = core + feather;
        let r = outer.ceil() as i32;
        let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
        for dy in -r..=r {
            let y = iy + dy;
            if y < 0 || y >= h as i32 {
                continue;
            }
            for dx in -r..=r {
                let x = ix + dx;
                if x < 0 || x >= w as i32 {
                    continue;
                }
                let d = ((x as f32 - shape.cx).powi(2) + (y as f32 - shape.cy).powi(2)).sqrt();
                let v = (255.0 * (1.0 - smoothstep(core, outer, d))) as u8;
                let cell = &mut mask[y as usize * w + x as usize];
                *cell = (*cell).max(v);
            }
        }
    }
    mask
}

/// Pull star halos in with a radial warp around each centroid.
///
/// Output pixel at distance `r` reads the source at `r * (1 + k * (1 - (r/R)^2))`: the centre
/// stays put (the core keeps its peak), the mapping returns to identity at the edge `R`, and
/// because it is monotonic every new value lies between the old value and the sky further
/// out. A star profile therefore narrows without ever dipping below its surroundings.
///
/// Ground is neither changed nor pulled into the sky.
fn reduce_stars(
    img: &mut LinearImage,
    mask: Option<&SkyMask>,
    stars: &[AstroStar],
    shapes: &[Option<StarShape>],
    rmax: f32,
    strength: f32,
) {
    // Faint stars first so that where two stars overlap the brighter one has the last word.
    let mut order: Vec<(&AstroStar, StarShape)> = stars
        .iter()
        .zip(shapes)
        .filter(|(s, _)| snr_weight(s.star.snr) > 0.0)
        .filter_map(|(s, shape)| shape.map(|shape| (s, shape)))
        .collect();
    order.sort_unstable_by(|a, b| a.0.star.flux.total_cmp(&b.0.star.flux));

    let (w, h) = (img.width as i32, img.height as i32);
    let alpha = sky_alpha(mask, img.width, img.height);
    // Least sky among the pixels that a bilinear sample at `(x, y)` reads.
    let sampled_sky = |x: f32, y: f32| -> f32 {
        let at = |v: f32, size: i32| (v as i32).clamp(0, size - 1) as u32;
        let (x0, x1) = (at(x.floor(), w), at(x.ceil(), w));
        let (y0, y1) = (at(y.floor(), h), at(y.ceil(), h));
        alpha(x0, y0).min(alpha(x1, y0)).min(alpha(x0, y1)).min(alpha(x1, y1))
    };
    let mut patch: Vec<[f32; 3]> = Vec::new();
    for (star, shape) in order {
        let k = MAX_REDUCTION_K * strength * snr_weight(star.star.snr);
        let radius = (3.0 * shape.hwhm + 2.0).clamp(4.0, rmax);
        let r = radius.ceil() as i32;
        let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
        let inside = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h;
        // The samples stay within the disc; two more pixels for rounding and interpolation.
        let mask = mask.filter(|_| !only_sky(mask, img.width, img.height, (ix, iy), r + 2));
        let side = (2 * r + 1) as usize;
        patch.clear();
        patch.resize(side * side, [0.0; 3]);
        for dy in -r..=r {
            for dx in -r..=r {
                let d = ((ix + dx) as f32 - shape.cx).hypot((iy + dy) as f32 - shape.cy);
                let dst = (dy + r) as usize * side + (dx + r) as usize;
                if !inside(ix + dx, iy + dy) {
                    continue;
                }
                let old = img.get_rgb_f32((ix + dx) as u32, (iy + dy) as u32);
                patch[dst] = if d >= radius {
                    old
                } else {
                    let scale = 1.0 + k * (1.0 - (d / radius).powi(2));
                    let sx = shape.cx + ((ix + dx) as f32 - shape.cx) * scale;
                    let sy = shape.cy + ((iy + dy) as f32 - shape.cy) * scale;
                    let new = sample_bilinear(img, sx, sy);
                    match mask {
                        Some(_) => {
                            let sky = alpha((ix + dx) as u32, (iy + dy) as u32) * sampled_sky(sx, sy);
                            if sky >= 1.0 { new } else { std::array::from_fn(|c| old[c] + (new[c] - old[c]) * sky) }
                        }
                        None => new,
                    }
                };
            }
        }
        for dy in -r..=r {
            for dx in -r..=r {
                if inside(ix + dx, iy + dy) {
                    let src = patch[(dy + r) as usize * side + (dx + r) as usize];
                    img.set_rgb_f32((ix + dx) as u32, (iy + dy) as u32, src);
                }
            }
        }
    }
}

/// Raise the colour saturation of star light only.
///
/// Each star's own colour is measured once over its disc (sky background subtracted) and that
/// colour is strengthened in proportion to each pixel's star light. Working from the star's
/// mean colour instead of per-pixel colour means pixel noise is not amplified into coloured
/// specks, a white star stays white, and the sky around a star keeps its colour.
///
/// Ground is neither changed nor counted as star light.
fn saturate_stars(
    img: &mut LinearImage,
    mask: Option<&SkyMask>,
    stars: &[AstroStar],
    rmax: f32,
    saturation: f32,
    feather_ref_px: f32,
) {
    let alpha = sky_alpha(mask, img.width, img.height);
    let feather = ScaledRadius::from_px_at_ref(feather_ref_px.max(0.0), ScaledRadius::DEFAULT_REF_DIM)
        .px_for(img.width, img.height)
        .max(1.0);
    let (w, h) = (img.width as i32, img.height as i32);
    let shapes = measure_stars(img, stars, rmax);
    let mut order: Vec<(&AstroStar, StarShape)> = stars
        .iter()
        .zip(&shapes)
        .filter(|(s, _)| snr_weight(s.star.snr) > 0.0)
        .filter_map(|(s, shape)| shape.map(|shape| (s, shape)))
        .collect();
    order.sort_unstable_by(|a, b| a.0.star.flux.total_cmp(&b.0.star.flux));
    for (star, shape) in order {
        let core = 2.0 * shape.hwhm + 1.0;
        let outer = core + feather;
        let r = outer.ceil() as i32;
        let (ix, iy) = (shape.cx.round() as i32, shape.cy.round() as i32);
        let in_sky = only_sky(mask, img.width, img.height, (ix, iy), r);
        let alpha = |x: i32, y: i32| if in_sky { 1.0 } else { alpha(x as u32, y as u32) };
        let disc = |f: &mut dyn FnMut(i32, i32, f32)| {
            for dy in -r..=r {
                let y = iy + dy;
                if y < 0 || y >= h {
                    continue;
                }
                for dx in -r..=r {
                    let x = ix + dx;
                    if x < 0 || x >= w {
                        continue;
                    }
                    f(x, y, (x as f32 - shape.cx).hypot(y as f32 - shape.cy));
                }
            }
        };

        // Mean star colour, normalised to unit luminance.
        let mut flux = [0.0f32; 3];
        disc(&mut |x, y, d| {
            if d <= core {
                let rgb = img.get_rgb_f32(x as u32, y as u32);
                let sky = alpha(x, y);
                for c in 0..3 {
                    flux[c] += (rgb[c] - shape.bg[c]) * sky;
                }
            }
        });
        let flux_l = luma(flux);
        if flux_l <= 1e-5 {
            continue;
        }
        let tint = [
            (flux[0] / flux_l).clamp(0.0, 3.0) - 1.0,
            (flux[1] / flux_l).clamp(0.0, 3.0) - 1.0,
            (flux[2] / flux_l).clamp(0.0, 3.0) - 1.0,
        ];
        let gain = (saturation - 1.0) * snr_weight(star.star.snr);

        let mut edits: Vec<(i32, i32, [f32; 3])> = Vec::new();
        disc(&mut |x, y, d| {
            let weight = (1.0 - smoothstep(core, outer, d)) * alpha(x, y);
            if weight <= 0.0 {
                return;
            }
            let rgb = img.get_rgb_f32(x as u32, y as u32);
            // Clipped cores carry no colour; boosting them would only invent some.
            if rgb.iter().all(|&v| v > 0.98) {
                return;
            }
            let star_light = luma([rgb[0] - shape.bg[0], rgb[1] - shape.bg[1], rgb[2] - shape.bg[2]]);
            if star_light <= 0.0 {
                return;
            }
            let k = gain * weight * star_light;
            edits.push((
                x,
                y,
                [
                    (rgb[0] + k * tint[0]).max(0.0),
                    (rgb[1] + k * tint[1]).max(0.0),
                    (rgb[2] + k * tint[2]).max(0.0),
                ],
            ));
        });
        for (x, y, rgb) in edits {
            img.set_rgb_f32(x as u32, y as u32, rgb);
        }
    }
}

/// Three box-blur passes (a close approximation of a Gaussian) on a single plane.
pub(crate) fn box_blur3(plane: &mut [f32], w: usize, h: usize, radius: usize) {
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    let mut tmp = vec![0.0f32; plane.len()];
    let norm = 1.0 / (2 * radius + 1) as f32;
    let r = radius as isize;
    for _ in 0..3 {
        // Horizontal: plane -> tmp
        tmp.par_chunks_mut(w).zip(plane.par_chunks(w)).for_each(|(dst, src)| {
            blur_line(src, dst, radius);
        });
        // Vertical: tmp -> plane with one running-sum row (edges clamped).
        let row = |y: isize| {
            let y = y.clamp(0, h as isize - 1) as usize;
            &tmp[y * w..(y + 1) * w]
        };
        let mut acc = vec![0.0f32; w];
        for y in -r..=r {
            for (a, v) in acc.iter_mut().zip(row(y)) {
                *a += v;
            }
        }
        for y in 0..h as isize {
            let out = &mut plane[y as usize * w..(y as usize + 1) * w];
            let (add, sub) = (row(y + r + 1), row(y - r));
            for x in 0..w {
                out[x] = acc[x] * norm;
                acc[x] += add[x] - sub[x];
            }
        }
    }
}

/// Running-sum box blur of one line with edge clamping.
fn blur_line(src: &[f32], dst: &mut [f32], radius: usize) {
    let n = src.len();
    let r = radius as isize;
    let at = |i: isize| src[i.clamp(0, n as isize - 1) as usize];
    let mut acc: f32 = (-r..=r).map(at).sum();
    let norm = 1.0 / (2 * radius + 1) as f32;
    for i in 0..n as isize {
        dst[i as usize] = acc * norm;
        acc += at(i + r + 1) - at(i - r);
    }
}

/// Chroma-only denoise at half resolution.
///
/// Colour differences are taken in a square-root (perceptual) encoding. The blurred chroma
/// replaces the original only where the two differ by about the noise level; a real colour
/// edge differs by much more and is left alone. Luminance is not touched, and the star mask
/// keeps star colour intact.
fn chroma_denoise(img: &mut LinearImage, protect: &[u8], strength: f32) {
    let (w, h) = (img.width as usize, img.height as usize);
    let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
    const INV: f32 = 1.0 / 65535.0;

    // Half-resolution chroma planes (Cb = B' - Y', Cr = R' - Y').
    let mut cb = vec![0.0f32; hw * hh];
    let mut cr = vec![0.0f32; hw * hh];
    let data = &img.data;
    cb.par_chunks_mut(hw)
        .zip(cr.par_chunks_mut(hw))
        .enumerate()
        .for_each(|(hy, (cb_row, cr_row))| {
            for hx in 0..hw {
                let mut sum = [0.0f32; 3];
                let mut n = 0.0f32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let (x, y) = (hx * 2 + dx, hy * 2 + dy);
                        if x < w && y < h {
                            let i = (y * w + x) * 3;
                            for c in 0..3 {
                                sum[c] += (data[i + c] as f32 * INV).sqrt();
                            }
                            n += 1.0;
                        }
                    }
                }
                let e = [sum[0] / n, sum[1] / n, sum[2] / n];
                let y = luma(e);
                cb_row[hx] = e[2] - y;
                cr_row[hx] = e[0] - y;
            }
        });

    let radius_full = ScaledRadius::from_px_at_ref(3.0 + 9.0 * strength, ScaledRadius::DEFAULT_REF_DIM)
        .px_for(img.width, img.height);
    let radius = ((radius_full / 2.0 / 3.0f32.sqrt()).round() as usize).max(1);

    box_blur3(&mut cb, hw, hh, radius);
    box_blur3(&mut cr, hw, hh, radius);

    // Bilinear upsample of a half-resolution plane.
    let sample = |plane: &[f32], x: usize, y: usize| -> f32 {
        let fx = ((x as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (hw - 1) as f32);
        let fy = ((y as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (hh - 1) as f32);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(hw - 1), (y0 + 1).min(hh - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = plane[y0 * hw + x0] + (plane[y0 * hw + x1] - plane[y0 * hw + x0]) * tx;
        let bot = plane[y1 * hw + x0] + (plane[y1 * hw + x1] - plane[y1 * hw + x0]) * tx;
        top + (bot - top) * ty
    };
    let encode = |px: &[u16]| -> ([f32; 3], f32) {
        let e = [
            (px[0] as f32 * INV).sqrt(),
            (px[1] as f32 * INV).sqrt(),
            (px[2] as f32 * INV).sqrt(),
        ];
        (e, luma(e))
    };

    // Noise level: typical distance between a pixel's chroma and the smoothed chroma.
    let step = ((w * h) / 20_000).max(1);
    let (mut dev_b, mut dev_r) = (Vec::with_capacity(20_001), Vec::with_capacity(20_001));
    for i in (0..w * h).step_by(step) {
        let (x, y) = (i % w, i / w);
        let (e, yv) = encode(&img.data[i * 3..i * 3 + 3]);
        dev_b.push((sample(&cb, x, y) - (e[2] - yv)).abs());
        dev_r.push((sample(&cr, x, y) - (e[0] - yv)).abs());
    }
    let scale = 2.0 + 4.0 * strength;
    let limit_b = (1.4826 * fast_median(&mut dev_b)).max(1e-5) * scale;
    let limit_r = (1.4826 * fast_median(&mut dev_r)).max(1e-5) * scale;
    let mix = strength.sqrt();

    img.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let keep = protect[y * w + x] as f32 / 255.0;
            if keep >= 0.999 {
                continue;
            }
            let px = &mut row[x * 3..x * 3 + 3];
            let (e, yv) = encode(px);
            let amount = mix * (1.0 - keep);
            // Move towards the smoothed chroma, but only by noise-sized steps: a real colour
            // edge is many noise widths away and stays where it is.
            let pull = |current: f32, smooth: f32, limit: f32| {
                let d = smooth - current;
                current + amount * d / (1.0 + (d / limit).powi(4))
            };
            let new_cb = pull(e[2] - yv, sample(&cb, x, y), limit_b);
            let new_cr = pull(e[0] - yv, sample(&cr, x, y), limit_r);
            let er = (yv + new_cr).max(0.0);
            let eb = (yv + new_cb).max(0.0);
            let eg = ((yv - 0.2126 * er - 0.0722 * eb) / 0.7152).max(0.0);
            px[0] = float_to_u16(er * er);
            px[1] = float_to_u16(eg * eg);
            px[2] = float_to_u16(eb * eb);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u32);
    impl Lcg {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            (self.0 >> 8) as f32 / (1u32 << 24) as f32
        }
        fn gauss(&mut self) -> f32 {
            (0..6).map(|_| self.next()).sum::<f32>() - 3.0
        }
    }

    /// Flat sky with a grid of Gaussian stars. `scale` multiplies every length.
    fn star_field(scale: u32, bg: [f32; 3], color: impl Fn(usize) -> [f32; 3], noise: f32) -> LinearImage {
        star_field_sized(scale, 1.6 * scale as f32, bg, color, noise)
    }

    fn star_field_sized(
        scale: u32,
        sigma: f32,
        bg: [f32; 3],
        color: impl Fn(usize) -> [f32; 3],
        noise: f32,
    ) -> LinearImage {
        let (w, h) = (240 * scale, 180 * scale);
        let mut buf = vec![[0.0f32; 3]; (w * h) as usize];
        for px in buf.iter_mut() {
            *px = bg;
        }
        let mut idx = 0usize;
        for gy in 0..5u32 {
            for gx in 0..7u32 {
                let cx = (20 + gx * 33) as f32 * scale as f32 + 0.3;
                let cy = (20 + gy * 33) as f32 * scale as f32 - 0.2;
                let col = color(idx);
                let amp = 0.25 + 0.05 * (idx % 5) as f32;
                let r = (5.0 * sigma).ceil() as i32;
                for dy in -r..=r {
                    for dx in -r..=r {
                        let (x, y) = (cx.round() as i32 + dx, cy.round() as i32 + dy);
                        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                            continue;
                        }
                        let d2 = (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2);
                        let g = amp * (-d2 / (2.0 * sigma * sigma)).exp();
                        let p = &mut buf[(y as u32 * w + x as u32) as usize];
                        for c in 0..3 {
                            p[c] += g * col[c];
                        }
                    }
                }
                idx += 1;
            }
        }
        let mut rng = Lcg(77);
        let mut img = LinearImage::new_zeroed(w, h);
        for (i, p) in buf.iter().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            img.set_rgb_f32(
                x,
                y,
                [
                    p[0] + noise * rng.gauss(),
                    p[1] + noise * rng.gauss(),
                    p[2] + noise * rng.gauss(),
                ],
            );
        }
        img
    }

    /// Full width at half maximum of the star nearest `(cx, cy)` along the x axis.
    fn fwhm_x(img: &LinearImage, cx: u32, cy: u32, bg: f32) -> (f32, f32) {
        let peak = img.get_rgb_f32(cx, cy)[1];
        let half = bg + 0.5 * (peak - bg);
        let edge = |dir: i32| -> f32 {
            let mut x = cx as i32;
            loop {
                let next = img.get_rgb_f32((x + dir) as u32, cy)[1];
                if next < half {
                    let cur = img.get_rgb_f32(x as u32, cy)[1];
                    return (x - cx as i32).abs() as f32 + (cur - half) / (cur - next);
                }
                x += dir;
            }
        };
        (edge(-1) + edge(1), peak)
    }

    fn only(f: impl FnOnce(&mut AstroConfig)) -> AstroConfig {
        let mut cfg = AstroConfig::default();
        f(&mut cfg);
        cfg
    }

    #[test]
    fn defaults_are_inactive_and_leave_the_image_untouched() {
        let cfg = AstroConfig::default();
        assert!(!cfg.is_active());
        let src = star_field(1, [0.05; 3], |_| [1.0; 3], 0.002);
        let mut img = src.clone();
        apply_astro(&mut img, None, &cfg, &mut AstroState::default());
        assert!(img.data == src.data);
    }

    #[test]
    fn star_reduction_narrows_stars_keeps_cores_and_leaves_no_dark_ring() {
        let bg = 0.05f32;
        let src = star_field(1, [bg; 3], |_| [1.0; 3], 0.0);
        let mut img = src.clone();
        let cfg = only(|c| {
            c.star_reduction_enabled = true;
            c.star_reduction_strength = 1.0;
        });
        apply_astro(&mut img, None, &cfg, &mut AstroState::default());

        let (cx, cy) = (20 + 3 * 33, 20 + 2 * 33);
        let (before, peak_before) = fwhm_x(&src, cx, cy, bg);
        let (after, peak_after) = fwhm_x(&img, cx, cy, bg);
        assert!(after < before * 0.85, "FWHM {before} -> {after}");
        assert!(peak_after > peak_before * 0.97, "core {peak_before} -> {peak_after}");

        // No pixel anywhere may fall below the sky background (no undershoot ring).
        let floor = float_to_u16(bg) - 2;
        assert!(img.data.iter().all(|&v| v >= floor), "undershoot below the sky level");
        // And nothing got brighter than it was.
        assert!(img.data.iter().zip(&src.data).all(|(a, b)| *a <= *b + 2));
    }

    #[test]
    fn star_reduction_is_proportional_to_image_size() {
        let cfg = only(|c| {
            c.star_reduction_enabled = true;
            c.star_reduction_strength = 0.8;
        });
        // 1200 px wide is searched directly, 2400 px wide through the downsampled copy.
        let ratio = |scale: u32| {
            let src = star_field_sized(scale, 0.48 * scale as f32, [0.05; 3], |_| [1.0; 3], 0.0);
            let mut img = src.clone();
            apply_astro(&mut img, None, &cfg, &mut AstroState::default());
            let (cx, cy) = ((20 + 3 * 33) * scale, (20 + 2 * 33) * scale);
            fwhm_x(&img, cx, cy, 0.05).0 / fwhm_x(&src, cx, cy, 0.05).0
        };
        let (small, large) = (ratio(5), ratio(10));
        assert!(small < 0.9 && (small - large).abs() < 0.06, "1200 px {small} vs 2400 px {large}");
    }

    #[test]
    fn star_saturation_boosts_star_colour_without_touching_the_sky() {
        let bg = [0.06, 0.05, 0.04];
        let src = star_field(1, bg, |_| [1.0, 0.8, 0.6], 0.0);
        let mut img = src.clone();
        let cfg = only(|c| {
            c.star_saturation_enabled = true;
            c.star_saturation = 2.0;
        });
        apply_astro(&mut img, None, &cfg, &mut AstroState::default());

        let (cx, cy) = (20 + 3 * 33, 20 + 2 * 33);
        let ratio = |im: &LinearImage| {
            let p = im.get_rgb_f32(cx + 1, cy);
            (p[0] - bg[0]) / (p[2] - bg[2])
        };
        assert!(ratio(&img) > ratio(&src) * 1.3, "{} -> {}", ratio(&src), ratio(&img));
        // Star luminance is preserved.
        let (a, b) = (luma(src.get_rgb_f32(cx + 1, cy)), luma(img.get_rgb_f32(cx + 1, cy)));
        assert!((a - b).abs() < 0.003, "luma {a} -> {b}");
        // Sky between stars is bit-identical.
        for (x, y) in [(36u32, 36u32), (3, 3), (120, 37), (200, 170)] {
            assert_eq!(img.get_rgb_f32(x, y), src.get_rgb_f32(x, y), "sky pixel ({x},{y}) changed");
        }
    }

    #[test]
    fn star_saturation_does_not_turn_noise_into_coloured_specks() {
        // White stars on a noisy sky: there is no star colour to boost, so nothing may change
        // by more than a trace, however hard the control is pushed.
        let src = star_field(1, [0.05; 3], |_| [1.0; 3], 0.004);
        let mut img = src.clone();
        let cfg = only(|c| {
            c.star_saturation_enabled = true;
            c.star_saturation = 3.0;
        });
        apply_astro(&mut img, None, &cfg, &mut AstroState::default());
        let chroma = |im: &LinearImage| -> f64 {
            let mut acc = 0.0f64;
            for px in im.data.chunks(3) {
                let p = [px[0] as f32 / 65535.0, px[1] as f32 / 65535.0, px[2] as f32 / 65535.0];
                acc += ((p[0] - luma(p)).powi(2) + (p[2] - luma(p)).powi(2)) as f64;
            }
            (acc / im.pixel_count() as f64).sqrt()
        };
        assert!(chroma(&img) < chroma(&src) * 1.1, "{} -> {}", chroma(&src), chroma(&img));
    }

    #[test]
    fn stars_next_to_the_ground_do_not_colour_the_sky_around_them() {
        // Bright sky over a dark orange ridge. The ring that measures the sky background of
        // these stars lies mostly on the ground.
        let (w, h) = (240u32, 180u32);
        let sky = [0.10f32, 0.10, 0.11];
        let ground = [0.02f32, 0.012, 0.005];
        type Ground = fn(i32, i32) -> bool;
        let flat: Ground = |_, y| y >= 95;
        let notch: Ground = |x, y| y >= 95 || (y >= 84 && (x - 120).abs() > 6);
        for (name, is_ground) in [("flat", flat), ("notch", notch)] {
            for amp in [0.02f32, 0.06, 0.3] {
                for star_y in [88.0f32, 91.0] {
                    let mut rng = Lcg(9);
                    let mut img = LinearImage::new_zeroed(w, h);
                    for y in 0..h {
                        for x in 0..w {
                            let on_ground = is_ground(x as i32, y as i32);
                            let base = if on_ground { ground } else { sky };
                            let d2 = (x as f32 - 120.0).powi(2) + (y as f32 - star_y).powi(2);
                            let light = if on_ground { 0.0 } else { amp * (-d2 / (2.0 * 1.3 * 1.3)).exp() };
                            img.set_rgb_f32(x, y, base.map(|v| v + light + 0.001 * rng.gauss()));
                        }
                    }
                    let src = img.clone();
                    let star = AstroStar {
                        star: Star { x: 120.0, y: star_y, flux: 1.0, peak: amp, snr: 50.0 },
                        search: 0,
                    };
                    saturate_stars(&mut img, None, &[star], max_star_radius(w, h), 3.0, 3.0);
                    let mut worst = 0.0f32;
                    for y in 0..h {
                        for x in 0..w {
                            if (x as f32 - 120.0).hypot(y as f32 - star_y) < 5.0 {
                                continue;
                            }
                            let (a, b) = (src.get_rgb_f32(x, y), img.get_rgb_f32(x, y));
                            worst = (0..3).fold(worst, |m, c| m.max((a[c] - b[c]).abs()));
                        }
                    }
                    assert!(worst < 0.003, "{name}, amp {amp}, y {star_y}: sky changed by {worst}");
                }
            }
        }
    }

    #[test]
    fn faint_stars_fade_in_instead_of_switching_on() {
        assert_eq!(snr_weight(5.0), 0.0);
        assert_eq!(snr_weight(6.0), 0.0);
        assert!(snr_weight(7.0) > 0.0 && snr_weight(7.0) < 0.1);
        assert!((snr_weight(9.0) - 0.5).abs() < 1e-6);
        assert_eq!(snr_weight(12.0), 1.0);

        // The same field under two different noise realisations: a star near the detection
        // limit must end up nearly the same in both (no on/off twinkle between frames).
        let field = |seed_shift: u16| {
            let mut img = star_field(1, [0.05; 3], |_| [1.0, 0.8, 0.6], 0.0);
            // Dim every star to a few sigma above the noise that is added next.
            let mut state = 0x1234_5678u32 ^ ((seed_shift as u32) << 8);
            for px in img.data.chunks_mut(3) {
                for c in px.iter_mut() {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let noise = ((state >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.02;
                    let v = 0.05 + (*c as f32 / 65535.0 - 0.05) * 0.12 + noise;
                    *c = float_to_u16(v);
                }
            }
            img
        };
        let cfg = only(|c| {
            c.star_reduction_enabled = true;
            c.star_reduction_strength = 1.0;
            c.star_saturation_enabled = true;
            c.star_saturation = 2.5;
        });
        let change = |seed: u16| -> f64 {
            let src = field(seed);
            let mut img = src.clone();
            apply_astro(&mut img, None, &cfg, &mut AstroState::default());
            let mut acc = 0.0f64;
            for (a, b) in img.data.iter().zip(&src.data) {
                acc += ((*a as f64 - *b as f64) / 65535.0).abs();
            }
            acc / src.data.len() as f64
        };
        let (c1, c2) = (change(1), change(2));
        // Mean change per sample stays far below the noise amplitude (0.02 peak to peak).
        assert!(c1 < 0.0005 && c2 < 0.0005, "faint-star edits too strong: {c1} / {c2}");
    }

    #[test]
    fn a_star_recentred_onto_the_border_does_not_break_colour_calibration() {
        // A star listed a few pixels inside the frame whose light actually peaks right at the
        // edge: re-centring moves it to within two pixels of the border on every side in turn.
        let (w, h) = (200u32, 160u32);
        for (lx, ly, tx, ty) in [
            (194.0, 80.0, 198.6, 80.0),
            (5.0, 80.0, 0.4, 80.0),
            (100.0, 154.0, 100.0, 158.6),
            (100.0, 5.0, 100.0, 0.4),
        ] {
            let mut img = LinearImage::new_zeroed(w, h);
            for y in 0..h {
                for x in 0..w {
                    let d2 = (x as f32 - tx).powi(2) + (y as f32 - ty).powi(2);
                    let v = 0.05 + 0.5 * (-d2 / (2.0 * 1.2 * 1.2)).exp();
                    img.set_rgb_f32(x, y, [v, v * 0.9, v * 0.8]);
                }
            }
            let star = AstroStar {
                star: Star { x: lx, y: ly, flux: 1.0, peak: 0.5, snr: 50.0 },
                search: 2,
            };
            let rmax = max_star_radius(w, h);
            let shapes = measure_stars(&img, &[star], rmax);
            // Must not panic, whatever it decides about the star.
            let _ = estimate_star_white_balance(&measure_star_colors(&img, &[star], &shapes, 2));
            let mut out = img.clone();
            let _ = build_star_mask(&out, &shapes, 3.0);
            reduce_stars(&mut out, None, &[star], &shapes, rmax, 1.0);
            saturate_stars(&mut out, None, &[star], rmax, 2.0, 3.0);
        }
    }

    #[test]
    fn colour_calibration_leaves_clipped_highlights_white() {
        let bg = [0.05f32; 3];
        let mut img = LinearImage::new_zeroed(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let d = ((x as f32 - 32.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
                let v = bg[0] + 1.2 * (-d * d / (2.0 * 1.4 * 1.4)).exp();
                img.set_rgb_f32(x, y, [v.min(1.0), v.min(1.0), v.min(1.0)]);
            }
        }
        let src = img.clone();
        let star = AstroStar {
            star: Star { x: 32.0, y: 32.0, flux: 5.0, peak: 1.0, snr: 50.0 },
            search: 0,
        };
        let shapes = vec![Some(StarShape { cx: 32.0, cy: 32.0, bg, hwhm: 1.6 })];
        apply_star_color_gain(&mut img, None, &[star], &shapes, 3.0, [0.7, 1.0, 1.4]);

        // Clipped core stays neutral white.
        assert_eq!(img.get_rgb_f32(32, 32), [1.0, 1.0, 1.0]);
        // Unsaturated wing pixel is calibrated on its excess above bg.
        let before_wing = src.get_rgb_f32(34, 32);
        let after_wing = img.get_rgb_f32(34, 32);
        assert!(after_wing[0] < before_wing[0] - 0.02, "wing R {before_wing:?} -> {after_wing:?}");
        assert!(after_wing[2] > before_wing[2] + 0.02, "wing B {before_wing:?} -> {after_wing:?}");
        // Sky outside the star disc is untouched.
        assert_eq!(img.get_rgb_f32(3, 3), src.get_rgb_f32(3, 3));
    }

    #[test]
    fn colour_calibration_removes_a_cast_and_is_smoothed_over_time() {
        let cast = [1.35f32, 1.0, 0.7];
        let bg = [0.05 * cast[0], 0.05, 0.05 * cast[2]];
        let tinted = |shift: f32| {
            star_field(
                1,
                bg,
                |i| {
                    // Star colours scattered around white, then tinted by the cast.
                    let t = (i % 7) as f32 / 6.0 - 0.5;
                    [(1.0 + 0.3 * t) * (cast[0] + shift), 1.0, (1.0 - 0.3 * t) * cast[2]]
                },
                0.001,
            )
        };
        let cfg = only(|c| c.color_calibration_enabled = true);
        let mut state = AstroState::default();
        let src = tinted(0.0);
        let mut img = src.clone();
        apply_astro(&mut img, None, &cfg, &mut state);
        let gain = state.color_gain().expect("enough stars for an estimate");
        let neutral = [gain[0] * cast[0], gain[1], gain[2] * cast[2]];
        assert!((neutral[0] / neutral[1] - 1.0).abs() < 0.05, "R/G {neutral:?}");
        assert!((neutral[2] / neutral[1] - 1.0).abs() < 0.05, "B/G {neutral:?}");
        assert!((luma(gain) - 1.0).abs() < 1e-3, "luminance-neutral gains");

        // Sky between stars is bit-identical, while the star disc itself is neutralised.
        for (x, y) in [(3u32, 3u32), (36, 36), (120, 37), (200, 170)] {
            assert_eq!(img.get_rgb_f32(x, y), src.get_rgb_f32(x, y), "sky ({x},{y}) changed");
        }
        // Star index 17 (gx=3, gy=2 -> 3+14=17; t = (17%7)/6 - 0.5 = 0) has neutral base colour.
        let (cx, cy) = (20 + 3 * 33, 20 + 2 * 33);
        let p = img.get_rgb_f32(cx, cy);
        let ex = [p[0] - bg[0], p[1] - bg[1], p[2] - bg[2]];
        assert!((ex[0] / ex[1] - 1.0).abs() < 0.08, "star R/G excess {ex:?}");
        assert!((ex[2] / ex[1] - 1.0).abs() < 0.08, "star B/G excess {ex:?}");

        // A different estimate on the next frame only moves the gains part of the way.
        let mut next = tinted(0.4);
        apply_astro(&mut next, None, &cfg, &mut state);
        let moved = state.color_gain().unwrap();
        let step = (moved[0] - gain[0]).abs();
        assert!(step > 1e-3 && step < 0.08, "smoothed step {step}");

        // Too few stars: gains drift back towards neutral instead of jumping.
        let mut empty = LinearImage::new_zeroed(240, 180);
        apply_astro(&mut empty, None, &cfg, &mut state);
        let relaxed = state.color_gain().unwrap();
        assert!((relaxed[0] - 1.0).abs() < (moved[0] - 1.0).abs());
    }

    #[test]
    fn colour_calibration_leaves_sky_and_ground_untouched() {
        let cast = [1.4f32, 1.0, 0.7];
        let bg = [0.06 * cast[0], 0.06, 0.06 * cast[2]];
        let src = star_field(1, bg, |_| [cast[0], 1.0, cast[2]], 0.0);
        let mut mask = SkyMask::full_sky(240, 180);
        for y in 90..180 {
            for x in 0..240 {
                mask.alpha[y * 240 + x] = 0.0;
            }
        }
        let cfg = only(|c| c.color_calibration_enabled = true);
        let mut img = src.clone();
        apply_astro(&mut img, Some(&mask), &cfg, &mut AstroState::default());

        // Sky between stars is unchanged, sky star is calibrated, and all ground rows are bit-identical.
        assert_eq!(img.get_rgb_f32(36, 36), src.get_rgb_f32(36, 36));
        let (cx, cy) = (20 + 3 * 33, 20 + 33);
        let p = img.get_rgb_f32(cx, cy);
        let ex = [p[0] - bg[0], p[1] - bg[1], p[2] - bg[2]];
        assert!((ex[0] / ex[1] - 1.0).abs() < 0.06 && (ex[2] / ex[1] - 1.0).abs() < 0.06, "{ex:?}");
        for y in 105..180 {
            let s = y * 240 * 3;
            assert_eq!(img.data[s..s + 240 * 3], src.data[s..s + 240 * 3], "ground row {y} changed");
        }
    }

    #[test]
    fn colour_calibration_does_not_double_apply_on_overlapping_stars() {
        let bg = [0.05f32; 3];
        let mut img = LinearImage::new_zeroed(80, 64);
        for y in 0..64 {
            for x in 0..80 {
                let d1 = ((x as f32 - 38.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
                let d2 = ((x as f32 - 41.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
                let v = 0.20 * ((-d1 * d1 / 4.0).exp() + (-d2 * d2 / 4.0).exp());
                img.set_rgb_f32(x, y, [bg[0] + v, bg[1] + v, bg[2] + v]);
            }
        }
        let src = img.clone();
        let stars = [
            AstroStar { star: Star { x: 38.0, y: 32.0, flux: 1.0, peak: 0.4, snr: 40.0 }, search: 0 },
            AstroStar { star: Star { x: 41.0, y: 32.0, flux: 1.0, peak: 0.4, snr: 40.0 }, search: 0 },
        ];
        let shapes = [
            Some(StarShape { cx: 38.0, cy: 32.0, bg, hwhm: 1.5 }),
            Some(StarShape { cx: 41.0, cy: 32.0, bg, hwhm: 1.5 }),
        ];
        let gain = [0.75, 1.0, 1.35];
        apply_star_color_gain(&mut img, None, &stars, &shapes, 3.0, gain);

        // Overlap pixel at (39, 32) is within the core of both stars (weight 1.0): must receive gain once, not gain^2.
        let b = src.get_rgb_f32(39, 32);
        let a = img.get_rgb_f32(39, 32);
        let expected_r = bg[0] + (b[0] - bg[0]) * gain[0];
        let expected_b = bg[2] + (b[2] - bg[2]) * gain[2];
        assert!((a[0] - expected_r).abs() < 0.004, "overlap R {} vs expected {}", a[0], expected_r);
        assert!((a[2] - expected_b).abs() < 0.004, "overlap B {} vs expected {}", a[2], expected_b);
    }

    #[test]
    fn chroma_denoise_cuts_colour_noise_keeps_luma_and_star_colour() {
        // Grey sky with strong chroma noise, plus coloured stars.
        let mut src = star_field(1, [0.10; 3], |_| [1.0, 0.7, 0.4], 0.0);
        let mut rng = Lcg(5);
        for px in src.data.chunks_mut(3) {
            let n = 0.012 * rng.gauss();
            let m = 0.012 * rng.gauss();
            // Opposite-signed R/B offsets: colour noise with little luminance noise.
            px[0] = float_to_u16(px[0] as f32 / 65535.0 + n);
            px[2] = float_to_u16(px[2] as f32 / 65535.0 + m);
        }
        let mut img = src.clone();
        let cfg = only(|c| {
            c.chroma_denoise_enabled = true;
            c.chroma_denoise_strength = 1.0;
        });
        apply_astro(&mut img, None, &cfg, &mut AstroState::default());

        // Statistics over a starless patch between stars.
        let stats = |im: &LinearImage| {
            let (mut chroma, mut lum) = (Vec::new(), Vec::new());
            for y in 28..44u32 {
                for x in 28..44u32 {
                    let p = im.get_rgb_f32(x, y);
                    let e = [p[0].sqrt(), p[1].sqrt(), p[2].sqrt()];
                    chroma.push((e[0] - luma(e)) as f64);
                    lum.push(luma(e) as f64);
                }
            }
            let sd = |v: &[f64]| {
                let m = v.iter().sum::<f64>() / v.len() as f64;
                (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
            };
            (sd(&chroma), lum.iter().sum::<f64>() / lum.len() as f64)
        };
        let (c0, l0) = stats(&src);
        let (c1, l1) = stats(&img);
        assert!(c1 < c0 * 0.5, "chroma noise {c0} -> {c1}");
        assert!((l1 - l0).abs() < 0.002, "mean luma {l0} -> {l1}");

        // Star colour survives.
        let (cx, cy) = (20 + 3 * 33, 20 + 2 * 33);
        let ratio = |im: &LinearImage| {
            let p = im.get_rgb_f32(cx, cy);
            (p[0] - 0.10) / (p[2] - 0.10)
        };
        assert!(ratio(&img) > ratio(&src) * 0.9, "star colour {} -> {}", ratio(&src), ratio(&img));
    }

    #[test]
    fn sky_mask_keeps_star_tools_off_the_ground() {
        let src = star_field(1, [0.05; 3], |_| [1.0, 0.8, 0.6], 0.0);
        let mut mask = SkyMask::full_sky(240, 180);
        for y in 90..180 {
            for x in 0..240 {
                mask.alpha[y * 240 + x] = 0.0;
            }
        }
        let cfg = only(|c| {
            c.star_reduction_enabled = true;
            c.star_reduction_strength = 1.0;
            c.star_saturation_enabled = true;
            c.star_saturation = 2.0;
        });
        let mut img = src.clone();
        apply_astro(&mut img, Some(&mask), &cfg, &mut AstroState::default());
        let row = |im: &LinearImage, y: usize| im.data[y * 240 * 3..(y + 1) * 240 * 3].to_vec();
        assert!(row(&img, 20) != row(&src, 20), "sky stars are processed");
        assert!(row(&img, 86) != row(&src, 86), "stars just above the ground are processed");
        for y in 90..180 {
            assert!(row(&img, y) == row(&src, y), "ground row {y} changed");
        }
    }

    #[test]
    fn star_reduction_does_not_pull_dark_ground_into_the_sky() {
        let mut src = star_field(1, [0.05; 3], |_| [1.0, 0.8, 0.6], 0.0);
        // Row 90 on is black ground; the stars at row 86 reach into it.
        src.data[90 * 240 * 3..].fill(0);
        let mut mask = SkyMask::full_sky(240, 180);
        mask.alpha[90 * 240..].fill(0.0);
        let cfg = only(|c| {
            c.star_reduction_enabled = true;
            c.star_reduction_strength = 1.0;
        });
        let mut img = src.clone();
        apply_astro(&mut img, Some(&mask), &cfg, &mut AstroState::default());
        let sky = float_to_u16(0.05);
        for y in 80..90 {
            for x in 0..240 {
                let i = (y * 240 + x) * 3;
                assert!(img.data[i] + 1 >= sky, "sky at {x},{y} fell to {} of {sky}", img.data[i]);
            }
        }
    }

    #[test]
    fn a_small_mask_does_not_turn_the_border_of_the_picture_into_ground() {
        let mask = SkyMask::full_sky(24, 18);
        let alpha = sky_alpha(Some(&mask), 240, 180);
        for (x, y) in [(0, 0), (239, 0), (0, 179), (239, 179), (120, 90)] {
            assert_eq!(alpha(x, y), 1.0, "{x},{y}");
        }
    }

    #[test]
    fn only_sky_means_that_no_pixel_around_has_ground() {
        for (mw, mh) in [(240u32, 180u32), (24, 18), (97, 61), (500, 400)] {
            let mut mask = SkyMask::full_sky(mw, mh);
            // Ground from half height on, with a soft row above it, and a hole in the sky.
            let half = (mh / 2 * mw) as usize;
            mask.alpha[half..].fill(0.0);
            mask.alpha[half - mw as usize..half].fill(0.9999);
            mask.alpha[(mh / 6 * mw + mw / 4) as usize] = 0.5;
            let alpha = sky_alpha(Some(&mask), 240, 180);
            let (mut clear, mut mixed) = (0, 0);
            for y in (-3..183).step_by(3) {
                for x in (-3..243).step_by(3) {
                    let r = 4;
                    let all = (y - r..=y + r).all(|v| {
                        (x - r..=x + r).all(|u| {
                            !(0..240).contains(&u) || !(0..180).contains(&v) || alpha(u as u32, v as u32) == 1.0
                        })
                    });
                    let found = only_sky(Some(&mask), 240, 180, (x, y), r);
                    assert!(all || !found, "{mw}x{mh}: ground near {x},{y} was missed");
                    if found { clear += 1 } else { mixed += 1 }
                }
            }
            assert!(clear > 500 && mixed > 500, "{mw}x{mh}: {clear} clear, {mixed} mixed");
        }
        assert!(only_sky(None, 240, 180, (5, 5), 4));
    }

    #[test]
    fn cache_key_tracks_every_setting() {
        let base = AstroConfig::default();
        let keys = [
            only(|c| c.star_saturation_enabled = true),
            only(|c| c.star_saturation = 2.0),
            only(|c| c.star_mask_feather = 5.0),
            only(|c| c.star_reduction_enabled = true),
            only(|c| c.star_reduction_strength = 0.9),
            only(|c| c.color_calibration_enabled = true),
            only(|c| c.chroma_denoise_enabled = true),
            only(|c| c.chroma_denoise_strength = 0.9),
        ]
        .map(|c| c.cache_key());
        for k in keys {
            assert_ne!(k, base.cache_key());
        }
    }
}
