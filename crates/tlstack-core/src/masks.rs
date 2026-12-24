//! Layered local adjustments.
//!
//! A [`MaskStack`] is an ordered list of layers. Each layer selects a region (radial gradient,
//! painted brush mask, the sky mask or its inverse) and applies a handful of adjustments
//! inside it: exposure, contrast, white balance / tint and saturation.
//!
//! Everything geometric is stored in coordinates normalised to the frame (`0..=1`), radii as
//! a fraction of the short edge and raster feather in pixels at a 1600 px short edge, so a
//! layer covers the same part of the picture and is equally soft on a 1600 px preview and on
//! a 6000 px export.
//!
//! The stage runs right after the global develop stage and before orientation. Layers are
//! defined in sensor space; [`MaskPlanes::apply`] takes the orientation of the image it is
//! given, so an already turned preview shows each layer where the export puts it.

use crate::astro::box_blur3;
use crate::cache::ScaledRadius;
use crate::develop::{build_luts, DevelopConfig};
use crate::image_buf::{LinearImage, SkyMask};
use crate::transform::Orientation;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Long edge of a painted brush raster. Brush masks are soft selections, not pixel masks.
pub const BRUSH_MAX_DIM: u32 = 768;
/// Long edge of the feathered alpha planes built for raster layers.
const PLANE_MAX_DIM: u32 = 2048;
/// Feather a new radial layer starts with, in percent of the radius.
pub const RADIAL_FEATHER: f32 = 50.0;
/// Feather a new raster layer starts with, in pixels at a 1600 px short edge.
pub const RASTER_FEATHER: f32 = 20.0;
/// Largest feather of a raster layer, in pixels at a 1600 px short edge.
pub const MAX_FEATHER: f32 = 200.0;

/// The adjustments one layer applies inside its mask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalAdjust {
    /// Stops, `-5..=5`.
    pub exposure: f32,
    /// `-100..=100`.
    pub contrast: f32,
    /// `-100..=100`, cooler to warmer.
    pub temperature: f32,
    /// `-100..=100`, green to magenta.
    pub tint: f32,
    /// `-100..=100`.
    pub saturation: f32,
}

impl LocalAdjust {
    pub fn is_neutral(&self) -> bool {
        [self.exposure, self.contrast, self.temperature, self.tint, self.saturation]
            .iter()
            .all(|v| v.abs() < 1e-4)
    }

    /// The same adjustments expressed for the global develop engine, so a layer and the
    /// global sliders of the same name do exactly the same thing.
    pub(crate) fn as_develop(&self) -> DevelopConfig {
        DevelopConfig {
            enabled: true,
            exposure: self.exposure.clamp(-5.0, 5.0),
            contrast: self.contrast.clamp(-100.0, 100.0),
            temperature: self.temperature.clamp(-100.0, 100.0),
            tint: self.tint.clamp(-100.0, 100.0),
            ..Default::default()
        }
    }
}

/// Elliptical gradient: full strength at the centre, fading out towards the rim.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadialMask {
    /// Centre, as a fraction of frame width / height.
    pub cx: f32,
    pub cy: f32,
    /// Half axes, as a fraction of the frame's short edge.
    pub rx: f32,
    pub ry: f32,
    /// Rotation of the ellipse in degrees, clockwise on screen.
    pub angle_deg: f32,
}

impl Default for RadialMask {
    fn default() -> Self {
        Self {
            cx: 0.5,
            cy: 0.5,
            rx: 0.3,
            ry: 0.3,
            angle_deg: 0.0,
        }
    }
}

/// Painted mask: a small 8-bit raster in frame-normalised coordinates.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(into = "BrushRepr", try_from = "BrushRepr")]
pub struct BrushMask {
    width: u32,
    height: u32,
    /// Shared so that cloning a layer list (every UI frame, every undo step) is cheap.
    data: Arc<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct BrushRepr {
    width: u32,
    height: u32,
    rle: String,
}

impl From<BrushMask> for BrushRepr {
    fn from(b: BrushMask) -> Self {
        Self {
            width: b.width,
            height: b.height,
            rle: b.to_rle(),
        }
    }
}

impl TryFrom<BrushRepr> for BrushMask {
    type Error = String;
    fn try_from(r: BrushRepr) -> Result<Self, String> {
        BrushMask::from_rle(r.width, r.height, &r.rle).ok_or_else(|| "invalid brush mask data".to_string())
    }
}

impl PartialEq for BrushMask {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && (Arc::ptr_eq(&self.data, &other.data) || self.data == other.data)
    }
}

impl BrushMask {
    /// Empty mask with the aspect ratio of a `frame_w` x `frame_h` frame.
    pub fn for_frame(frame_w: u32, frame_h: u32) -> Self {
        let (fw, fh) = (frame_w.max(1) as f32, frame_h.max(1) as f32);
        let scale = BRUSH_MAX_DIM as f32 / fw.max(fh);
        let width = ((fw * scale).round() as u32).clamp(1, BRUSH_MAX_DIM);
        let height = ((fh * scale).round() as u32).clamp(1, BRUSH_MAX_DIM);
        Self {
            width,
            height,
            data: Arc::new(vec![0; (width * height) as usize]),
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn is_empty(&self) -> bool {
        self.data.iter().all(|v| *v == 0)
    }

    /// Paint (or erase) one soft dab centred on the normalised point `(nx, ny)`.
    ///
    /// `radius` is a fraction of the frame's short edge, `flow` (`0..=1`) how much one dab
    /// adds. The dab is solid in its inner half and fades to nothing at the rim.
    pub fn stamp(&mut self, nx: f32, ny: f32, radius: f32, flow: f32, erase: bool) {
        let (w, h) = (self.width as i32, self.height as i32);
        let r = (radius * w.min(h) as f32).max(0.75);
        let (cx, cy) = (nx * w as f32 - 0.5, ny * h as f32 - 0.5);
        let (x0, x1) = (((cx - r).floor() as i32).max(0), ((cx + r).ceil() as i32).min(w - 1));
        let (y0, y1) = (((cy - r).floor() as i32).max(0), ((cy + r).ceil() as i32).min(h - 1));
        if x0 > x1 || y0 > y1 {
            return;
        }
        let flow = flow.clamp(0.0, 1.0);
        let data = Arc::make_mut(&mut self.data);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = (x as f32 - cx).hypot(y as f32 - cy) / r;
                let s = flow * (1.0 - smoothstep(0.5, 1.0, d));
                if s <= 0.0 {
                    continue;
                }
                let v = &mut data[(y * w + x) as usize];
                let cur = *v as f32;
                let next = if erase { cur * (1.0 - s) } else { cur + (255.0 - cur) * s };
                *v = next.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    /// Paint a stroke from one normalised point to another as overlapping dabs.
    pub fn stroke(&mut self, from: (f32, f32), to: (f32, f32), radius: f32, flow: f32, erase: bool) {
        let short = self.width.min(self.height) as f32;
        let (dx, dy) = ((to.0 - from.0) * self.width as f32, (to.1 - from.1) * self.height as f32);
        let step = (radius * short / 3.0).max(0.5);
        let n = (dx.hypot(dy) / step).ceil().max(1.0) as usize;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            self.stamp(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t, radius, flow, erase);
        }
    }

    /// Mask value (`0..=1`) at a normalised point, bilinearly interpolated.
    pub fn sample(&self, nx: f32, ny: f32) -> f32 {
        sample_u8(&self.data, self.width as usize, self.height as usize, nx, ny)
    }

    /// Run-length text: `value` or `value*count` tokens separated by spaces.
    pub fn to_rle(&self) -> String {
        let mut out = String::new();
        let mut iter = self.data.iter().copied().peekable();
        while let Some(v) = iter.next() {
            let mut count = 1usize;
            while iter.peek() == Some(&v) {
                iter.next();
                count += 1;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            if count == 1 {
                out.push_str(&v.to_string());
            } else {
                out.push_str(&format!("{v}*{count}"));
            }
        }
        out
    }

    /// Inverse of [`BrushMask::to_rle`]. `None` when the text does not describe exactly
    /// `width * height` values or the size is not a plausible brush raster.
    pub fn from_rle(width: u32, height: u32, text: &str) -> Option<Self> {
        if width == 0 || height == 0 || width > 4 * BRUSH_MAX_DIM || height > 4 * BRUSH_MAX_DIM {
            return None;
        }
        let total = (width * height) as usize;
        let mut data = Vec::with_capacity(total);
        for token in text.split_ascii_whitespace() {
            let (value, count) = match token.split_once('*') {
                Some((v, c)) => (v.parse::<u8>().ok()?, c.parse::<usize>().ok()?),
                None => (token.parse::<u8>().ok()?, 1),
            };
            if count == 0 || data.len() + count > total {
                return None;
            }
            data.resize(data.len() + count, value);
        }
        (data.len() == total).then(|| Self {
            width,
            height,
            data: Arc::new(data),
        })
    }
}

/// What a layer selects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MaskShape {
    Radial(RadialMask),
    Brush(BrushMask),
    /// The painted sky mask. With no sky mask the whole frame is sky.
    Sky,
    /// Everything the sky mask does not cover. With no sky mask this is empty.
    Foreground,
}

impl MaskShape {
    /// Short label of the mask type.
    pub fn label(&self) -> &'static str {
        match self {
            MaskShape::Radial(_) => "Radial",
            MaskShape::Brush(_) => "Brush",
            MaskShape::Sky => "Sky",
            MaskShape::Foreground => "Foreground",
        }
    }
}

/// One local adjustment layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaskLayer {
    pub name: String,
    pub enabled: bool,
    pub invert: bool,
    /// `0..=1`: how strongly the adjustments are applied inside the mask.
    pub opacity: f32,
    /// Softness of the mask edge. Radial: percent of the radius over which it fades
    /// (`0..=100`). Raster masks: blur radius in pixels at a 1600 px short edge.
    pub feather: f32,
    pub shape: MaskShape,
    pub adjust: LocalAdjust,
}

impl Default for MaskLayer {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            invert: false,
            opacity: 1.0,
            feather: 50.0,
            shape: MaskShape::Radial(RadialMask::default()),
            adjust: LocalAdjust::default(),
        }
    }
}

impl MaskLayer {
    /// True when the layer would change pixels somewhere.
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 1e-3 && !self.adjust.is_neutral()
    }
}

/// The layer list with its master switch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaskStack {
    pub enabled: bool,
    pub layers: Vec<MaskLayer>,
}

impl Default for MaskStack {
    fn default() -> Self {
        Self {
            enabled: true,
            layers: Vec::new(),
        }
    }
}

impl MaskStack {
    /// True when at least one layer would change the image.
    pub fn is_active(&self) -> bool {
        self.enabled && self.layers.iter().any(MaskLayer::is_active)
    }

    /// Append a layer of the given shape with a default name (`Radial 2`, ...). Raster
    /// layers start with a feather suited to them. Returns its index.
    pub fn add(&mut self, shape: MaskShape) -> usize {
        let label = shape.label();
        let n = 1 + self.layers.iter().filter(|l| l.shape.label() == label).count();
        let feather = match shape {
            MaskShape::Radial(_) => RADIAL_FEATHER,
            _ => RASTER_FEATHER,
        };
        self.layers.push(MaskLayer {
            name: format!("{label} {n}"),
            feather,
            shape,
            ..Default::default()
        });
        self.layers.len() - 1
    }

    /// Insert a copy of layer `idx` right after it. Returns the copy's index.
    pub fn duplicate(&mut self, idx: usize) -> Option<usize> {
        let mut copy = self.layers.get(idx)?.clone();
        copy.name = format!("{} copy", copy.name);
        self.layers.insert(idx + 1, copy);
        Some(idx + 1)
    }

    pub fn remove(&mut self, idx: usize) -> Option<MaskLayer> {
        (idx < self.layers.len()).then(|| self.layers.remove(idx))
    }

    /// Move layer `idx` one place up (`-1`) or down (`+1`). Returns its new index.
    pub fn move_layer(&mut self, idx: usize, delta: isize) -> Option<usize> {
        let target = idx.checked_add_signed(delta)?;
        if idx >= self.layers.len() || target >= self.layers.len() {
            return None;
        }
        self.layers.swap(idx, target);
        Some(target)
    }

    /// Key of everything that decides *where* layers act (shape, feather, invert, on/off),
    /// but not *what* they do. Alpha planes built for one key stay valid while only
    /// adjustments and opacity change.
    pub fn geometry_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.layers.len().hash(&mut h);
        for layer in &self.layers {
            layer.enabled.hash(&mut h);
            layer.invert.hash(&mut h);
            layer.feather.to_bits().hash(&mut h);
            match &layer.shape {
                MaskShape::Radial(r) => {
                    0u8.hash(&mut h);
                    for v in [r.cx, r.cy, r.rx, r.ry, r.angle_deg] {
                        v.to_bits().hash(&mut h);
                    }
                }
                MaskShape::Brush(b) => {
                    1u8.hash(&mut h);
                    (b.width, b.height).hash(&mut h);
                    b.data.hash(&mut h);
                }
                MaskShape::Sky => 2u8.hash(&mut h),
                MaskShape::Foreground => 3u8.hash(&mut h),
            }
        }
        h.finish()
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Bilinear sample (`0..=1`) of an 8-bit plane at a normalised point, edges clamped.
#[inline]
fn sample_u8(data: &[u8], w: usize, h: usize, nx: f32, ny: f32) -> f32 {
    let fx = (nx * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (ny * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| data[y * w + x] as f32;
    let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    (top + (bottom - top) * ty) * (1.0 / 255.0)
}

/// Where one layer acts, ready to be sampled.
#[derive(Clone, Debug)]
pub(crate) enum Plane {
    Radial {
        mask: RadialMask,
        /// Inner edge of the fade as a fraction of the radius.
        inner: f32,
        cos: f32,
        sin: f32,
        /// Frame width / height in units of the short edge.
        sx: f32,
        sy: f32,
        invert: bool,
    },
    Raster {
        w: usize,
        h: usize,
        data: Vec<u8>,
    },
}

impl Plane {
    /// Mask value (`0..=1`) at a sensor-space normalised point.
    #[inline]
    fn alpha(&self, u: f32, v: f32) -> f32 {
        match self {
            Plane::Radial {
                mask,
                inner,
                cos,
                sin,
                sx,
                sy,
                invert,
            } => {
                let (dx, dy) = ((u - mask.cx) * sx, (v - mask.cy) * sy);
                let (xr, yr) = (dx * cos + dy * sin, -dx * sin + dy * cos);
                let d = (xr / mask.rx.max(1e-4)).hypot(yr / mask.ry.max(1e-4));
                let a = 1.0 - smoothstep(*inner, 1.0, d);
                if *invert {
                    1.0 - a
                } else {
                    a
                }
            }
            Plane::Raster { w, h, data } => sample_u8(data, *w, *h, u, v),
        }
    }
}

/// Alpha planes of a [`MaskStack`] for one frame size, in sensor space.
///
/// Building them costs a blur per raster layer, so a run builds them once and a preview
/// keeps them while only adjustments change (see [`MaskStack::geometry_key`]).
#[derive(Clone, Debug)]
pub struct MaskPlanes {
    width: u32,
    height: u32,
    layers: Vec<Option<Plane>>,
}

impl MaskPlanes {
    /// Build the planes for a `width` x `height` frame (sensor orientation). `sky` is the
    /// painted sky mask, or `None` when the whole frame counts as sky.
    pub fn build(stack: &MaskStack, width: u32, height: u32, sky: Option<&SkyMask>) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        let short = width.min(height) as f32;
        // Raster planes are capped in size and upsampled smoothly when applied.
        let scale = (PLANE_MAX_DIM as f32 / width.max(height) as f32).min(1.0);
        let pw = ((width as f32 * scale).round() as usize).max(1);
        let ph = ((height as f32 * scale).round() as usize).max(1);

        let raster = |layer: &MaskLayer, mut alpha: Vec<f32>| -> Plane {
            let px = ScaledRadius::from_px_at_ref(layer.feather.clamp(0.0, MAX_FEATHER), ScaledRadius::DEFAULT_REF_DIM)
                .px_for(pw as u32, ph as u32);
            // Three box passes of radius r approximate a Gaussian of sigma ~ r.
            let radius = (px / 2.0).round() as usize;
            box_blur3(&mut alpha, pw, ph, radius);
            let data = alpha
                .iter()
                .map(|a| {
                    let a = if layer.invert { 1.0 - a } else { *a };
                    (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                })
                .collect();
            Plane::Raster { w: pw, h: ph, data }
        };
        let grid = |f: &(dyn Fn(f32, f32) -> f32 + Sync)| -> Vec<f32> {
            let mut out = vec![0.0f32; pw * ph];
            out.par_chunks_mut(pw).enumerate().for_each(|(y, row)| {
                let v = (y as f32 + 0.5) / ph as f32;
                for (x, a) in row.iter_mut().enumerate() {
                    *a = f((x as f32 + 0.5) / pw as f32, v);
                }
            });
            out
        };
        let sky_alpha = |foreground: bool| -> Vec<f32> {
            match sky {
                Some(m) if m.width > 0 && m.height > 0 => {
                    let mut alpha = m.resized(pw as u32, ph as u32).alpha;
                    if foreground {
                        alpha.iter_mut().for_each(|a| *a = 1.0 - *a);
                    }
                    alpha
                }
                _ => vec![if foreground { 0.0 } else { 1.0 }; pw * ph],
            }
        };

        let layers = stack
            .layers
            .iter()
            .map(|layer| {
                if !layer.enabled {
                    return None;
                }
                Some(match &layer.shape {
                    MaskShape::Radial(mask) => {
                        let angle = mask.angle_deg.to_radians();
                        Plane::Radial {
                            mask: *mask,
                            inner: 1.0 - (layer.feather / 100.0).clamp(0.0, 1.0),
                            cos: angle.cos(),
                            sin: angle.sin(),
                            sx: width as f32 / short,
                            sy: height as f32 / short,
                            invert: layer.invert,
                        }
                    }
                    MaskShape::Brush(brush) => raster(layer, grid(&|u, v| brush.sample(u, v))),
                    MaskShape::Sky => raster(layer, sky_alpha(false)),
                    MaskShape::Foreground => raster(layer, sky_alpha(true)),
                })
            })
            .collect();
        Self { width, height, layers }
    }

    /// True when these planes were built for a `width` x `height` sensor frame and the same
    /// number of layers as `stack`.
    pub fn matches(&self, stack: &MaskStack, width: u32, height: u32) -> bool {
        self.width == width && self.height == height && self.layers.len() == stack.layers.len()
    }

    /// Approximate heap size, for cache accounting.
    pub fn bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|p| match p {
                Some(Plane::Raster { data, .. }) => data.len(),
                _ => 0,
            })
            .sum()
    }

    /// Expose built layer planes to crate-internal GPU backends.
    #[cfg(feature = "gpu")]
    pub(crate) fn layer_planes(&self) -> &[Option<Plane>] {
        &self.layers
    }

    /// Mask value (`0..=1`) of layer `idx` at a sensor-space normalised point; `0` for a
    /// disabled or missing layer. Used by previews that draw the mask itself.
    pub fn layer_alpha(&self, idx: usize, u: f32, v: f32) -> f32 {
        self.layers
            .get(idx)
            .and_then(|p| p.as_ref())
            .map_or(0.0, |p| p.alpha(u, v))
    }

    /// Apply the layers of `stack` to `img`, bottom layer first.
    ///
    /// `orientation` says how `img` is turned relative to the sensor frame the planes were
    /// built for: identity in the export (the stage runs before orientation), the preview
    /// orientation when an already turned proxy is passed.
    pub fn apply(&self, img: &mut LinearImage, stack: &MaskStack, orientation: Orientation) {
        if !stack.is_active() || img.width == 0 || img.height == 0 || self.layers.len() != stack.layers.len() {
            return;
        }
        struct Active<'a> {
            plane: &'a Plane,
            luts: Option<[Vec<u16>; 3]>,
            saturation: f32,
            opacity: f32,
        }
        let active: Vec<Active> = stack
            .layers
            .iter()
            .zip(&self.layers)
            .filter(|(layer, _)| layer.is_active())
            .filter_map(|(layer, plane)| {
                plane.as_ref().map(|plane| Active {
                    plane,
                    luts: build_luts(&layer.adjust.as_develop()),
                    saturation: (1.0 + layer.adjust.saturation.clamp(-100.0, 100.0) / 100.0).max(0.0),
                    opacity: layer.opacity.clamp(0.0, 1.0),
                })
            })
            .collect();
        if active.is_empty() {
            return;
        }

        let (w, h) = (img.width as usize, img.height as usize);
        let identity = orientation.is_identity();
        img.data.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
            let ny = (y as f32 + 0.5) / h as f32;
            for (x, px) in row.chunks_mut(3).enumerate() {
                let nx = (x as f32 + 0.5) / w as f32;
                let (u, v) = if identity {
                    (nx, ny)
                } else {
                    orientation.unmap_norm_point(nx, ny)
                };
                let mut rgb = [px[0] as f32, px[1] as f32, px[2] as f32];
                let mut touched = false;
                for layer in &active {
                    let a = layer.plane.alpha(u, v) * layer.opacity;
                    if a < 1.0 / 512.0 {
                        continue;
                    }
                    let mut adj = rgb;
                    if let Some(t) = &layer.luts {
                        adj = [
                            t[0][(adj[0] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                            t[1][(adj[1] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                            t[2][(adj[2] + 0.5).clamp(0.0, 65535.0) as usize] as f32,
                        ];
                    }
                    if (layer.saturation - 1.0).abs() > 1e-4 {
                        let l = 0.2126 * adj[0] + 0.7152 * adj[1] + 0.0722 * adj[2];
                        let k = layer.saturation;
                        adj = [l + (adj[0] - l) * k, l + (adj[1] - l) * k, l + (adj[2] - l) * k];
                    }
                    rgb = [
                        rgb[0] + (adj[0] - rgb[0]) * a,
                        rgb[1] + (adj[1] - rgb[1]) * a,
                        rgb[2] + (adj[2] - rgb[2]) * a,
                    ];
                    touched = true;
                }
                if touched {
                    px[0] = (rgb[0] + 0.5).clamp(0.0, 65535.0) as u16;
                    px[1] = (rgb[1] + 0.5).clamp(0.0, 65535.0) as u16;
                    px[2] = (rgb[2] + 0.5).clamp(0.0, 65535.0) as u16;
                }
            }
        });
    }
}

/// Build the planes for `img` and apply `stack` in one go (export path: sensor orientation).
pub fn apply_masks(img: &mut LinearImage, stack: &MaskStack, sky: Option<&SkyMask>) {
    if stack.is_active() {
        MaskPlanes::build(stack, img.width, img.height, sky).apply(img, stack, Orientation::IDENTITY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(w: u32, h: u32, value: u16) -> LinearImage {
        let mut img = LinearImage::new_zeroed(w, h);
        img.data.fill(value);
        img
    }

    fn layer(shape: MaskShape, f: impl FnOnce(&mut MaskLayer)) -> MaskLayer {
        let mut l = MaskLayer {
            name: "t".into(),
            shape,
            adjust: LocalAdjust {
                exposure: 1.0,
                ..Default::default()
            },
            ..Default::default()
        };
        f(&mut l);
        l
    }

    fn stack_of(layers: Vec<MaskLayer>) -> MaskStack {
        MaskStack { enabled: true, layers }
    }

    fn px(img: &LinearImage, x: u32, y: u32) -> u16 {
        img.data[((y * img.width + x) * 3) as usize]
    }

    #[test]
    fn master_switch_disabled_layers_and_neutral_layers_change_nothing() {
        let src = grey(64, 48, 8000);
        let mut s = stack_of(vec![layer(MaskShape::Sky, |_| {})]);
        assert!(s.is_active());
        for edit in [
            (|s: &mut MaskStack| s.enabled = false) as fn(&mut MaskStack),
            |s| s.layers[0].enabled = false,
            |s| s.layers[0].opacity = 0.0,
            |s| s.layers[0].adjust = LocalAdjust::default(),
        ] {
            let mut off = s.clone();
            edit(&mut off);
            assert!(!off.is_active());
            let mut img = src.clone();
            apply_masks(&mut img, &off, None);
            assert!(img.data == src.data);
        }
        // Switched on, a +1 EV sky layer with no sky mask doubles the whole frame.
        let mut img = src.clone();
        apply_masks(&mut img, &s, None);
        assert!((px(&img, 10, 10) as i32 - 16000).abs() <= 2);
        s.layers[0].opacity = 0.5;
        let mut half = src.clone();
        apply_masks(&mut half, &s, None);
        assert!((px(&half, 10, 10) as i32 - 12000).abs() <= 2);
    }

    #[test]
    fn radial_layer_is_round_on_any_aspect_and_inverts() {
        // 2:1 frame, circle of radius 0.25 short edges around the centre, hard edge.
        let (w, h) = (400u32, 200u32);
        let mut s = stack_of(vec![layer(
            MaskShape::Radial(RadialMask {
                cx: 0.5,
                cy: 0.5,
                rx: 0.25,
                ry: 0.25,
                angle_deg: 0.0,
            }),
            |l| l.feather = 0.0,
        )]);
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &s, None);
        // 50 px radius in both directions.
        assert!(px(&img, 200, 100) > 15000);
        assert!(px(&img, 245, 100) > 15000 && px(&img, 255, 100) == 8000);
        assert!(px(&img, 200, 145) > 15000 && px(&img, 200, 155) == 8000);

        // A rotated ellipse follows its angle: long axis along the screen diagonal.
        s.layers[0].shape = MaskShape::Radial(RadialMask {
            cx: 0.5,
            cy: 0.5,
            rx: 0.4,
            ry: 0.1,
            angle_deg: 45.0,
        });
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &s, None);
        assert!(px(&img, 240, 140) > 15000, "down-right along the long axis");
        assert_eq!(px(&img, 240, 60), 8000, "up-right is across the short axis");

        s.layers[0].invert = true;
        let mut inv = grey(w, h, 8000);
        apply_masks(&mut inv, &s, None);
        assert_eq!(px(&inv, 240, 140), 8000);
        assert!(px(&inv, 240, 60) > 15000);
    }

    #[test]
    fn sky_and_foreground_layers_split_the_frame_along_the_sky_mask() {
        let (w, h) = (200u32, 100u32);
        // Sky on the left half.
        let mut sky = SkyMask::empty(w, h);
        for y in 0..h {
            for x in 0..w / 2 {
                sky.alpha[(y * w + x) as usize] = 1.0;
            }
        }
        let hard = |shape| stack_of(vec![layer(shape, |l| l.feather = 0.0)]);
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &hard(MaskShape::Sky), Some(&sky));
        assert!(px(&img, 20, 50) > 15000 && px(&img, 180, 50) == 8000);
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &hard(MaskShape::Foreground), Some(&sky));
        assert!(px(&img, 20, 50) == 8000 && px(&img, 180, 50) > 15000);
        // No sky mask: all sky, no foreground.
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &hard(MaskShape::Foreground), None);
        assert!(img.data.iter().all(|v| *v == 8000));

        // Both together leave no gap: away from the shared edge each side gets its layer
        // once, and in the feathered edge the two overlap (layers apply one after another).
        let both = stack_of(vec![
            layer(MaskShape::Sky, |l| l.feather = 30.0),
            layer(MaskShape::Foreground, |l| l.feather = 30.0),
        ]);
        let mut img = grey(w, h, 8000);
        apply_masks(&mut img, &both, Some(&sky));
        let (lo, hi) = img.data.iter().fold((u16::MAX, 0), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        assert!(lo >= 15990 && hi <= 18010, "{lo}..{hi}");
        assert!((px(&img, 5, 50) as i32 - 16000).abs() <= 2 && (px(&img, 195, 50) as i32 - 16000).abs() <= 2);
    }

    #[test]
    fn brush_strokes_paint_erase_and_survive_the_text_encoding() {
        let mut b = BrushMask::for_frame(6000, 4000);
        assert_eq!((b.width(), b.height()), (768, 512));
        assert!(b.is_empty());
        let before = b.clone();
        b.stroke((0.2, 0.5), (0.8, 0.5), 0.05, 1.0, false);
        assert!(before.is_empty(), "painting must not write into a shared copy");
        assert!(b.sample(0.5, 0.5) > 0.99);
        assert!(b.sample(0.5, 0.2) == 0.0);
        // Soft rim: between solid and nothing at about three quarters of the radius.
        let rim = b.sample(0.5, 0.5 + 0.05 * 0.75);
        assert!(rim > 0.1 && rim < 0.9, "{rim}");
        // Low flow builds up gradually.
        let mut soft = BrushMask::for_frame(300, 200);
        soft.stamp(0.5, 0.5, 0.1, 0.25, false);
        let one = soft.sample(0.5, 0.5);
        soft.stamp(0.5, 0.5, 0.1, 0.25, false);
        assert!((one - 0.25).abs() < 0.02 && soft.sample(0.5, 0.5) > one + 0.1);

        let text = b.to_rle();
        assert!(text.len() < b.data().len() / 4, "runs must compress the mask ({} chars)", text.len());
        let back = BrushMask::from_rle(b.width(), b.height(), &text).unwrap();
        assert_eq!(back, b);
        assert!(BrushMask::from_rle(b.width(), b.height(), "7*5").is_none());
        assert!(BrushMask::from_rle(2, 2, "1 2 3 x").is_none());
        assert!(BrushMask::from_rle(2, 2, "1*9").is_none());

        b.stroke((0.4, 0.5), (0.6, 0.5), 0.08, 1.0, true);
        assert!(b.sample(0.5, 0.5) < 0.01 && b.sample(0.25, 0.5) > 0.9);

        // Serde (used when a run configuration is stored) goes through the same encoding.
        let s = stack_of(vec![layer(MaskShape::Brush(b), |_| {})]);
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<MaskStack>(&json).unwrap(), s);
    }

    #[test]
    fn layer_list_operations_keep_names_and_order() {
        let mut s = MaskStack::default();
        assert!(s.enabled && !s.is_active());
        let a = s.add(MaskShape::Radial(RadialMask::default()));
        let b = s.add(MaskShape::Sky);
        let c = s.add(MaskShape::Radial(RadialMask::default()));
        assert_eq!((a, b, c), (0, 1, 2));
        let names = |s: &MaskStack| s.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&s), ["Radial 1", "Sky 1", "Radial 2"]);
        assert_eq!(s.duplicate(0), Some(1));
        assert_eq!(names(&s), ["Radial 1", "Radial 1 copy", "Sky 1", "Radial 2"]);
        assert_eq!(s.move_layer(3, -1), Some(2));
        assert_eq!(s.move_layer(0, -1), None);
        assert_eq!(s.move_layer(3, 1), None);
        assert_eq!(names(&s), ["Radial 1", "Radial 1 copy", "Radial 2", "Sky 1"]);
        assert_eq!(s.remove(1).unwrap().name, "Radial 1 copy");
        assert!(s.remove(9).is_none());

        // Geometry decides the key; adjustments and opacity do not.
        let key = s.geometry_key();
        s.layers[0].adjust.exposure = 2.0;
        s.layers[0].opacity = 0.3;
        assert_eq!(s.geometry_key(), key);
        s.layers[0].feather = 10.0;
        assert_ne!(s.geometry_key(), key);
    }

    /// Roadmap criterion: a mask is equally soft on a 1600 px proxy and a 6000 px export.
    #[test]
    fn feather_and_position_are_proportional_from_proxy_to_export() {
        let mut brush = BrushMask::for_frame(3, 2);
        brush.stroke((0.15, 0.3), (0.6, 0.7), 0.08, 1.0, false);
        // Sky above a slanted horizon, painted at a third size.
        let (mw, mh) = (900u32, 600u32);
        let mut sky = SkyMask::empty(mw, mh);
        for y in 0..mh {
            for x in 0..mw {
                if (y as f32) < 250.0 + 0.2 * x as f32 {
                    sky.alpha[(y * mw + x) as usize] = 1.0;
                }
            }
        }
        let stack = stack_of(vec![
            layer(
                MaskShape::Radial(RadialMask {
                    cx: 0.7,
                    cy: 0.35,
                    rx: 0.3,
                    ry: 0.18,
                    angle_deg: 20.0,
                }),
                |l| l.feather = 60.0,
            ),
            layer(MaskShape::Brush(brush), |l| l.feather = 25.0),
            layer(MaskShape::Sky, |l| l.feather = 40.0),
            layer(MaskShape::Foreground, |l| {
                l.feather = 12.0;
                l.invert = true;
            }),
        ]);
        let small = MaskPlanes::build(&stack, 1600, 1067, Some(&sky));
        let large = MaskPlanes::build(&stack, 6000, 4000, Some(&sky));
        for idx in 0..stack.layers.len() {
            let (mut worst, mut soft) = (0.0f32, 0usize);
            for iy in 0..120 {
                for ix in 0..180 {
                    let (u, v) = ((ix as f32 + 0.5) / 180.0, (iy as f32 + 0.5) / 120.0);
                    let (a, b) = (small.layer_alpha(idx, u, v), large.layer_alpha(idx, u, v));
                    worst = worst.max((a - b).abs());
                    if a > 0.1 && a < 0.9 {
                        soft += 1;
                    }
                }
            }
            assert!(soft > 100, "layer {idx} must have a soft edge to compare ({soft} samples)");
            assert!(worst < 0.04, "layer {idx}: alpha differs by {worst} between 1600 px and 6000 px");
        }
        // The feather really is a fraction of the frame: the sky edge is ~3.75x wider in
        // pixels on the export.
        let width_px = |planes: &MaskPlanes, w: u32| {
            let n = (0..2000)
                .filter(|i| {
                    let a = planes.layer_alpha(2, 0.5, (*i as f32 + 0.5) / 2000.0);
                    a > 0.1 && a < 0.9
                })
                .count();
            n as f32 / 2000.0 * w as f32
        };
        let ratio = width_px(&large, 4000) / width_px(&small, 1067);
        assert!((ratio - 3.75).abs() < 0.4, "edge width ratio {ratio}");
    }

    #[test]
    fn a_turned_preview_shows_the_layers_where_the_export_puts_them() {
        let (w, h) = (240u32, 160u32);
        let mut src = LinearImage::new_zeroed(w, h);
        for (i, px) in src.data.chunks_mut(3).enumerate() {
            let v = 4000 + ((i * 37) % 9000) as u16;
            px.copy_from_slice(&[v, v / 2 + 3000, 20000 - v]);
        }
        let mut brush = BrushMask::for_frame(w, h);
        brush.stroke((0.1, 0.8), (0.4, 0.6), 0.06, 0.8, false);
        let mut sky = SkyMask::empty(w, h);
        sky.alpha[..(w * 50) as usize].fill(1.0);
        let stack = stack_of(vec![
            layer(
                MaskShape::Radial(RadialMask {
                    cx: 0.8,
                    cy: 0.25,
                    rx: 0.3,
                    ry: 0.12,
                    angle_deg: 30.0,
                }),
                |l| l.adjust.saturation = 60.0,
            ),
            layer(MaskShape::Brush(brush), |l| l.adjust.temperature = 40.0),
            layer(MaskShape::Foreground, |l| {
                l.feather = 6.0;
                l.adjust.contrast = 30.0;
            }),
        ]);
        let planes = MaskPlanes::build(&stack, w, h, Some(&sky));
        let mut export = src.clone();
        planes.apply(&mut export, &stack, Orientation::IDENTITY);
        assert!(export.data != src.data);

        for (turns, flip_h, flip_v) in [(1, false, false), (2, false, true), (3, true, false), (0, true, true)] {
            let o = Orientation::from_degrees_and_flips(turns * 90, flip_h, flip_v);
            let want = o.apply_to_image(&export);
            let mut preview = o.apply_to_image(&src);
            planes.apply(&mut preview, &stack, o);
            assert_eq!((preview.width, preview.height), (want.width, want.height));
            let worst = preview
                .data
                .iter()
                .zip(&want.data)
                .map(|(a, b)| (*a as i32 - *b as i32).abs())
                .max()
                .unwrap();
            assert!(worst <= 4, "orientation {turns}x90 flips {flip_h}/{flip_v}: differs by {worst}");
        }
    }
}
