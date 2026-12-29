//! Standalone develop stage: white balance, tone, RGB curves, local contrast and colour.
//!
//! Dehaze ([`crate::dehaze`]) and then stretch ([`crate::stretch`]) run first, as steps of their
//! own on the whole picture.
//!
//! The stage runs in place on the (stacked, linear) output frame, after the astro stage and
//! before orientation. Work is split in two so interactive edits stay fast:
//!
//! * every per-channel point operation (white balance, exposure, whites / blacks, shadows /
//!   highlights, contrast, tone curves) is folded into one 65536-entry lookup table per
//!   channel, so applying them costs one table read per sample however many are in use;
//! * the local tools (texture, clarity, deblur) read blurred copies of the *input* luminance
//!   ([`DetailBase`]). Those depend only on the image, never on a slider position, so a
//!   preview can build them once and reuse them while a control is dragged.
//!
//! With `enabled == false`, or with every control at its default, the image is not touched.

use crate::astro::box_blur3;
use crate::cache::ScaledRadius;
use crate::dehaze::apply_dehaze;
use crate::stretch::apply_stretch;
use crate::image_buf::{linear_to_srgb, srgb_to_linear, LinearImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};

/// Control points of one tone curve, in display-referred (sRGB-encoded) 0..1 coordinates.
/// Always at least two points, sorted by `x`; the default is the identity diagonal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CurvePoints(pub Vec<[f32; 2]>);

impl Default for CurvePoints {
    fn default() -> Self {
        Self(vec![[0.0, 0.0], [1.0, 1.0]])
    }
}

impl CurvePoints {
    /// Sorted, clamped, de-duplicated copy that is safe to evaluate.
    pub fn sanitized(&self) -> Self {
        let mut pts: Vec<[f32; 2]> = self
            .0
            .iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .map(|p| [p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)])
            .collect();
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        pts.dedup_by(|b, a| (b[0] - a[0]).abs() < 1e-4);
        if pts.len() < 2 {
            return Self::default();
        }
        Self(pts)
    }

    pub fn is_identity(&self) -> bool {
        self.0.iter().all(|p| (p[0] - p[1]).abs() < 1e-5)
    }

    /// Evaluate the curve at `n` evenly spaced positions over 0..1.
    ///
    /// Monotone cubic Hermite (Fritsch-Carlson): passes through every point and never
    /// overshoots between two of them. Outside the first / last point the curve is flat.
    pub fn sample(&self, n: usize) -> Vec<f32> {
        let pts = self.sanitized().0;
        let xs: Vec<f32> = pts.iter().map(|p| p[0]).collect();
        let ys: Vec<f32> = pts.iter().map(|p| p[1]).collect();
        let tangents = monotone_tangents(&xs, &ys);
        let mut seg = 0usize;
        (0..n)
            .map(|i| {
                let x = if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 };
                while seg + 2 < xs.len() && x > xs[seg + 1] {
                    seg += 1;
                }
                hermite(&xs, &ys, &tangents, seg, x).clamp(0.0, 1.0)
            })
            .collect()
    }

    /// Value of the curve at one position.
    pub fn eval(&self, x: f32) -> f32 {
        let pts = self.sanitized().0;
        let xs: Vec<f32> = pts.iter().map(|p| p[0]).collect();
        let ys: Vec<f32> = pts.iter().map(|p| p[1]).collect();
        let tangents = monotone_tangents(&xs, &ys);
        let seg = xs
            .windows(2)
            .position(|w| x <= w[1])
            .unwrap_or(xs.len().saturating_sub(2));
        hermite(&xs, &ys, &tangents, seg, x).clamp(0.0, 1.0)
    }
}

/// Fritsch-Carlson tangents for a monotone (overshoot-free) cubic Hermite spline.
pub(crate) fn monotone_tangents(xs: &[f32], ys: &[f32]) -> Vec<f32> {
    let n = xs.len();
    if n < 2 {
        return vec![0.0; n];
    }
    let slopes: Vec<f32> = (0..n - 1)
        .map(|i| (ys[i + 1] - ys[i]) / (xs[i + 1] - xs[i]).max(1e-9))
        .collect();
    let mut m = vec![0.0f32; n];
    m[0] = slopes[0];
    m[n - 1] = slopes[n - 2];
    for i in 1..n - 1 {
        m[i] = if slopes[i - 1] * slopes[i] <= 0.0 {
            0.0
        } else {
            (slopes[i - 1] + slopes[i]) / 2.0
        };
    }
    for i in 0..n - 1 {
        if slopes[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
            continue;
        }
        let (a, b) = (m[i] / slopes[i], m[i + 1] / slopes[i]);
        let s = a * a + b * b;
        if s > 9.0 {
            let t = 3.0 / s.sqrt();
            m[i] = t * a * slopes[i];
            m[i + 1] = t * b * slopes[i];
        }
    }
    m
}

/// Cubic Hermite value on segment `seg`, flat outside the first / last knot.
pub(crate) fn hermite(xs: &[f32], ys: &[f32], m: &[f32], seg: usize, x: f32) -> f32 {
    let n = xs.len();
    if n == 0 {
        return x;
    }
    if n == 1 || x <= xs[0] {
        return ys[0];
    }
    if x >= xs[n - 1] {
        return ys[n - 1];
    }
    let seg = seg.min(n - 2);
    let h = (xs[seg + 1] - xs[seg]).max(1e-9);
    let t = ((x - xs[seg]) / h).clamp(0.0, 1.0);
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * ys[seg]
        + (t3 - 2.0 * t2 + t) * h * m[seg]
        + (-2.0 * t3 + 3.0 * t2) * ys[seg + 1]
        + (t3 - t2) * h * m[seg + 1]
}

/// Master (RGB) curve plus one curve per channel. The master curve is applied first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToneCurves {
    pub rgb: CurvePoints,
    pub red: CurvePoints,
    pub green: CurvePoints,
    pub blue: CurvePoints,
}

impl ToneCurves {
    pub fn is_identity(&self) -> bool {
        self.rgb.is_identity()
            && self.red.is_identity()
            && self.green.is_identity()
            && self.blue.is_identity()
    }
}

/// Settings of the develop stage. Sliders are `-100..=100` with `0` neutral unless noted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevelopConfig {
    /// Master switch: when off the stage does nothing, whatever the other values are.
    pub enabled: bool,
    /// White balance shift relative to the decoded image: positive is warmer.
    pub temperature: f32,
    /// Green / magenta shift: positive is more magenta.
    pub tint: f32,
    /// Opens the faint sky with one fixed curve (`0..=100`).
    pub stretch: f32,
    /// Share of `sky_level` that becomes black (`0..=80`, percent).
    pub sky_black: f32,
    /// Linear brightness of the darkest sky, as Auto measured it; `0` when it was not measured.
    /// A plain number: rendering never measures the sky.
    pub sky_level: f32,
    /// Exposure in stops (`-5..=5`).
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    /// Fine local contrast; the radius follows the image size.
    pub texture: f32,
    /// Broad mid-tone local contrast; the radius follows the image size.
    pub clarity: f32,
    /// Removes the veil of haze and light pollution (`0..=100`).
    pub dehaze: f32,
    /// Light edge-preserving sharpening (`0..=100`).
    pub deblur: f32,
    pub vibrance: f32,
    pub saturation: f32,
    pub curves: ToneCurves,
}

impl Default for DevelopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            temperature: 0.0,
            tint: 0.0,
            stretch: 0.0,
            sky_black: 0.0,
            sky_level: 0.0,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            texture: 0.0,
            clarity: 0.0,
            dehaze: 0.0,
            deblur: 0.0,
            vibrance: 0.0,
            saturation: 0.0,
            curves: ToneCurves::default(),
        }
    }
}

const EPS: f32 = 1e-3;

impl DevelopConfig {
    /// Everything back to neutral, keeping only the master switch.
    pub fn reset(&mut self) {
        *self = Self {
            enabled: self.enabled,
            ..Self::default()
        };
    }

    pub(crate) fn has_point_ops(&self) -> bool {
        [
            self.temperature,
            self.tint,
            self.exposure,
            self.contrast,
            self.highlights,
            self.shadows,
            self.whites,
            self.blacks,
        ]
        .iter()
        .any(|v| v.abs() > EPS)
            || !self.curves.is_identity()
    }

    pub(crate) fn has_colour_ops(&self) -> bool {
        self.vibrance.abs() > EPS || self.saturation.abs() > EPS
    }

    /// True when a local tool (texture, clarity, deblur) is in use.
    pub fn needs_detail(&self) -> bool {
        self.enabled && (self.texture.abs() > EPS || self.clarity.abs() > EPS || self.deblur > EPS)
    }

    /// True when Stretch changes the picture.
    pub fn needs_stretch(&self) -> bool {
        self.enabled && (self.stretch > EPS || self.stretch_black() > 0.0)
    }

    /// True when dehaze or stretch is in use, see [`apply_whole_picture_steps`].
    pub fn needs_whole_picture_steps(&self) -> bool {
        (self.enabled && self.dehaze > EPS) || self.needs_stretch()
    }

    /// The same settings without dehaze and stretch, for the steps after them.
    pub fn without_whole_picture_steps(&self) -> Self {
        Self {
            dehaze: 0.0,
            stretch: 0.0,
            sky_black: 0.0,
            ..self.clone()
        }
    }

    /// Everything [`apply_whole_picture_steps`] depends on, for preview caches.
    pub fn whole_picture_key(&self) -> [u32; 4] {
        [self.dehaze, self.stretch, self.sky_black, self.sky_level].map(f32::to_bits)
    }

    /// True when the stage would change the image.
    pub fn is_active(&self) -> bool {
        self.enabled && (self.has_point_ops() || self.has_colour_ops() || self.needs_detail() || self.needs_whole_picture_steps())
    }

    /// Stable hash of every setting, for preview caches.
    pub fn cache_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.enabled.hash(&mut h);
        for v in [
            self.temperature,
            self.tint,
            self.stretch,
            self.sky_black,
            self.sky_level,
            self.exposure,
            self.contrast,
            self.highlights,
            self.shadows,
            self.whites,
            self.blacks,
            self.texture,
            self.clarity,
            self.dehaze,
            self.deblur,
            self.vibrance,
            self.saturation,
        ] {
            v.to_bits().hash(&mut h);
        }
        for curve in [&self.curves.rgb, &self.curves.red, &self.curves.green, &self.curves.blue] {
            curve.0.len().hash(&mut h);
            for p in &curve.0 {
                p[0].to_bits().hash(&mut h);
                p[1].to_bits().hash(&mut h);
            }
        }
        h.finish()
    }

    /// Per-channel white balance gains, normalised so that luminance is unchanged.
    pub fn white_balance_gains(&self) -> [f32; 3] {
        let t = (self.temperature / 100.0).clamp(-1.0, 1.0);
        let g = (self.tint / 100.0).clamp(-1.0, 1.0);
        let raw = [(0.45 * t).exp(), (-0.30 * g).exp(), (-0.45 * t).exp()];
        let l = luma(raw).max(1e-6);
        [raw[0] / l, raw[1] / l, raw[2] / l]
    }
}

#[inline]
fn luma(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Display-referred tone operations on one encoded value `p` in 0..1 (monotone in `p`).
#[inline]
fn tone(p: f32, cfg: &DevelopConfig) -> f32 {
    // Whites / blacks move the two ends of the range.
    let black = -cfg.blacks / 100.0 * 0.10;
    let white = 1.0 - cfg.whites / 100.0 * 0.20;
    let mut p = ((p - black) / (white - black).max(0.05)).clamp(0.0, 1.0);
    // Shadows / highlights: a bump centred on the lower / upper quarter (peak weight 1).
    // The amount keeps the slope positive everywhere, so tones never invert.
    const BUMP: f32 = 256.0 / 27.0;
    let q = 1.0 - p;
    let shadow_w = p * q * q * q * BUMP;
    let highlight_w = p * p * p * q * BUMP;
    p += 0.10 * (cfg.shadows / 100.0) * shadow_w + 0.10 * (cfg.highlights / 100.0) * highlight_w;
    p = p.clamp(0.0, 1.0);
    // Contrast: blend towards an S-curve (positive) or towards mid grey (negative).
    let c = (cfg.contrast / 100.0).clamp(-1.0, 1.0);
    if c > 0.0 {
        let s = if p < 0.5 { 2.0 * p * p } else { 1.0 - 2.0 * (1.0 - p) * (1.0 - p) };
        p += (s - p) * c;
    } else if c < 0.0 {
        p += (0.5 - p) * (-c) * 0.6;
    }
    p.clamp(0.0, 1.0)
}

const CURVE_SAMPLES: usize = 4097;

#[inline]
fn lerp_table(table: &[f32], p: f32) -> f32 {
    let f = p.clamp(0.0, 1.0) * (table.len() - 1) as f32;
    let i = (f as usize).min(table.len() - 2);
    table[i] + (table[i + 1] - table[i]) * (f - i as f32)
}

/// The three per-channel lookup tables (linear 16-bit in, linear 16-bit out) that hold every
/// point operation of `cfg`. `None` when there is nothing to do.
pub fn build_luts(cfg: &DevelopConfig) -> Option<[Vec<u16>; 3]> {
    if !cfg.has_point_ops() {
        return None;
    }
    let wb = cfg.white_balance_gains();
    let exposure = 2f32.powf(cfg.exposure.clamp(-8.0, 8.0));
    let master = (!cfg.curves.rgb.is_identity()).then(|| cfg.curves.rgb.sample(CURVE_SAMPLES));
    let channel_curves = [&cfg.curves.red, &cfg.curves.green, &cfg.curves.blue];
    let build = |c: usize| -> Vec<u16> {
        let own = (!channel_curves[c].is_identity()).then(|| channel_curves[c].sample(CURVE_SAMPLES));
        let gain = wb[c] * exposure;
        (0..65536usize)
            .into_par_iter()
            .map(|i| {
                let v = (i as f32 / 65535.0 * gain).min(1.0);
                let mut p = tone(linear_to_srgb(v), cfg);
                if let Some(t) = &master {
                    p = lerp_table(t, p);
                }
                if let Some(t) = &own {
                    p = lerp_table(t, p);
                }
                (srgb_to_linear(p).clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
            })
            .collect()
    };
    // Without a per-channel difference one table serves all three channels.
    let same = (wb[0] - wb[1]).abs() < 1e-6
        && (wb[1] - wb[2]).abs() < 1e-6
        && channel_curves.iter().all(|c| c.is_identity());
    if same {
        let t = build(0);
        return Some([t.clone(), t.clone(), t]);
    }
    Some([build(0), build(1), build(2)])
}

/// Blurred copies of an image's luminance for the local tools.
///
/// Built from the image *before* develop, so it stays valid while sliders move. Planes hold
/// square-root encoded luminance (roughly perceptual) at full image resolution.
#[derive(Clone, Debug)]
pub struct DetailBase {
    width: u32,
    height: u32,
    luma: Vec<f32>,
    fine: Option<Vec<f32>>,
    texture: Option<Vec<f32>>,
    clarity: Option<Vec<f32>>,
}

/// Which blurred planes a [`DetailBase`] should contain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetailNeeds {
    pub deblur: bool,
    pub texture: bool,
    pub clarity: bool,
}

impl DetailNeeds {
    /// Every plane: for a preview, so switching a tool on needs no rebuild.
    pub const ALL: Self = Self {
        deblur: true,
        texture: true,
        clarity: true,
    };

    /// Only what `cfg` uses: for an export frame.
    pub fn of(cfg: &DevelopConfig) -> Self {
        Self {
            deblur: cfg.deblur > EPS,
            texture: cfg.texture.abs() > EPS,
            clarity: cfg.clarity.abs() > EPS,
        }
    }
}

impl DetailBase {
    /// Radii are fractions of the short edge, so a proxy and the full frame look the same.
    pub fn build(img: &LinearImage, needs: DetailNeeds) -> Self {
        let (w, h) = (img.width as usize, img.height as usize);
        let mut luma_plane = vec![0.0f32; w * h];
        luma_plane
            .par_chunks_mut(w.max(1))
            .zip(img.data.par_chunks(w.max(1) * 3))
            .for_each(|(dst, src)| {
                for (d, px) in dst.iter_mut().zip(src.chunks(3)) {
                    let l = luma([px[0] as f32, px[1] as f32, px[2] as f32]) / 65535.0;
                    *d = l.sqrt();
                }
            });
        let radius = |ref_px: f32| -> usize {
            ScaledRadius::from_px_at_ref(ref_px, ScaledRadius::DEFAULT_REF_DIM)
                .px_for(img.width, img.height)
                .round()
                .max(1.0) as usize
        };
        let blurred = |r: usize| -> Vec<f32> {
            let mut plane = luma_plane.clone();
            box_blur3(&mut plane, w, h, r);
            plane
        };
        Self {
            width: img.width,
            height: img.height,
            fine: needs.deblur.then(|| blurred(radius(1.0))),
            texture: needs.texture.then(|| blurred(radius(3.0))),
            clarity: needs.clarity.then(|| blurred(radius(28.0))),
            luma: luma_plane,
        }
    }

    pub fn matches(&self, img: &LinearImage) -> bool {
        self.width == img.width && self.height == img.height
    }

    fn covers(&self, needs: DetailNeeds) -> bool {
        (!needs.deblur || self.fine.is_some())
            && (!needs.texture || self.texture.is_some())
            && (!needs.clarity || self.clarity.is_some())
    }

    /// Approximate heap size in bytes.
    pub fn bytes(&self) -> usize {
        let planes = 1
            + self.fine.is_some() as usize
            + self.texture.is_some() as usize
            + self.clarity.is_some() as usize;
        planes * self.luma.len() * std::mem::size_of::<f32>()
    }
}

/// Soft limiter: linear for small `d`, saturating at `limit`. Keeps strong edges from
/// growing halos while fine detail is amplified in full.
#[inline]
fn soft_limit(d: f32, limit: f32) -> f32 {
    d / (1.0 + (d / limit).abs())
}

/// Dehaze, then stretch: the steps that run once on the whole picture, before everything else of
/// the stage and always on the CPU. The rest runs with [`DevelopConfig::without_whole_picture_steps`].
pub fn apply_whole_picture_steps(img: &mut LinearImage, cfg: &DevelopConfig) {
    if cfg.enabled && cfg.dehaze > EPS {
        apply_dehaze(img, cfg.dehaze);
    }
    if cfg.needs_stretch() {
        apply_stretch(img, cfg.stretch, cfg.stretch_black());
    }
}

/// Apply the develop stage in place.
///
/// `base` may carry a prebuilt [`DetailBase`] for `img` (a preview does this so dragging a
/// slider does not blur the image again); otherwise one is built here when a local tool
/// needs it. With dehaze or stretch on, `base` is not used: it shows the picture before them.
/// Uses rayon: call from inside the pipeline's bounded pool.
pub fn apply_develop(img: &mut LinearImage, cfg: &DevelopConfig, base: Option<&DetailBase>) {
    if !cfg.is_active() || img.width == 0 || img.height == 0 {
        return;
    }
    if cfg.needs_whole_picture_steps() {
        apply_whole_picture_steps(img, cfg);
        return apply_develop(img, &cfg.without_whole_picture_steps(), None);
    }
    let needs = DetailNeeds::of(cfg);
    let owned_base;
    let detail: Option<&DetailBase> = if cfg.needs_detail() {
        match base.filter(|b| b.matches(img) && b.covers(needs)) {
            Some(b) => Some(b),
            None => {
                owned_base = DetailBase::build(img, needs);
                Some(&owned_base)
            }
        }
    } else {
        None
    };
    let luts = build_luts(cfg);
    let texture = cfg.texture / 100.0 * 1.2;
    let clarity = cfg.clarity / 100.0 * 0.8;
    let deblur = (cfg.deblur / 100.0).clamp(0.0, 1.0) * 1.5;
    let saturation = (1.0 + cfg.saturation / 100.0).max(0.0);
    let vibrance = cfg.vibrance / 100.0;
    let colour = cfg.has_colour_ops();

    let w = img.width as usize;
    img.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        let off = y * w;
        for (x, px) in row.chunks_mut(3).enumerate() {
            let mut rgb = [px[0] as f32, px[1] as f32, px[2] as f32];

            if let Some(d) = detail {
                let l = d.luma[off + x];
                if l > 1e-3 {
                    let mut target = l;
                    if let Some(p) = &d.fine {
                        target += deblur * soft_limit(l - p[off + x], 0.04);
                    }
                    if let Some(p) = &d.texture {
                        target += texture * soft_limit(l - p[off + x], 0.06);
                    }
                    if let Some(p) = &d.clarity {
                        // Mid-tones only, so blacks and highlights are not pushed to clip.
                        let mid = (4.0 * l * (1.0 - l)).clamp(0.0, 1.0);
                        target += clarity * mid * soft_limit(l - p[off + x], 0.20);
                    }
                    // Planes are sqrt-encoded, so the linear gain is the ratio squared.
                    let ratio = (target.max(0.0) / l).clamp(0.5, 2.0);
                    let gain = ratio * ratio;
                    rgb = [rgb[0] * gain, rgb[1] * gain, rgb[2] * gain];
                }
            }

            if let Some(t) = &luts {
                rgb = [
                    t[0][(rgb[0] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                    t[1][(rgb[1] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                    t[2][(rgb[2] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                ];
            }

            if colour {
                let l = luma(rgb);
                let max = rgb[0].max(rgb[1]).max(rgb[2]);
                let min = rgb[0].min(rgb[1]).min(rgb[2]);
                // Vibrance acts on muted colours and leaves saturated ones alone.
                let satness = if max > 1.0 { (max - min) / max } else { 0.0 };
                let k = (saturation * (1.0 + vibrance * (1.0 - satness))).max(0.0);
                rgb = [l + (rgb[0] - l) * k, l + (rgb[1] - l) * k, l + (rgb[2] - l) * k];
            }

            px[0] = (rgb[0] + 0.5).clamp(0.0, 65535.0) as u16;
            px[1] = (rgb[1] + 0.5).clamp(0.0, 65535.0) as u16;
            px[2] = (rgb[2] + 0.5).clamp(0.0, 65535.0) as u16;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(f: impl FnOnce(&mut DevelopConfig)) -> DevelopConfig {
        let mut c = DevelopConfig {
            enabled: true,
            ..Default::default()
        };
        f(&mut c);
        c
    }

    /// Smooth colourful test image with some fine detail.
    fn scene(w: u32, h: u32) -> LinearImage {
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
                let ripple = 0.03 * ((x as f32 * 0.9).sin() * (y as f32 * 0.7).cos());
                let v = 0.08 + 0.6 * fx + ripple;
                img.set_rgb_f32(x, y, [v, v * (0.6 + 0.4 * fy), v * (1.0 - 0.5 * fy)]);
            }
        }
        img
    }

    fn mean_luma(img: &LinearImage) -> f32 {
        let mut acc = 0.0f64;
        for px in img.data.chunks(3) {
            acc += luma([px[0] as f32, px[1] as f32, px[2] as f32]) as f64;
        }
        (acc / img.pixel_count() as f64 / 65535.0) as f32
    }

    fn mean_rgb(img: &LinearImage) -> [f32; 3] {
        let mut acc = [0.0f64; 3];
        for px in img.data.chunks(3) {
            for c in 0..3 {
                acc[c] += px[c] as f64;
            }
        }
        let n = img.pixel_count() as f64 * 65535.0;
        [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
    }

    /// RMS of the difference between each pixel's luminance and its 4-neighbour mean.
    fn fine_contrast(img: &LinearImage) -> f32 {
        let l = img.luminance();
        let (w, h) = (img.width as usize, img.height as usize);
        let mut acc = 0.0f64;
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                let mean = (l[i - 1] + l[i + 1] + l[i - w] + l[i + w]) / 4.0;
                acc += ((l[i] - mean) as f64).powi(2);
            }
        }
        (acc / ((w - 2) * (h - 2)) as f64).sqrt() as f32
    }

    #[test]
    fn whole_picture_steps_make_the_stage_active_and_ignore_planes_from_before_them() {
        let src = scene(96, 64);
        let steps: [fn(&mut DevelopConfig); 2] = [|c| c.dehaze = 60.0, |c| c.stretch = 40.0];
        for step in steps {
            let only = on(step);
            assert!(only.is_active() && !only.needs_detail());
            assert_ne!(only.cache_key(), on(|_| {}).cache_key());
            let cfg = DevelopConfig { clarity: 50.0, ..only };
            let (mut plain, mut with_base) = (src.clone(), src.clone());
            apply_develop(&mut plain, &cfg, None);
            apply_develop(&mut with_base, &cfg, Some(&DetailBase::build(&src, DetailNeeds::ALL)));
            assert!(plain.data == with_base.data && plain.data != src.data);
        }
    }

    #[test]
    fn off_or_neutral_leaves_the_image_untouched() {
        let src = scene(96, 64);
        // Master switch off: nothing happens even with extreme values.
        let mut cfg = on(|c| {
            c.exposure = 3.0;
            c.clarity = 100.0;
            c.saturation = -100.0;
        });
        cfg.enabled = false;
        assert!(!cfg.is_active());
        let mut img = src.clone();
        apply_develop(&mut img, &cfg, None);
        assert!(img.data == src.data);
        // Master switch on, every control neutral: also bit-identical.
        let neutral = on(|_| {});
        assert!(!neutral.is_active() && build_luts(&neutral).is_none());
        apply_develop(&mut img, &neutral, None);
        assert!(img.data == src.data);
    }

    #[test]
    fn reset_keeps_only_the_master_switch() {
        let mut cfg = on(|c| {
            c.exposure = 1.0;
            c.curves.rgb = CurvePoints(vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]]);
        });
        cfg.reset();
        assert_eq!(cfg, on(|_| {}));
    }

    #[test]
    fn exposure_is_a_linear_gain_in_stops() {
        let mut img = LinearImage::new_zeroed(8, 8);
        for px in img.data.chunks_mut(3) {
            px.copy_from_slice(&[8000, 6000, 4000]);
        }
        apply_develop(&mut img, &on(|c| c.exposure = 1.0), None);
        for (v, want) in img.data[..3].iter().zip([16000i32, 12000, 8000]) {
            assert!((*v as i32 - want).abs() <= 40, "{v} vs {want}");
        }
        apply_develop(&mut img, &on(|c| c.exposure = -2.0), None);
        for (v, want) in img.data[..3].iter().zip([4000i32, 3000, 2000]) {
            assert!((*v as i32 - want).abs() <= 40, "{v} vs {want}");
        }
    }

    #[test]
    fn temperature_and_tint_shift_colour_and_keep_luminance() {
        let src = scene(96, 64);
        let base = mean_rgb(&src);
        let run = |f: fn(&mut DevelopConfig)| {
            let mut img = src.clone();
            apply_develop(&mut img, &on(f), None);
            img
        };
        let warm = run(|c| c.temperature = 50.0);
        let cool = run(|c| c.temperature = -50.0);
        let magenta = run(|c| c.tint = 50.0);
        let (w, c, m) = (mean_rgb(&warm), mean_rgb(&cool), mean_rgb(&magenta));
        assert!(w[0] > base[0] * 1.1 && w[2] < base[2] * 0.9, "warm {w:?}");
        assert!(c[0] < base[0] * 0.9 && c[2] > base[2] * 1.1, "cool {c:?}");
        assert!(m[1] < base[1] * 0.97 && m[0] > base[0] && m[2] > base[2], "magenta {m:?}");
        for img in [&warm, &cool, &magenta] {
            assert!((mean_luma(img) / mean_luma(&src) - 1.0).abs() < 0.03);
        }
    }

    #[test]
    fn tone_sliders_move_the_range_they_are_named_for() {
        // A grey ramp: look at a dark, a middle and a bright patch.
        let mut src = LinearImage::new_zeroed(256, 4);
        for y in 0..4 {
            for x in 0..256u32 {
                let v = srgb_to_linear(x as f32 / 255.0);
                src.set_rgb_f32(x, y, [v, v, v]);
            }
        }
        let at = |img: &LinearImage, x: u32| linear_to_srgb(img.get_rgb_f32(x, 1)[0]);
        let run = |f: fn(&mut DevelopConfig)| {
            let mut img = src.clone();
            apply_develop(&mut img, &on(f), None);
            img
        };
        let (dark, mid, bright) = (64u32, 128u32, 200u32);

        let shadows = run(|c| c.shadows = 100.0);
        assert!(at(&shadows, dark) > at(&src, dark) + 0.05);
        assert!((at(&shadows, bright) - at(&src, bright)) < 0.04);
        let highlights = run(|c| c.highlights = -100.0);
        assert!(at(&highlights, bright) < at(&src, bright) - 0.05);
        assert!((at(&src, dark) - at(&highlights, dark)) < 0.04);
        let contrast = run(|c| c.contrast = 60.0);
        assert!(at(&contrast, dark) < at(&src, dark) && at(&contrast, bright) > at(&src, bright));
        assert!((at(&contrast, mid) - at(&src, mid)).abs() < 0.02);
        let flat = run(|c| c.contrast = -60.0);
        assert!(at(&flat, dark) > at(&src, dark) && at(&flat, bright) < at(&src, bright));
        let whites = run(|c| c.whites = 60.0);
        assert!(at(&whites, bright) > at(&src, bright) + 0.03);
        let blacks = run(|c| c.blacks = -60.0);
        assert!(at(&blacks, dark) < at(&src, dark) - 0.03);

        // Every tone control keeps the ramp monotone: no tone inversions, even at the limits.
        for f in [
            (|c: &mut DevelopConfig| c.shadows = -100.0) as fn(&mut DevelopConfig),
            |c| c.shadows = 100.0,
            |c| c.highlights = -100.0,
            |c| c.highlights = 100.0,
            |c| c.contrast = 100.0,
            |c| c.contrast = -100.0,
            |c| {
                c.whites = 100.0;
                c.blacks = -100.0;
                c.shadows = -100.0;
                c.highlights = 100.0;
            },
        ] {
            let img = run(f);
            for x in 1..256u32 {
                assert!(img.get_rgb_f32(x, 1)[0] >= img.get_rgb_f32(x - 1, 1)[0]);
            }
        }
    }

    #[test]
    fn curve_is_a_monotone_spline_through_its_points() {
        let curve = CurvePoints(vec![[0.0, 0.0], [0.25, 0.15], [0.5, 0.5], [0.75, 0.9], [1.0, 1.0]]);
        for p in &curve.0 {
            assert!((curve.eval(p[0]) - p[1]).abs() < 1e-4);
        }
        let samples = curve.sample(1025);
        assert!((samples[512] - 0.5).abs() < 1e-3);
        for pair in samples.windows(2) {
            assert!(pair[1] >= pair[0] - 1e-6, "monotone data gives a monotone curve");
        }
        // A plateau between two equal points stays flat (no overshoot).
        let plateau = CurvePoints(vec![[0.0, 0.0], [0.3, 0.6], [0.7, 0.6], [1.0, 1.0]]);
        for i in 0..=40 {
            let x = 0.3 + 0.4 * i as f32 / 40.0;
            assert!((plateau.eval(x) - 0.6).abs() < 1e-4);
        }
        // Unsorted, out-of-range or degenerate input is tolerated.
        let messy = CurvePoints(vec![[1.2, 1.0], [0.5, 0.5], [0.5, 0.9], [-0.1, 0.0]]).sanitized();
        assert_eq!(messy.0.len(), 3);
        assert_eq!(CurvePoints(vec![[0.4, 0.4]]).sanitized(), CurvePoints::default());
        assert!(CurvePoints::default().is_identity());
    }

    #[test]
    fn curves_apply_per_channel_through_the_16_bit_table() {
        let lift = CurvePoints(vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]]);
        let cfg = on(|c| c.curves.rgb = lift.clone());
        let luts = build_luts(&cfg).unwrap();
        assert_eq!(luts[0].len(), 65536);
        assert_eq!((luts[0][0], luts[0][65535]), (0, 65535));
        // Mid grey in display terms (0.5) lands on 0.7.
        let mid_in = (srgb_to_linear(0.5) * 65535.0) as usize;
        assert!((linear_to_srgb(luts[0][mid_in] as f32 / 65535.0) - 0.7).abs() < 2e-3);
        assert!(luts[0] == luts[1] && luts[1] == luts[2]);

        // A red-only curve changes red and nothing else.
        let red = on(|c| c.curves.red = lift.clone());
        let src = scene(64, 48);
        let mut img = src.clone();
        apply_develop(&mut img, &red, None);
        let (a, b) = (mean_rgb(&src), mean_rgb(&img));
        assert!(b[0] > a[0] * 1.1);
        assert!((b[1] - a[1]).abs() < 1e-4 && (b[2] - a[2]).abs() < 1e-4);
    }

    #[test]
    fn saturation_and_vibrance_change_colour_only() {
        let src = scene(96, 64);
        let chroma = |img: &LinearImage| -> f32 {
            let mut acc = 0.0f64;
            for px in img.data.chunks(3) {
                let p = [px[0] as f32, px[1] as f32, px[2] as f32];
                let l = luma(p);
                acc += ((p[0] - l).abs() + (p[2] - l).abs()) as f64;
            }
            (acc / img.pixel_count() as f64) as f32
        };
        let run = |f: fn(&mut DevelopConfig)| {
            let mut img = src.clone();
            apply_develop(&mut img, &on(f), None);
            img
        };
        let grey = run(|c| c.saturation = -100.0);
        assert!(chroma(&grey) < 2.0, "fully desaturated");
        let rich = run(|c| c.saturation = 40.0);
        let vivid = run(|c| c.vibrance = 60.0);
        assert!(chroma(&rich) > chroma(&src) * 1.2);
        assert!(chroma(&vivid) > chroma(&src) * 1.1);
        for img in [&grey, &rich, &vivid] {
            assert!((mean_luma(img) / mean_luma(&src) - 1.0).abs() < 0.02);
        }
    }

    #[test]
    fn local_tools_change_fine_contrast_and_scale_with_the_image() {
        let src = scene(200, 140);
        let run = |f: fn(&mut DevelopConfig)| {
            let mut img = src.clone();
            apply_develop(&mut img, &on(f), None);
            img
        };
        let base = fine_contrast(&src);
        assert!(fine_contrast(&run(|c| c.texture = 80.0)) > base * 1.2);
        assert!(fine_contrast(&run(|c| c.texture = -80.0)) < base * 0.8);
        assert!(fine_contrast(&run(|c| c.deblur = 80.0)) > base * 1.2);
        let clear = run(|c| c.clarity = 80.0);
        assert!((mean_luma(&clear) / mean_luma(&src) - 1.0).abs() < 0.05);
        assert!(clear.data != src.data);

        // A prebuilt base gives exactly the same result as building one on the fly, and one
        // base serves any slider position.
        let cfg = on(|c| {
            c.texture = 40.0;
            c.clarity = 30.0;
            c.deblur = 50.0;
        });
        let prebuilt = DetailBase::build(&src, DetailNeeds::ALL);
        assert_eq!(prebuilt.bytes(), 4 * 200 * 140 * 4);
        let (mut a, mut b) = (src.clone(), src.clone());
        apply_develop(&mut a, &cfg, Some(&prebuilt));
        apply_develop(&mut b, &cfg, None);
        assert!(a.data == b.data);
        // A base for another image size is ignored instead of misread.
        let other = DetailBase::build(&scene(64, 48), DetailNeeds::ALL);
        let mut c = src.clone();
        apply_develop(&mut c, &cfg, Some(&other));
        assert!(c.data == b.data);
    }

    #[test]
    fn cache_key_tracks_every_setting() {
        let base = on(|_| {});
        let variants: Vec<DevelopConfig> = vec![
            on(|c| c.temperature = 1.0),
            on(|c| c.tint = 1.0),
            on(|c| c.exposure = 0.1),
            on(|c| c.contrast = 1.0),
            on(|c| c.highlights = 1.0),
            on(|c| c.shadows = 1.0),
            on(|c| c.whites = 1.0),
            on(|c| c.blacks = 1.0),
            on(|c| c.texture = 1.0),
            on(|c| c.clarity = 1.0),
            on(|c| c.deblur = 1.0),
            on(|c| c.vibrance = 1.0),
            on(|c| c.saturation = 1.0),
            on(|c| c.curves.rgb.0[1][1] = 0.9),
            on(|c| c.curves.red.0[1][1] = 0.9),
            on(|c| c.curves.green.0[1][1] = 0.9),
            on(|c| c.curves.blue.0[1][1] = 0.9),
            DevelopConfig::default(),
        ];
        let mut keys: Vec<u64> = variants.iter().map(DevelopConfig::cache_key).collect();
        keys.push(base.cache_key());
        let unique: std::collections::HashSet<u64> = keys.iter().copied().collect();
        assert_eq!(unique.len(), keys.len());
    }

    #[test]
    fn settings_survive_a_toml_round_trip_and_old_files_load() {
        let cfg = on(|c| {
            c.exposure = 0.7;
            c.curves.blue = CurvePoints(vec![[0.0, 0.1], [0.4, 0.5], [1.0, 0.9]]);
        });
        let text = toml::to_string(&cfg).unwrap();
        assert_eq!(toml::from_str::<DevelopConfig>(&text).unwrap(), cfg);
        // A file written before this stage existed has no develop table at all.
        assert_eq!(toml::from_str::<DevelopConfig>("").unwrap(), DevelopConfig::default());
        assert_eq!(
            toml::from_str::<DevelopConfig>("enabled = true\nexposure = 1.5").unwrap(),
            on(|c| c.exposure = 1.5)
        );
    }
}
