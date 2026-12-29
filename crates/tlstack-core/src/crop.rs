//! Crop: the part of the picture that is kept in every output.
//!
//! The crop is stored in fractions of the sensor frame, like the mask layers, so it stays on the
//! same part when the picture is turned. It is applied last: after orientation, before the
//! watermark. [`Crop::pixels`] is the only place that turns it into pixels.

use crate::image_buf::LinearImage;
use crate::transform::Orientation;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Smallest side of a crop, unless the frame itself is smaller.
pub const MIN_CROP_PX: u32 = 64;

/// Fractions of a frame, `0..=1`, origin top left.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Locked aspect ratio, width : height in the *sensor* frame, so that it turns with the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CropRatio {
    #[default]
    Free,
    /// The ratio of the photo.
    Original,
    Fixed(u32, u32),
}

/// The crop of a sequence. `rect` is in the sensor frame; `None` is no crop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub rect: Option<CropRect>,
    pub ratio: CropRatio,
}

/// A part of a picture in whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl CropRect {
    pub const FULL: Self = Self { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };

    fn from_corners(a: (f32, f32), b: (f32, f32)) -> Self {
        let (x, y) = (a.0.min(b.0), a.1.min(b.1));
        Self { x, y, w: a.0.max(b.0) - x, h: a.1.max(b.1) - y }
    }

    /// The part inside the frame; `None` when a value is not finite or nothing is left.
    pub fn sanitized(self) -> Option<Self> {
        if ![self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite()) {
            return None;
        }
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        // A side that is inside keeps its exact length, so that a saved crop reads back the same.
        let length = |from: f32, len: f32| {
            if from >= 0.0 && from + len <= 1.0 { len } else { (from + len).min(1.0) - from.clamp(0.0, 1.0) }
        };
        let (w, h) = (length(self.x, self.w), length(self.y, self.h));
        (w > 0.0 && h > 0.0).then_some(Self { x, y, w, h })
    }

    /// From the sensor frame to the turned frame.
    pub fn to_view(self, o: Orientation) -> Self {
        Self::from_corners(o.map_norm_point(self.x, self.y), o.map_norm_point(self.x + self.w, self.y + self.h))
    }

    /// From the turned frame to the sensor frame.
    pub fn from_view(view: Self, o: Orientation) -> Self {
        Self::from_corners(o.unmap_norm_point(view.x, view.y), o.unmap_norm_point(view.x + view.w, view.y + view.h))
    }

    /// The largest rectangle of `ratio` (width / height in pixels) inside a frame of `frame`
    /// pixels, with its middle as close to `centre` as fits.
    pub fn largest(ratio: f32, frame: (u32, u32), centre: (f32, f32)) -> Self {
        let relative = ratio * frame.1.max(1) as f32 / frame.0.max(1) as f32;
        let (w, h) = if relative < 1.0 { (relative, 1.0) } else { (1.0, 1.0 / relative) };
        Self {
            x: (centre.0 - w / 2.0).clamp(0.0, 1.0 - w),
            y: (centre.1 - h / 2.0).clamp(0.0, 1.0 - h),
            w,
            h,
        }
    }
}

/// Reads `16:9`; `None` unless both numbers are above 0.
pub fn parse_ratio(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once(':')?;
    let side = |v: &str| v.trim().parse::<u32>().ok().filter(|v| *v > 0);
    Some((side(w)?, side(h)?))
}

fn is_turned(o: Orientation) -> bool {
    o.rotation_quarter_turns % 2 == 1
}

impl CropRatio {
    /// A ratio given as it is seen in the turned frame.
    pub fn from_view(w: u32, h: u32, o: Orientation) -> Self {
        if is_turned(o) { Self::Fixed(h, w) } else { Self::Fixed(w, h) }
    }

    /// Width / height as seen in the turned frame; `sensor` is the frame before turning. `None`
    /// when the ratio is free.
    pub fn view_value(self, sensor: (u32, u32), o: Orientation) -> Option<f32> {
        let (w, h) = match self {
            Self::Free => return None,
            Self::Original => sensor,
            Self::Fixed(w, h) => (w, h),
        };
        let value = w.max(1) as f32 / h.max(1) as f32;
        Some(if is_turned(o) { 1.0 / value } else { value })
    }

    /// Landscape becomes portrait and the other way round.
    pub fn swapped(self, sensor: (u32, u32)) -> Self {
        fn gcd(a: u32, b: u32) -> u32 {
            if b == 0 { a.max(1) } else { gcd(b, a % b) }
        }
        match self {
            Self::Free => Self::Free,
            Self::Original => {
                let d = gcd(sensor.0, sensor.1);
                Self::Fixed(sensor.1 / d, sensor.0 / d)
            }
            Self::Fixed(w, h) => Self::Fixed(h, w),
        }
    }
}

/// Start and length of one side: whole pixels, long enough, even and inside `size`. The length
/// does not depend on the position, so that moving a crop keeps its size.
fn whole_pixels(from: f32, len: f32, size: u32) -> (u32, u32) {
    let px = |v: f32| (v * size as f32).round() as u32;
    let even = (len * size as f32 / 2.0).round() as u32 * 2;
    let len = even.max(MIN_CROP_PX).min((size - size % 2).max(1));
    (px(from).min(size - len), len)
}

impl Crop {
    /// The part of the turned frame to keep, with even sides so that a video is not rescaled.
    /// `None` without a crop, or when it is the whole frame.
    pub fn pixels(&self, sensor: (u32, u32), o: Orientation) -> Option<PxRect> {
        let view = self.rect?.sanitized()?.to_view(o);
        let (fw, fh) = o.output_dimensions(sensor.0, sensor.1);
        let whole = |from: f32, to: f32, size: u32| {
            (from * size as f32).round() <= 0.0 && (to * size as f32).round() >= size as f32
        };
        if whole(view.x, view.x + view.w, fw) && whole(view.y, view.y + view.h, fh) {
            return None;
        }
        let (x, w) = whole_pixels(view.x, view.w, fw);
        let (y, h) = whole_pixels(view.y, view.h, fh);
        Some(PxRect { x, y, w, h })
    }

    /// Size of the saved picture: turned, then cropped.
    pub fn output_dimensions(&self, sensor: (u32, u32), o: Orientation) -> (u32, u32) {
        match self.pixels(sensor, o) {
            Some(p) => (p.w, p.h),
            None => o.output_dimensions(sensor.0, sensor.1),
        }
    }
}

impl PxRect {
    pub fn cut(&self, img: &LinearImage) -> LinearImage {
        let mut out = LinearImage::new_zeroed(self.w, self.h);
        let (from, row) = (self.x as usize * 3, self.w as usize * 3);
        let stride = img.width as usize * 3;
        out.data.par_chunks_exact_mut(row.max(1)).enumerate().for_each(|(y, dst)| {
            let start = (self.y as usize + y) * stride + from;
            dst.copy_from_slice(&img.data[start..start + row]);
        });
        out
    }

    /// The same for a packed RGB8 picture that is `width` pixels wide.
    pub fn cut_rgb8(&self, rgb: &[u8], width: u32) -> Vec<u8> {
        let row = self.w as usize * 3;
        let mut out = Vec::with_capacity(row * self.h as usize);
        for y in self.y..self.y + self.h {
            let start = (y as usize * width as usize + self.x as usize) * 3;
            out.extend_from_slice(&rgb[start..start + row]);
        }
        out
    }

    /// The same part of a copy of the frame in another size: at least 1 px, inside `to`.
    pub fn scaled(&self, from: (u32, u32), to: (u32, u32)) -> PxRect {
        let side = |start: u32, len: u32, from: u32, to: u32| {
            let px = |v: u32| (v as f64 * to as f64 / from.max(1) as f64).round() as u32;
            let a = px(start).min(to.saturating_sub(1));
            (a, px(start + len).min(to).max(a + 1) - a)
        };
        let (x, w) = side(self.x, self.w, from.0, to.0);
        let (y, h) = side(self.y, self.h, from.1, to.1);
        PxRect { x, y, w, h }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENSOR: (u32, u32) = (6000, 4000);

    fn all() -> Vec<Orientation> {
        let mut v = Vec::new();
        for rotation_quarter_turns in 0..4 {
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                v.push(Orientation { rotation_quarter_turns, flip_h, flip_v });
            }
        }
        v
    }

    fn crop(x: f32, y: f32, w: f32, h: f32) -> Crop {
        Crop { rect: Some(CropRect { x, y, w, h }), ..Default::default() }
    }

    #[test]
    fn the_crop_stays_on_the_same_part_when_the_picture_is_turned() {
        let mut img = LinearImage::new_zeroed(400, 300);
        for (i, px) in img.data.chunks_mut(3).enumerate() {
            // Column and row in separate channels, so that every pixel is unique.
            px.copy_from_slice(&[(i % 400) as u16, (i / 400) as u16, 7]);
        }
        let crop = crop(0.25, 0.10, 0.50, 0.40);
        let sorted = |o: Orientation| {
            let part = crop.pixels((400, 300), o).unwrap().cut(&o.apply_to_image(&img));
            let mut px: Vec<[u16; 3]> = part.data.chunks(3).map(|p| [p[0], p[1], p[2]]).collect();
            px.sort_unstable();
            px
        };
        let want = sorted(Orientation::IDENTITY);
        assert_eq!((want.len(), want[0], want[want.len() - 1]), (200 * 120, [100, 30, 7], [299, 149, 7]));
        for o in all() {
            assert!(sorted(o) == want, "{o:?}");
        }
    }

    #[test]
    fn sides_are_even_inside_the_frame_and_not_too_small() {
        for sensor in [(6015, 4001), (6000, 4000), (101, 67), (40, 30), (1, 1)] {
            for o in all() {
                let (fw, fh) = o.output_dimensions(sensor.0, sensor.1);
                for r in [(0.0, 0.0, 0.001, 0.001), (0.999, 0.999, 0.001, 0.001), (0.1, 0.2, 0.333, 0.777), (0.0, 0.0, 0.9, 1.0)] {
                    let Some(p) = crop(r.0, r.1, r.2, r.3).pixels(sensor, o) else { continue };
                    assert!(p.x + p.w <= fw && p.y + p.h <= fh, "{p:?} in {fw}x{fh}");
                    assert!((p.w % 2 == 0 || fw == 1) && (p.h % 2 == 0 || fh == 1), "{p:?}");
                    assert!(p.w >= MIN_CROP_PX.min(fw / 2 * 2) && p.h >= MIN_CROP_PX.min(fh / 2 * 2), "{p:?}");
                }
            }
        }
    }

    #[test]
    fn moving_the_crop_keeps_its_size() {
        let size = |x: f32| {
            let crop = Crop { rect: Some(CropRect { x, y: 0.0, w: 3219.2 / 6048.0, h: 1.0 }), ..Default::default() };
            let p = crop.pixels((6048, 4024), Orientation::IDENTITY).unwrap();
            (p.w, p.h)
        };
        for i in 0..400 {
            assert_eq!(size(i as f32 * 0.00113), (3220, 4024), "step {i}");
        }
    }

    #[test]
    fn no_crop_and_a_full_crop_are_none() {
        for rect in [None, Some(CropRect::FULL)] {
            let crop = Crop { rect, ..Default::default() };
            assert_eq!(crop.pixels((6015, 4001), Orientation::IDENTITY), None);
            assert_eq!(crop.output_dimensions((6015, 4001), Orientation::IDENTITY), (6015, 4001));
        }
        let turned = Orientation::from_degrees_and_flips(90, false, false);
        assert_eq!(crop(0.0, 0.0, 0.5, 1.0).output_dimensions(SENSOR, turned), (4000, 3000));
    }

    #[test]
    fn damaged_rectangles_are_repaired_or_dropped() {
        let r = |x, y, w, h| CropRect { x, y, w, h }.sanitized();
        assert_eq!(r(f32::NAN, 0.0, 0.5, 0.5), None);
        assert_eq!(r(0.0, 0.0, 0.0, 0.5), None);
        assert_eq!(r(1.5, 0.0, 0.5, 0.5), None);
        assert_eq!(r(-0.25, 0.5, 0.5, 1.0), Some(CropRect { x: 0.0, y: 0.5, w: 0.25, h: 0.5 }));
        // A settings file can bring one in without `sanitized`.
        assert_eq!(crop(f32::NAN, 0.0, 0.5, 0.5).pixels(SENSOR, Orientation::IDENTITY), None);
    }

    #[test]
    fn a_locked_ratio_turns_with_the_picture() {
        let turned = Orientation::from_degrees_and_flips(90, false, false);
        let wide = CropRatio::from_view(16, 9, Orientation::IDENTITY);
        assert_eq!(wide, CropRatio::Fixed(16, 9));
        assert!((wide.view_value(SENSOR, turned).unwrap() - 9.0 / 16.0).abs() < 1e-6);
        assert_eq!(CropRatio::from_view(16, 9, turned), CropRatio::Fixed(9, 16));
        assert!((CropRatio::Original.view_value(SENSOR, turned).unwrap() - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(CropRatio::Original.swapped(SENSOR), CropRatio::Fixed(2, 3));
        assert_eq!(CropRatio::Free.swapped(SENSOR), CropRatio::Free);
        assert_eq!(CropRatio::Free.view_value(SENSOR, turned), None);
    }

    #[test]
    fn the_largest_crop_of_a_ratio_keeps_its_centre_when_it_can() {
        let r = CropRect::largest(16.0 / 9.0, SENSOR, (0.5, 0.5));
        let p = Crop { rect: Some(r), ..Default::default() }.pixels(SENSOR, Orientation::IDENTITY).unwrap();
        assert_eq!((p.x, p.w), (0, 6000));
        assert!(p.h == 3374 || p.h == 3376, "3375 made even, got {}", p.h);
        let low = CropRect::largest(16.0 / 9.0, SENSOR, (0.5, 1.0));
        assert!((low.y + low.h - 1.0).abs() < 1e-6, "pushed back into the frame");
    }

    #[test]
    fn a_scaled_rectangle_stays_inside() {
        let p = PxRect { x: 1000, y: 500, w: 5000, h: 3500 };
        assert_eq!(p.scaled(SENSOR, (1500, 1000)), PxRect { x: 250, y: 125, w: 1250, h: 875 });
        let tiny = PxRect { x: 5936, y: 3936, w: 64, h: 64 }.scaled(SENSOR, (60, 40));
        assert!(tiny.w >= 1 && tiny.h >= 1 && tiny.x + tiny.w <= 60 && tiny.y + tiny.h <= 40);
    }

    #[test]
    fn rgb8_is_cut_like_the_picture() {
        let rgb: Vec<u8> = (0..4 * 3 * 3).collect();
        assert_eq!(PxRect { x: 1, y: 1, w: 2, h: 2 }.cut_rgb8(&rgb, 4), [15, 16, 17, 18, 19, 20, 27, 28, 29, 30, 31, 32]);
    }
}
