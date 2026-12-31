//! Meteors go back into the clean stack: each into one output, as bright as in its photo.

use rayon::prelude::*;

use super::trail::Line;
use super::{dist_point_to_segment, patch_core_radius, smoothstep};
use crate::align::StarTransform;
use crate::image_buf::{LinearImage, SkyMask};
use crate::transform::Orientation;
use crate::warp::sample_warped_sky;

/// The output that gets the meteors of `frame`: the nearest reference among the windows that
/// contain it, the earlier one when two are equally near.
pub(crate) fn owner(windows: &[(usize, usize, usize)], frame: usize) -> Option<usize> {
    let holds = |&(_, &(start, end, _)): &(usize, &(usize, usize, usize))| (start..end).contains(&frame);
    let nearest = windows.iter().enumerate().filter(holds).min_by_key(|(_, w)| (w.0 + w.2).abs_diff(frame));
    nearest.map(|(output, _)| output)
}

/// One frame of a stack, to cut its meteors out of.
pub(crate) struct Cut<'a> {
    pub frame: &'a LinearImage,
    /// Reference pixel to pixel of `frame`; `None` when it is the reference.
    pub from_reference: Option<&'a StarTransform>,
    /// Brightness offset that the stack gave this frame.
    pub offset: [f32; 3],
    pub plain_stack: &'a LinearImage,
    pub mask: Option<&'a SkyMask>,
}

/// What the meteors add to one picture, in linear light, with the size of the unturned frame.
#[derive(Clone, Debug, Default)]
pub struct MeteorLight {
    size: (u32, u32),
    rows: Vec<Row>,
}

/// Neighbouring pixels of one row, from `x` on. The light can be negative.
#[derive(Clone, Debug)]
struct Row {
    x: u32,
    y: u32,
    light: Vec<[f32; 3]>,
}

impl MeteorLight {
    /// Takes the light of the meteors at `lines`, given with their widths in pixels of the frame.
    /// Returns how many of them lie in the picture.
    pub(crate) fn cut(&mut self, from: &Cut, lines: &[(Line, f32)]) -> usize {
        let mut placed = 0;
        self.size = (from.plain_stack.width, from.plain_stack.height);
        for (i, &(line, width_px)) in lines.iter().enumerate() {
            let earlier = &lines[..i];
            let rows = from.rows_around(line, outer_radius(width_px));
            let cut = rows.into_par_iter().filter_map(|(y, x0, x1)| {
                let light: Vec<_> = (x0..x1).map(|x| from.light_at(x, y, (line, width_px), earlier)).collect();
                let light = light.iter().any(Option::is_some).then(|| light.into_iter().map(Option::unwrap_or_default));
                light.map(|light| Row { x: x0, y, light: light.collect() })
            });
            let before = self.rows.len();
            self.rows.par_extend(cut);
            placed += usize::from(self.rows.len() > before);
        }
        placed
    }

    /// What `with` has more than `without`. For tests.
    #[doc(hidden)]
    pub fn between(with: &LinearImage, without: &LinearImage) -> Self {
        let light = |x, y| {
            let (a, b) = (with.get_rgb_f32(x, y), without.get_rgb_f32(x, y));
            std::array::from_fn(|c| a[c] - b[c])
        };
        let row = |y| Row { x: 0, y, light: (0..with.width).map(|x| light(x, y)).collect() };
        MeteorLight { size: (with.width, with.height), rows: (0..with.height).map(row).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Adds the light to a picture of any size and orientation. A reduced picture gets the mean of
    /// the light in each of its pixels.
    pub fn add_to(&self, img: &mut LinearImage, orientation: Orientation) {
        if self.is_empty() || img.width == 0 || img.height == 0 {
            return;
        }
        let (w, h) = self.size;
        let full = orientation.output_dimensions(w, h);
        let size = (img.width, img.height);
        let pixels = self.rows.iter().flat_map(|row| {
            let place = move |i: usize| orientation.src_to_dst_px(row.x + i as u32, row.y, w, h);
            row.light.iter().enumerate().map(move |(i, light)| (place(i), light))
        });
        let mut add = |x: u32, y: u32, light: [f32; 3]| {
            let rgb = img.get_rgb_f32(x, y);
            img.set_rgb_f32(x, y, std::array::from_fn(|c| (rgb[c] + light[c]).clamp(0.0, 1.0)));
        };
        let (iw, ih) = size;
        if size == full {
            pixels.for_each(|((x, y), light)| add(x, y, *light));
            return;
        }
        // Each pixel gives its light to those of the picture that it covers, by the share of them it
        // covers. Summed up before it is added, as each part may be below one step of brightness.
        let mut sum = vec![[0.0f32; 3]; iw as usize * ih as usize];
        let scale = (iw as f32 / full.0 as f32, ih as f32 / full.1 as f32);
        let covered = |at: u32, scale: f32, size: u32| {
            let (from, to) = (at as f32 * scale, (at + 1) as f32 * scale);
            (from as u32..(to.ceil() as u32).min(size)).map(move |i| (i, to.min(i as f32 + 1.0) - from.max(i as f32)))
        };
        for ((x, y), light) in pixels {
            for (oy, tall) in covered(y, scale.1, ih) {
                for (ox, wide) in covered(x, scale.0, iw) {
                    let out = &mut sum[(oy * iw + ox) as usize];
                    (0..3).for_each(|c| out[c] += light[c] * tall * wide);
                }
            }
        }
        for (i, light) in sum.into_iter().enumerate().filter(|(_, light)| *light != [0.0; 3]) {
            add(i as u32 % iw, i as u32 / iw, light);
        }
    }
}

/// Distance from the line up to which anything of a meteor is taken.
fn outer_radius(width_px: f32) -> f32 {
    patch_core_radius(width_px) + (1.2 * width_px).max(4.0)
}

/// How much of a point of the frame belongs to the meteor: 1 near the line, 0 far from it.
fn weight(p: (f32, f32), (line, width_px): (Line, f32)) -> f32 {
    let away = dist_point_to_segment(p.0, p.1, line.p0, line.p1);
    1.0 - smoothstep(patch_core_radius(width_px), outer_radius(width_px), away)
}

impl Cut<'_> {
    fn to_frame(&self, x: f32, y: f32) -> (f32, f32) {
        self.from_reference.map_or((x, y), |tf| tf.map_point(x, y))
    }

    /// The pixel of the reference that shows `p` of the frame.
    fn to_reference(&self, p: (f32, f32)) -> (f32, f32) {
        // The frames differ little, so going back by the error soon ends at the place.
        let mut at = p;
        for _ in 0..30 {
            let got = self.to_frame(at.0, at.1);
            at = (at.0 + p.0 - got.0, at.1 + p.1 - got.1);
        }
        at
    }

    /// The pixels of the stack within `radius` of the line, and some more: row, first and last column.
    fn rows_around(&self, line: Line, radius: f32) -> Vec<(u32, u32, u32)> {
        const STEP: f32 = 8.0;
        let (w, h) = (self.plain_stack.width as f32, self.plain_stack.height as f32);
        let reach = radius + STEP;
        let mut rows = vec![(f32::INFINITY, f32::NEG_INFINITY); self.plain_stack.height as usize];
        let steps = (line.length() / STEP).ceil().max(1.0);
        for i in 0..=steps as usize {
            let (x, y) = self.to_reference(line.at(line.length() * i as f32 / steps, 0.0));
            if !(x.is_finite() && y.is_finite()) {
                continue;
            }
            let (top, bottom) = ((y - reach).clamp(0.0, h) as usize, (y + reach).clamp(0.0, h) as usize);
            for row in &mut rows[top..bottom] {
                *row = (row.0.min(x - reach), row.1.max(x + reach));
            }
        }
        let clip = |x: f32| x.clamp(0.0, w) as u32;
        let rows = rows.into_iter().enumerate().map(|(y, (x0, x1))| (y as u32, clip(x0), clip(x1)));
        rows.filter(|(_, x0, x1)| x0 < x1).collect()
    }

    /// The light of a meteor in a pixel of the stack, without what the `earlier` ones took there.
    /// `None` where there is nothing of it.
    fn light_at(&self, x: u32, y: u32, meteor: (Line, f32), earlier: &[(Line, f32)]) -> Option<[f32; 3]> {
        let p = self.to_frame(x as f32, y as f32);
        let taken = earlier.iter().map(|m| weight(p, *m)).fold(0.0, f32::max);
        let share = (weight(p, meteor) - taken).max(0.0) * self.mask.map_or(1.0, |m| m.get(x, y));
        if share <= 0.0 {
            return None;
        }
        let frame = match self.from_reference {
            None => self.frame.get_rgb_f32(x, y),
            Some(tf) => sample_warped_sky(self.frame, tf, x, y, self.mask)?,
        };
        let stack = self.plain_stack.get_rgb_f32(x, y);
        // The offset and the limits are those the stack used.
        Some(std::array::from_fn(|c| share * ((frame[c] + self.offset[c]).clamp(0.0, 1.0) - stack[c])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{plan_windows, EdgeHandling};

    const W: u32 = 240;
    const H: u32 = 160;
    const LINE: Line = Line { p0: (60.0, 40.0), p1: (170.0, 90.0) };
    const WIDTH: f32 = 3.0;

    fn picture(at: impl Fn(u32, u32) -> [f32; 3]) -> LinearImage {
        let mut img = LinearImage::new_zeroed(W, H);
        for (x, y) in (0..H).flat_map(|y| (0..W).map(move |x| (x, y))) {
            img.set_rgb_f32(x, y, at(x, y));
        }
        img
    }

    /// Reproducible noise around 0, with a spread of about 0.29 times `size`.
    fn noise(x: u32, y: u32, seed: u32, size: f32) -> f32 {
        let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
        h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
        h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
        size * (((h ^ (h >> 15)) & 0xFFFF) as f32 / 65535.0 - 0.5)
    }

    fn meteor(x: f32, y: f32) -> f32 {
        0.5 * (-0.5 * (dist_point_to_segment(x, y, LINE.p0, LINE.p1) / 1.3).powi(2)).exp()
    }

    /// A frame with a meteor and a sky that is 0.02 brighter than in the stack.
    fn frame() -> LinearImage {
        picture(|x, y| [0.12 + noise(x, y, 1, 0.03) + meteor(x as f32, y as f32); 3])
    }

    fn stack() -> LinearImage {
        picture(|x, y| [0.10 + noise(x, y, 2, 0.01); 3])
    }

    fn cut(frame: &LinearImage, from_reference: Option<&StarTransform>, mask: Option<&SkyMask>) -> MeteorLight {
        let stack = stack();
        let from = Cut { frame, from_reference, offset: [-0.02; 3], plain_stack: &stack, mask };
        let mut light = MeteorLight::default();
        light.cut(&from, &[(LINE, WIDTH)]);
        light
    }

    fn with(light: &MeteorLight) -> LinearImage {
        let mut img = stack();
        light.add_to(&mut img, Orientation::IDENTITY);
        img
    }

    #[test]
    fn owner_of_each_frame() {
        let owners = |frames, window, stride, edge| -> Vec<Option<usize>> {
            let windows = plan_windows(frames, window, stride, edge).unwrap();
            (0..frames).map(|f| owner(&windows, f)).collect()
        };
        let (full, all) = (EdgeHandling::FullWindowsOnly, EdgeHandling::KeepFrameCount);
        assert_eq!(owners(7, 3, 1, full), [0, 0, 1, 2, 3, 4, 4].map(Some));
        assert_eq!(owners(7, 3, 1, all), [0, 1, 2, 3, 4, 5, 6].map(Some));
        assert_eq!(owners(7, 3, 3, full), [Some(0), Some(0), Some(0), Some(1), Some(1), Some(1), None]);
        assert_eq!(owners(6, 5, 2, all), [0, 0, 1, 1, 2, 2].map(Some));
    }

    #[test]
    fn the_meteor_is_as_bright_as_in_the_photo() {
        let frame = frame();
        let img = with(&cut(&frame, None, None));
        for i in 0..=110 {
            let (x, y) = LINE.at(i as f32 * LINE.length() / 110.0, 0.0);
            let (x, y) = (x.round() as u32, y.round() as u32);
            let (got, photo) = (img.get_rgb_f32(x, y)[1], frame.get_rgb_f32(x, y)[1] - 0.02);
            assert!((got - photo).abs() <= 1.01 / 65535.0, "({x}, {y}): {got} instead of {photo}");
        }
        // Far from it nothing changes.
        assert_eq!(img.get_rgb_f32(60, 100), stack().get_rgb_f32(60, 100));
        assert_eq!(img.get_rgb_f32(200, 104), stack().get_rgb_f32(200, 104));
    }

    #[test]
    fn crossing_meteors_are_not_added_twice() {
        let (frame, stack) = (frame(), stack());
        let from = Cut { frame: &frame, from_reference: None, offset: [-0.02; 3], plain_stack: &stack, mask: None };
        let across = Line { p0: (115.0, 20.0), p1: (115.0, 110.0) };
        let mut light = MeteorLight::default();
        let outside = Line { p0: (300.0, 20.0), p1: (300.0, 110.0) };
        assert_eq!(light.cut(&from, &[(LINE, WIDTH), (across, WIDTH), (outside, WIDTH)]), 2);
        let (got, photo) = (with(&light).get_rgb_f32(115, 65)[1], frame.get_rgb_f32(115, 65)[1] - 0.02);
        assert!((got - photo).abs() <= 1.01 / 65535.0, "{got} instead of {photo}");
    }

    #[test]
    fn a_shifted_frame_lands_on_its_stars() {
        let mut to_frame = StarTransform::identity();
        (to_frame.homography[(0, 2)], to_frame.homography[(1, 2)]) = (7.0, -4.0);
        let img = with(&cut(&frame(), Some(&to_frame), None));
        let (plain, unshifted) = (stack(), with(&cut(&frame(), None, None)));
        for (x, y) in [(60, 40), (115, 65), (170, 90)] {
            let light = |img: &LinearImage, x, y| img.get_rgb_f32(x, y)[1] - plain.get_rgb_f32(x, y)[1];
            let (got, want) = (light(&img, x - 7, y + 4), light(&unshifted, x, y));
            assert!((got - want).abs() < 0.012 && got > 0.3, "({x}, {y}): {got} instead of {want}");
        }
    }

    #[test]
    fn nothing_is_added_outside_the_mask() {
        let mask = SkyMask::from_horizon_line(W, H, 65.0, 65.0, 0.0);
        let (img, plain) = (with(&cut(&frame(), None, Some(&mask))), stack());
        for (x, y) in (67..H).flat_map(|y| (0..W).map(move |x| (x, y))) {
            assert_eq!(img.get_rgb_f32(x, y), plain.get_rgb_f32(x, y), "({x}, {y})");
        }
        assert!(img.get_rgb_f32(82, 50)[1] > 0.4);
    }

    #[test]
    fn the_mean_of_the_sky_beside_it_stays() {
        let (img, plain) = (with(&cut(&frame(), None, None)), stack());
        let (mut sum, mut count) = (0.0, 0);
        for (x, y) in (0..H).flat_map(|y| (0..W).map(move |x| (x, y))) {
            let away = dist_point_to_segment(x as f32, y as f32, LINE.p0, LINE.p1);
            if (6.0..8.0).contains(&away) {
                sum += img.get_rgb_f32(x, y)[1] - plain.get_rgb_f32(x, y)[1];
                count += 1;
            }
        }
        // Noise of 0.009 in each of some hundred pixels, negative ones included.
        let mean = sum / count as f32;
        assert!(count > 300 && mean.abs() < 0.0015, "{mean} over {count}");
    }

    #[test]
    fn a_reduced_turned_picture_gets_the_same_light() {
        let light = cut(&frame(), None, None);
        let half = |img: &LinearImage| {
            let mut out = LinearImage::new_zeroed(img.width / 2, img.height / 2);
            for (x, y) in (0..H.max(W) / 2).flat_map(|y| (0..H.max(W) / 2).map(move |x| (x, y))) {
                if x >= out.width || y >= out.height {
                    continue;
                }
                let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| img.get_rgb_f32(2 * x + i, 2 * y + j));
                out.set_rgb_f32(x, y, std::array::from_fn(|c| four.iter().map(|p| p[c]).sum::<f32>() / 4.0));
            }
            out
        };
        let mut turned = Orientation::IDENTITY;
        turned.rotate_cw();
        let want = half(&turned.apply_to_image(&with(&light)));
        let mut got = half(&turned.apply_to_image(&stack()));
        light.add_to(&mut got, turned);
        for (x, y) in (0..want.height).flat_map(|y| (0..want.width).map(move |x| (x, y))) {
            let (a, b) = (got.get_rgb_f32(x, y)[1], want.get_rgb_f32(x, y)[1]);
            assert!((a - b).abs() <= 0.01 * b, "({x}, {y}): {a} instead of {b}");
        }
    }
}
