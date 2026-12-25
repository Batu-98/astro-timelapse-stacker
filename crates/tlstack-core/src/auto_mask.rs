//! Finds the sky mask of a sequence shot from a tripod.
//!
//! In the median over frames far apart, stars vanish and clouds blur, while the ground stays
//! sharp. Ground is what keeps fine detail and is joined to the bottom of the picture.

use crate::error::{Result, TlError};
use crate::image_buf::{DecodedFrame, LinearImage, SkyMask};
use crate::io::{decode_frame, InputColorSpace};
use crate::transform::Orientation;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Long side of the picture the mask is found on.
const LONG_SIDE: usize = 1512;
/// Frames to read.
const FRAMES: usize = 12;
/// A median of fewer frames does not remove the stars.
const MIN_FRAMES: usize = 3;
/// Fine detail of the ground, as a share of the local brightness, and in units of the noise.
const DETAIL: f32 = 0.02;
const DETAIL_NOISE: f32 = 3.0;
/// With more noise than this the sky is found at half the size, where noise is weaker. Pictures
/// with a short side below `MIN_SIDE` are not halved.
const NOISY: f32 = 0.01;
const MIN_SIDE: usize = 300;
/// Darker than this share of the sky: a silhouette.
const DARK: f32 = 0.6;
/// Share of a ground area that must have detail; a dim corner of the lens has none.
const MIN_DETAIL_SHARE: f32 = 0.05;
/// A large black silhouette has less, but most of its border is sharp.
const MIN_SHARP_BORDER: f32 = 0.5;
/// The boundary may move this far to reach the edge in the picture.
const EDGE_REACH: usize = 8;
/// Smaller shares of ground or sky are noise at the border.
const MIN_GROUND: f32 = 0.002;
const MIN_SKY: f32 = 0.02;
/// Likeness of the ground in a frame and in the median. Below `STILL` the camera moved for that
/// frame; a typical value below `STILL_TYPICAL` means it moved halfway through the sequence.
const STILL: f32 = 0.5;
const STILL_TYPICAL: f32 = 0.7;
/// The masks of both halves of the frames may differ in this share of the picture.
const MAX_DIFFERENCE: f32 = 0.02;

/// What the user should know about a found mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoMaskNote {
    /// Too few frames to tell moving clouds from the ground.
    FewFrames,
    /// The camera moved between the frames, so only one frame was used.
    CameraMoved,
    /// Two halves of the frames give different masks.
    Unsure,
    /// There is no ground in the picture.
    AllSky,
}

#[derive(Clone, Debug)]
pub struct AutoMask {
    pub mask: SkyMask,
    pub note: Option<AutoMaskNote>,
}

/// Indices of the frames to read: evenly spread, with `open` among them.
fn pick_frames(total: usize, open: usize) -> Vec<usize> {
    let count = total.min(FRAMES);
    let mut picked: Vec<usize> = match count {
        0 | 1 => (0..count).collect(),
        _ => (0..count).map(|i| i * (total - 1) / (count - 1)).collect(),
    };
    if !picked.contains(&open) {
        if let Some(nearest) = picked.iter_mut().min_by_key(|i| i.abs_diff(open)) {
            *nearest = open;
        }
    }
    picked
}

/// Find the sky mask from `paths`. `open` is the frame on screen, `orientation` how it is shown;
/// the mask is in the orientation of the file. `on_step` gets the number of frames read and to read.
pub fn find_sky_mask(
    paths: &[PathBuf],
    open: usize,
    orientation: Orientation,
    input_color: InputColorSpace,
    cancel: &AtomicBool,
    mut on_step: impl FnMut(usize, usize),
) -> Result<AutoMask> {
    if open >= paths.len() {
        return Err(TlError::InvalidConfig("No frame to find the sky in".into()));
    }
    let picked = pick_frames(paths.len(), open);
    let load = |index: usize| -> Result<(u32, u32, Plane)> {
        let image = match decode_frame(&paths[index], input_color)? {
            DecodedFrame::Bayer(b) => crate::demosaic::demosaic_bayer(&b),
            DecodedFrame::LinearRgb(img) => img,
        };
        Ok((image.width, image.height, Plane::reduced(&image, orientation)))
    };
    let check = || match cancel.load(Ordering::Relaxed) {
        true => Err(TlError::Cancelled),
        false => Ok(()),
    };
    check()?;
    on_step(0, picked.len());
    // The open frame sets the size and has to be readable.
    let (width, height, first) = load(open)?;
    on_step(1, picked.len());
    let mut planes = vec![first];
    for (done, &index) in picked.iter().filter(|&&i| i != open).enumerate() {
        check()?;
        match load(index) {
            Ok((w, h, plane)) if (w, h) == (width, height) => planes.push(plane),
            Ok(_) => log::warn!("Sky mask: frame {index} has another size"),
            Err(e) => log::warn!("Sky mask: frame {index} left out: {e}"),
        }
        on_step(done + 2, picked.len());
    }
    check()?;
    let (sky, note) = sky_of(planes)?;
    Ok(AutoMask {
        mask: sky.into_mask(orientation),
        note,
    })
}

/// Brightness of a picture the way it is shown, reduced to [`LONG_SIDE`].
struct Plane {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

/// `true` where the sky is.
struct Labels {
    width: usize,
    height: usize,
    data: Vec<bool>,
}

impl Plane {
    fn reduced(image: &LinearImage, orientation: Orientation) -> Self {
        let (iw, ih) = (image.width as usize, image.height as usize);
        let scale = (iw.max(ih) as f64 / LONG_SIDE as f64).max(1.0);
        let small = |side: usize| ((side as f64 / scale) as usize).max(1);
        let (fw, fh) = (small(iw), small(ih));
        let mut file = vec![0.0f32; fw * fh];
        file.par_chunks_mut(fw).enumerate().for_each(|(y, row)| {
            let rows = y * ih / fh..(y + 1) * ih / fh;
            for (x, out) in row.iter_mut().enumerate() {
                let (x0, x1) = (x * iw / fw, (x + 1) * iw / fw);
                let sum: u64 = rows
                    .clone()
                    .flat_map(|r| &image.data[(r * iw + x0) * 3..(r * iw + x1) * 3])
                    .map(|&v| v as u64)
                    .sum();
                *out = (sum as f64 / (rows.len() * (x1 - x0) * 3) as f64 / 65535.0) as f32;
            }
        });
        let (w, h) = orientation.output_dimensions(fw as u32, fh as u32);
        let mut data = Vec::with_capacity(file.len());
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = orientation.dst_to_src_px(x, y, fw as u32, fh as u32);
                data.push(file[sy as usize * fw + sx as usize]);
            }
        }
        Self {
            width: w as usize,
            height: h as usize,
            data,
        }
    }

    /// Scale to a brightness of 1 in the upper half. `false` when there is no light in it.
    fn normalize(&mut self) -> bool {
        let half = (self.height / 2).max(1) * self.width;
        let level = quantile(self.data[..half].to_vec(), 0.5);
        if !level.is_finite() || level <= 0.0 {
            return false;
        }
        self.data.iter_mut().for_each(|v| *v /= level);
        true
    }

    fn with(&self, data: Vec<f32>) -> Self {
        Self { data, ..*self }
    }

    /// The mean of every 2x2 pixels.
    fn halved(&self) -> Self {
        let (width, height) = (self.width / 2, self.height / 2);
        let mut data = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let i = 2 * y * self.width + 2 * x;
                let (a, b) = (self.data[i] + self.data[i + 1], self.data[i + self.width] + self.data[i + self.width + 1]);
                data.push((a + b) / 4.0);
            }
        }
        Self { width, height, data }
    }

    /// The picture at half the size when noise hides the detail in it.
    fn if_noisy(&self) -> Option<Self> {
        let noisy = self.width.min(self.height) >= MIN_SIDE && self.upper_third(&self.detail()) > NOISY;
        noisy.then(|| self.halved().without_stars())
    }

    /// Median over a 5x5 window: removes stars.
    fn without_stars(&self) -> Self {
        let (w, h) = (self.width, self.height);
        let mut out = vec![0.0; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let mut window = Vec::with_capacity(25);
            for (x, v) in row.iter_mut().enumerate() {
                window.clear();
                for r in y.saturating_sub(2)..(y + 3).min(h) {
                    window.extend_from_slice(&self.data[r * w + x.saturating_sub(2)..r * w + (x + 3).min(w)]);
                }
                let mid = window.len() / 2;
                *v = *window.select_nth_unstable_by(mid, f32::total_cmp).1;
            }
        });
        self.with(out)
    }

    /// Mean over a square window. It shrinks evenly near the border, where a window cut on one side
    /// would turn a smooth slope into detail.
    fn blurred(&self, radius: usize) -> Self {
        let (w, h) = (self.width, self.height);
        let mut sums = vec![0.0f64; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0.0;
            for x in 0..w {
                row += self.data[y * w + x] as f64;
                sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
            }
        }
        let mut out = vec![0.0; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let ry = radius.min(y).min(h - 1 - y);
            let (y0, y1) = (y - ry, y + ry + 1);
            for (x, v) in row.iter_mut().enumerate() {
                let rx = radius.min(x).min(w - 1 - x);
                let (x0, x1) = (x - rx, x + rx + 1);
                let at = |r: usize, c: usize| sums[r * (w + 1) + c];
                let sum = at(y1, x1) + at(y0, x0) - at(y0, x1) - at(y1, x0);
                *v = (sum / ((y1 - y0) * (x1 - x0)) as f64) as f32;
            }
        });
        self.with(out)
    }

    /// What a small blur removes.
    fn fine(&self) -> Vec<f32> {
        let smooth = self.blurred(3);
        self.data.iter().zip(&smooth.data).map(|(v, s)| v - s).collect()
    }

    /// Fine detail around each pixel as a share of the local brightness.
    fn detail(&self) -> Vec<f32> {
        let local = self.blurred(20);
        let share = self
            .fine()
            .iter()
            .zip(&local.data)
            .map(|(f, l)| f.abs() / l.max(1e-6))
            .collect();
        self.with(share).blurred(4).data
    }

    /// Typical value of `data` in the upper third of the picture.
    fn upper_third(&self, data: &[f32]) -> f32 {
        quantile(data[..self.height.div_ceil(3) * self.width].to_vec(), 0.5)
    }
}

impl Labels {
    fn halved(&self) -> Self {
        let (width, height) = (self.width / 2, self.height / 2);
        let at = |i: usize| self.data[i / width * 2 * self.width + i % width * 2];
        Self {
            width,
            height,
            data: (0..width * height).map(at).collect(),
        }
    }

    fn sky_share(&self) -> f32 {
        self.data.iter().filter(|&&s| s).count() as f32 / self.data.len() as f32
    }

    /// The mask in the orientation of the file.
    fn into_mask(self, orientation: Orientation) -> SkyMask {
        let (w, h) = (self.width as u32, self.height as u32);
        let (fw, fh) = match orientation.rotation_quarter_turns % 2 {
            1 => (h, w),
            _ => (w, h),
        };
        let mut mask = SkyMask::empty(fw, fh);
        for y in 0..h {
            for x in 0..w {
                if self.data[(y * w + x) as usize] {
                    let (sx, sy) = orientation.dst_to_src_px(x, y, fw, fh);
                    mask.alpha[(sy * fw + sx) as usize] = 1.0;
                }
            }
        }
        mask
    }
}

/// The value below which the share `q` of `values` lies. NaN when there are none.
fn quantile(mut values: Vec<f32>, q: f32) -> f32 {
    if values.is_empty() {
        return f32::NAN;
    }
    let at = ((values.len() - 1) as f32 * q) as usize;
    *values.select_nth_unstable_by(at, f32::total_cmp).1
}

/// Pixels above, below, left and right of pixel `i`.
fn neighbors(i: usize, w: usize, h: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % w, i / w);
    [
        (x > 0).then(|| i - 1),
        (x + 1 < w).then(|| i + 1),
        (y > 0).then(|| i.wrapping_sub(w)),
        (y + 1 < h).then(|| i + w),
    ]
    .into_iter()
    .flatten()
}

/// Joined areas of `area`, as lists of pixels.
fn components(area: &[bool], w: usize, h: usize) -> Vec<Vec<usize>> {
    let mut open = area.to_vec();
    let mut found = Vec::new();
    for start in 0..area.len() {
        if !std::mem::take(&mut open[start]) {
            continue;
        }
        let mut pixels = vec![start];
        let mut next = 0;
        while next < pixels.len() {
            for n in neighbors(pixels[next], w, h) {
                if std::mem::take(&mut open[n]) {
                    pixels.push(n);
                }
            }
            next += 1;
        }
        found.push(pixels);
    }
    found
}

/// The joined areas of `area` that satisfy `keep`.
fn keep_components(area: &[bool], w: usize, h: usize, keep: impl Fn(&[usize]) -> bool) -> Vec<bool> {
    let mut kept = vec![false; area.len()];
    for pixels in components(area, w, h).iter().filter(|p| keep(p)) {
        pixels.iter().for_each(|&i| kept[i] = true);
    }
    kept
}

/// Median of each pixel over the frames.
fn median_plane(planes: &[&Plane]) -> Plane {
    let first = planes[0];
    let mut data = vec![0.0; first.data.len()];
    data.par_chunks_mut(first.width).enumerate().for_each(|(y, row)| {
        let mut values = vec![0.0; planes.len()];
        for (x, out) in row.iter_mut().enumerate() {
            for (v, p) in values.iter_mut().zip(planes) {
                *v = p.data[y * first.width + x];
            }
            values.sort_unstable_by(f32::total_cmp);
            let mid = values.len() / 2;
            *out = match values.len() % 2 {
                1 => values[mid],
                _ => (values[mid - 1] + values[mid]) / 2.0,
            };
        }
    });
    first.with(data)
}

/// Label the sky of a picture without stars. `None` when the upper part is not sky.
fn label_sky(picture: &Plane) -> Option<Labels> {
    let (w, h) = (picture.width, picture.height);
    if let Some(half) = picture.if_noisy() {
        let small = label_sky(&half)?;
        let at = |i: usize| {
            let (x, y) = ((i % w / 2).min(small.width - 1), (i / w / 2).min(small.height - 1));
            small.data[y * small.width + x]
        };
        let sky: Vec<bool> = (0..w * h).map(at).collect();
        return Some(Labels {
            width: w,
            height: h,
            data: follow_edges(picture, &sky),
        });
    }
    let detail = picture.detail();
    let noise = picture.upper_third(&detail);
    // Noise gets weaker at half the size, the detail of ground does not.
    if noise > DETAIL {
        return None;
    }
    let limit = DETAIL.max(DETAIL_NOISE * noise);
    let detailed: Vec<bool> = detail.iter().map(|&d| d > limit).collect();
    let on_side = |i: usize| i.is_multiple_of(w) || (i + 1).is_multiple_of(w);
    let at_bottom = |i: &usize| i / w == h - 1 || (on_side(*i) && i / w >= 2 * h / 3);
    let at_top = |i: &usize| i / w == 0 || (on_side(*i) && i / w < h / 3);

    let base = keep_components(&detailed, w, h, |p| p.iter().any(at_bottom));
    let level = |rows: usize| {
        let rest = picture.data[..rows * w].iter().zip(&base).filter(|(_, &g)| !g);
        quantile(rest.map(|(&v, _)| v).collect(), 0.5)
    };
    // Black ground without detail can fill more than half of the picture, but not its top.
    let sky_level = level(h).max(level(h.div_ceil(3)));
    let dark: Vec<bool> = picture.data.iter().map(|&v| v < DARK * sky_level).collect();
    let candidate: Vec<bool> = dark.iter().zip(&detailed).map(|(&k, &d)| k || d).collect();
    let ground = keep_components(&candidate, w, h, |p| {
        let with_detail = p.iter().filter(|&&i| detailed[i]).count();
        let border = p.iter().filter(|&&i| dark[i] && neighbors(i, w, h).any(|n| !dark[n]));
        let (sharp, all) = border.fold((0, 0), |(sharp, all), &i| (sharp + detailed[i] as usize, all + 1));
        p.iter().any(at_bottom)
            && (with_detail as f32 > MIN_DETAIL_SHARE * p.len() as f32
                || sharp as f32 > MIN_SHARP_BORDER * all as f32)
    });
    let not_ground: Vec<bool> = ground.iter().map(|g| !g).collect();
    let sky = keep_components(&not_ground, w, h, |p| p.iter().any(at_top));
    let sky = follow_edges(picture, &sky);
    Some(Labels {
        width: w,
        height: h,
        data: sky,
    })
}

/// The part of `area` at least [`EDGE_REACH`] away from its border.
fn core(area: &[bool], picture: &Plane) -> Vec<bool> {
    let share = picture.with(area.iter().map(|&a| a as u8 as f32).collect()).blurred(EDGE_REACH);
    share.data.iter().map(|&s| s > 0.9999).collect()
}

/// Move the boundary to the strongest edge near it: both sides grow over the smallest steps in
/// brightness first (a watershed) and meet at the edge.
fn follow_edges(picture: &Plane, sky: &[bool]) -> Vec<bool> {
    let (w, h) = (picture.width, picture.height);
    let ground: Vec<bool> = sky.iter().map(|s| !s).collect();
    let (sky_core, ground_core) = (core(sky, picture), core(&ground, picture));
    let white = quantile(picture.data.clone(), 0.995).max(1e-6);
    let tone: Vec<u8> = picture
        .data
        .iter()
        .map(|v| ((v / white).clamp(0.0, 1.0).sqrt() * 255.0) as u8)
        .collect();
    let mut label: Vec<Option<bool>> = sky_core
        .iter()
        .zip(&ground_core)
        .map(|(&s, &g)| (s || g).then_some(s))
        .collect();
    // The running number makes equal steps grow evenly from both sides.
    let mut number = 0u32;
    let mut queue = BinaryHeap::new();
    let mut grow = |queue: &mut BinaryHeap<_>, label: &[Option<bool>], i: usize, is_sky: bool| {
        for n in neighbors(i, w, h).filter(|&n| label[n].is_none()) {
            queue.push(Reverse((tone[i].abs_diff(tone[n]), number, n, is_sky)));
            number += 1;
        }
    };
    for (i, l) in label.iter().enumerate() {
        if let Some(is_sky) = *l {
            grow(&mut queue, &label, i, is_sky);
        }
    }
    while let Some(Reverse((_, _, i, is_sky))) = queue.pop() {
        if label[i].is_none() {
            label[i] = Some(is_sky);
            grow(&mut queue, &label, i, is_sky);
        }
    }
    label.iter().zip(sky).map(|(l, &s)| l.unwrap_or(s)).collect()
}

/// How alike the fine detail of the ground is in `plane` and `median`, up to 1.
fn likeness(plane: &Plane, median_fine: &[f32], sky: &[bool]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    let fine = plane.fine();
    for ((&a, &b), _) in fine.iter().zip(median_fine).zip(sky).filter(|(_, &s)| !s) {
        ab += (a * b) as f64;
        aa += (a * a) as f64;
        bb += (b * b) as f64;
    }
    (ab / (aa * bb).sqrt().max(1e-12)) as f32
}

/// Whether the camera moved between the frames; the open frame comes first.
fn camera_moved(planes: &[Plane], median: &Plane, sky: &Labels) -> bool {
    if let Some(half) = median.if_noisy() {
        // Noise makes frames of the same view look different.
        let planes: Vec<Plane> = planes.iter().map(|p| p.halved().without_stars()).collect();
        return camera_moved(&planes, &half, &sky.halved());
    }
    let fine = median.fine();
    let alike: Vec<f32> = planes.iter().map(|p| likeness(p, &fine, &sky.data)).collect();
    log::debug!("Sky mask: likeness of the ground {alike:.2?}");
    let other = alike.iter().filter(|&&a| a < STILL).count();
    alike[0] < STILL || other >= 2 || quantile(alike, 0.5) < STILL_TYPICAL
}

/// The sky in `planes`, frames of the same view with the open one first.
fn sky_of(mut planes: Vec<Plane>) -> Result<(Labels, Option<AutoMaskNote>)> {
    if !planes[0].normalize() {
        return Err(TlError::NoSky("the frame is black"));
    }
    let open = planes.remove(0);
    planes.retain_mut(|p| p.normalize());
    planes.insert(0, open);
    // Also less noise, so large pictures need not be halved and keep a finer edge.
    planes.iter_mut().for_each(|p| *p = p.without_stars());

    let alone = |note| match label_sky(&planes[0].without_stars()) {
        Some(sky) => finish(sky, note),
        None => Err(TlError::NoSky("its upper part is not sky")),
    };
    if planes.len() < MIN_FRAMES {
        return alone(Some(AutoMaskNote::FewFrames));
    }
    let every: Vec<&Plane> = planes.iter().collect();
    let median = median_plane(&every);
    let Some(sky) = label_sky(&median) else {
        return Err(TlError::NoSky("its upper part is not sky"));
    };
    // Without ground there is nothing to compare; one frame would take clouds for ground.
    if 1.0 - sky.sky_share() >= MIN_GROUND && camera_moved(&planes, &median, &sky) {
        return alone(Some(AutoMaskNote::CameraMoved));
    }
    let note = (!halves_agree(&every)).then_some(AutoMaskNote::Unsure);
    finish(sky, note)
}

/// Whether both halves of the frames give about the same mask. `true` with too few frames to tell.
fn halves_agree(planes: &[&Plane]) -> bool {
    if planes.len() < 2 * MIN_FRAMES {
        return true;
    }
    let half = |from: usize| {
        let part: Vec<&Plane> = planes.iter().skip(from).step_by(2).copied().collect();
        label_sky(&median_plane(&part))
    };
    let (Some(a), Some(b)) = (half(0), half(1)) else {
        return false;
    };
    let differ = a.data.iter().zip(&b.data).filter(|(a, b)| a != b).count();
    log::debug!("Sky mask: the halves differ in {differ} pixels");
    differ as f32 <= MAX_DIFFERENCE * a.data.len() as f32
}

fn finish(mut sky: Labels, note: Option<AutoMaskNote>) -> Result<(Labels, Option<AutoMaskNote>)> {
    let share = sky.sky_share();
    if share < MIN_SKY {
        return Err(TlError::NoSky("it is all ground"));
    }
    if 1.0 - share < MIN_GROUND {
        sky.data.fill(true);
        return Ok((sky, Some(AutoMaskNote::AllSky)));
    }
    Ok((sky, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 600;
    const H: usize = 400;

    fn hash(x: usize, y: usize, seed: usize) -> f32 {
        let mut h = (x as u64) << 40 ^ (y as u64) << 20 ^ seed as u64 ^ 0x9E37_79B9;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 29;
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        ((h ^ (h >> 32)) & 0xFFFF) as f32 / 65535.0
    }

    /// A ridge that ends right of the lower left corner, with a tree on the right.
    fn is_ground(x: usize, y: usize) -> bool {
        let ridge = 320.0 + 25.0 * (x as f32 / 60.0).sin() + (180.0 - x as f32).max(0.0);
        let tree = (x as f32 - 520.0).hypot(y as f32 - 290.0) < 55.0;
        y as f32 > ridge || tree
    }

    /// Frame `k`: a dim left corner, drifting stars and bright clouds near the horizon.
    fn scene(k: usize, ground_level: f32, shift: usize) -> Plane {
        view(k, ground_level, shift, true)
    }

    fn view(k: usize, ground_level: f32, shift: usize, clouds: bool) -> Plane {
        let mut data = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let gx = x + shift;
                data.push(if is_ground(gx, y) {
                    ground_level * (0.6 + 0.8 * hash(gx / 3, y / 3, 1))
                } else {
                    let corner = (x as f32).hypot(H as f32 - y as f32);
                    let dim = 1.0 - 0.7 * (1.0 - corner / 90.0).max(0.0);
                    let cloud = ((x + 37 * k) as f32 / 14.0).sin() * (y as f32 / 9.0 + k as f32).sin();
                    let glow = if clouds && y > 230 && cloud > 0.45 { 1.6 } else { 1.0 };
                    let star = if hash(x + 5 * k, y + 2 * k, 2) > 0.997 { 2.0 } else { 0.0 };
                    (0.1 * glow + 0.1 * star) * dim + 0.002 * dim.sqrt() * hash(x, y, 100 + k)
                });
            }
        }
        Plane { width: W, height: H, data }
    }

    /// Share of sky pixels and of ground pixels that got the wrong label.
    fn errors(sky: &Labels) -> (f32, f32) {
        let mut wrong = [0.0f32; 2];
        let mut all = [0.0f32; 2];
        for y in 0..H {
            for x in 0..W {
                let ground = is_ground(x, y);
                all[ground as usize] += 1.0;
                wrong[ground as usize] += (sky.data[y * W + x] == ground) as u8 as f32;
            }
        }
        (wrong[0] / all[0], wrong[1] / all[1])
    }

    #[test]
    fn finds_dark_and_lit_ground_under_moving_clouds() {
        for level in [0.02, 0.25] {
            for count in [3, 12] {
                // Three frames remove stars, not clouds this dense.
                let planes = (0..count).map(|k| view(k, level, 0, count > 3)).collect();
                let (sky, note) = sky_of(planes).unwrap();
                let (sky_lost, ground_lost) = errors(&sky);
                assert_eq!(note, None);
                assert!(sky.data[(H - 4) * W + 3], "the dim corner is sky");
                assert!(sky_lost < 0.01 && ground_lost < 0.03,
                    "level {level}, {count} frames: {sky_lost:.3} {ground_lost:.3}");
            }
        }
    }

    #[test]
    fn a_black_cliff_without_detail_is_ground() {
        let planes = (0..12)
            .map(|k| {
                let mut p = scene(k, 0.02, 0);
                for i in (0..W * H).filter(|i| i % W < 150 && i / W > 60) {
                    p.data[i] = 0.01;
                }
                p
            })
            .collect();
        let (sky, note) = sky_of(planes).unwrap();
        assert_eq!(note, None);
        assert!(!sky.data[100 * W + 20] && !sky.data[300 * W + 75] && sky.data[40 * W + 20]);
    }

    /// Frame `k` of a large picture: `lower(x, y)` is the brightness as a share of the sky.
    fn large(k: usize, lower: impl Fn(usize, usize) -> f32) -> Plane {
        let (width, height) = (1512, 1008);
        let data = (0..width * height).map(|i| {
            let (x, y) = (i % width, i / width);
            let star = if hash(x + 5 * k, y + 2 * k, 2) > 0.997 { 2.0 } else { 0.0 };
            let share = lower(x, y);
            0.1 * share * if share > 0.1 { 1.0 + star } else { 1.0 } + 0.002 * share * hash(x, y, 100 + k)
        });
        Plane { width, height, data: data.collect() }
    }

    #[test]
    fn a_large_black_silhouette_without_detail_is_ground() {
        for share in [0.1, 0.25, 0.4, 0.55, 0.7, 0.8] {
            let ridge = |x: usize| 1008.0 * (1.0 - share) + 20.0 * (x as f32 / 90.0).sin();
            let black = |x: usize, y: usize| if y as f32 > ridge(x) { 0.02 } else { 1.0 };
            for count in [1, 6] {
                let (sky, _) = sky_of((0..count).map(|k| large(k, black)).collect()).unwrap();
                let wrong = (0..1512 * 1008).filter(|&i| sky.data[i] == (black(i % 1512, i / 1512) < 0.5)).count();
                assert!(wrong < 1512 * 4, "{share} of ground, {count} frames: {wrong} wrong pixels");
            }
        }
    }

    #[test]
    fn a_dark_sky_without_an_edge_is_not_ground() {
        // It gets darker towards the bottom or the corners, down to a tenth.
        let down = |_: usize, y: usize| 1.0 - 0.9 * ((y as f32 - 300.0) / 600.0).clamp(0.0, 1.0);
        let corners = |x: usize, y: usize| 1.0 - 0.9 * ((x as f32 - 756.0).hypot(y as f32 - 504.0) / 900.0).powi(3);
        for (name, (sky, note)) in [
            ("bottom", sky_of((0..6).map(|k| large(k, down)).collect()).unwrap()),
            ("corners", sky_of((0..6).map(|k| large(k, corners)).collect()).unwrap()),
        ] {
            assert_eq!((note, sky.sky_share()), (Some(AutoMaskNote::AllSky), 1.0), "{name}");
        }
    }

    #[test]
    fn one_frame_gives_a_mask_to_check() {
        let frame = view(0, 0.02, 0, false);
        let (sky, note) = sky_of(vec![frame]).unwrap();
        assert_eq!(note, Some(AutoMaskNote::FewFrames));
        let (sky_lost, ground_lost) = errors(&sky);
        assert!(sky_lost < 0.02 && ground_lost < 0.05, "{sky_lost:.3} {ground_lost:.3}");
    }

    #[test]
    fn a_moved_camera_is_noticed() {
        let planes = (0..12).map(|k| scene(k, 0.02, 6 * k)).collect();
        let (sky, note) = sky_of(planes).unwrap();
        assert_eq!(note, Some(AutoMaskNote::CameraMoved));
        // The mask fits the open frame, which comes first.
        assert!(errors(&sky).1 < 0.05);
    }

    #[test]
    fn a_camera_bumped_during_the_sequence_is_noticed() {
        // (frames before the bump, which of them is open)
        for (before, open) in [(9, 0), (9, 11), (11, 11), (3, 0), (6, 0)] {
            let mut planes: Vec<_> = (0..12).map(|k| scene(k, 0.02, if k < before { 0 } else { 25 })).collect();
            planes.swap(0, open);
            assert_eq!(sky_of(planes).unwrap().1, Some(AutoMaskNote::CameraMoved), "{before} {open}");
        }
    }

    #[test]
    fn halves_that_disagree_give_a_warning() {
        // Something large stands on the ridge in every other frame.
        let planes = (0..12)
            .map(|k| {
                let mut p = scene(k, 0.02, 0);
                for i in (0..W * H).filter(|i| k % 2 == 1 && (250..350).contains(&(i % W)) && i / W > 210) {
                    p.data[i] = 0.02 * (0.6 + 0.8 * hash(i % W / 3, i / W / 3, 1));
                }
                p
            })
            .collect();
        assert_eq!(sky_of(planes).unwrap().1, Some(AutoMaskNote::Unsure));
    }

    #[test]
    fn a_thin_strip_of_ground_is_kept() {
        let data = (0..W * H).map(|i| if i / W >= H - 5 { 0.2 } else { 1.0 }).collect();
        let p = Plane { width: W, height: H, data };
        let coarse: Vec<bool> = (0..W * H).map(|i| i / W < H - 5).collect();
        assert!(follow_edges(&p, &coarse) == coarse);
    }

    #[test]
    fn pictures_without_ground_or_sky() {
        let sky_only: Vec<_> = (0..12)
            .map(|k| {
                let mut p = scene(k, 0.02, 0);
                let row: Vec<f32> = p.data[..W * 200].to_vec();
                p.data = [row.clone(), row].concat();
                p
            })
            .collect();
        let (sky, note) = sky_of(sky_only).unwrap();
        assert_eq!(note, Some(AutoMaskNote::AllSky));
        assert!(sky.data.iter().all(|&s| s));

        let black = Plane { width: W, height: H, data: vec![0.0; W * H] };
        assert!(sky_of(vec![black]).is_err());
        let texture = (0..W * H).map(|i| 0.1 + hash(i % W / 3, i / W / 3, 1)).collect();
        assert!(sky_of(vec![Plane { width: W, height: H, data: texture }]).is_err());
        for (w, h) in [(1, 1), (3, 200), (20, 2)] {
            let _ = sky_of(vec![Plane { width: w, height: h, data: vec![0.1; w * h] }]);
        }
    }

    /// `TLSTACK_AUTO_MASK=<folder of frames>;<open index>;<out.png>`
    #[test]
    #[ignore = "needs real frames"]
    fn on_real_frames() {
        let args = std::env::var("TLSTACK_AUTO_MASK").unwrap();
        let args: Vec<&str> = args.split(';').collect();
        let paths = crate::io::discover_frames_in_dir(std::path::Path::new(args[0])).unwrap();
        let start = std::time::Instant::now();
        let found = find_sky_mask(&paths, args[1].parse().unwrap(), Orientation::IDENTITY,
            InputColorSpace::default(), &AtomicBool::new(false), |_, _| ()).unwrap();
        println!("REAL {} frames, {:?}, {:.1} s", paths.len(), found.note, start.elapsed().as_secs_f32());
        found.mask.save_png(std::path::Path::new(args[2])).unwrap();
    }

    #[test]
    fn a_small_noisy_sequence_works() {
        // Noise of 20 % of the sky, as in a small picture that is not reduced.
        let noisy = |k: usize| {
            let mut p = view(k, 0.02, 0, false);
            for (i, v) in p.data.iter_mut().enumerate() {
                let sum: f32 = (0..6).map(|n| hash(i % W, i / W, 1000 + 10 * k + n)).sum();
                *v = (*v + 0.028 * (sum - 3.0)).max(0.0);
            }
            p
        };
        for count in [1, 3, 12] {
            let (sky, note) = sky_of((0..count).map(noisy).collect()).unwrap();
            assert_eq!(note, (count < 3).then_some(AutoMaskNote::FewFrames), "{count} frames");
            let (sky_lost, ground_lost) = errors(&sky);
            assert!(sky_lost < 0.02 && ground_lost < 0.05, "{count} frames: {sky_lost:.3} {ground_lost:.3}");
        }
    }

    #[test]
    fn noise_is_not_taken_for_a_moved_camera() {
        // Rock with little contrast below a sky, in frames of the same view full of noise.
        let frame = |k: usize, shift: usize| {
            let data = (0..W * H).map(|i| {
                let (x, y) = (i % W, i / W);
                let rock = if y > 250 { 0.6 * hash((x + shift) / 8, y / 8, 1) } else { 0.3 };
                let sum: f32 = (0..6).map(|n| hash(x, y, 1000 + 10 * k + n)).sum();
                1.0 + rock + 0.35 * (sum - 3.0)
            });
            let p = Plane { width: W, height: H, data: data.collect() };
            p.without_stars()
        };
        let sky = Labels { width: W, height: H, data: (0..W * H).map(|i| i / W <= 250).collect() };
        for (step, moved) in [(0, false), (20, true)] {
            let planes: Vec<Plane> = (0..12).map(|k| frame(k, step * k)).collect();
            let median = median_plane(&planes.iter().collect::<Vec<_>>());
            assert_eq!(camera_moved(&planes, &median, &sky), moved);
        }
    }

    #[test]
    fn clouds_down_to_the_bottom_edge_are_not_ground() {
        let planes = (0..12)
            .map(|k| {
                let mut p = scene(k, 0.02, 0);
                for (i, v) in p.data.iter_mut().enumerate() {
                    let (x, y) = (i % W, i / W);
                    let cloud = ((x + 37 * k) as f32 / 14.0).sin() * (y as f32 / 9.0 + k as f32).sin();
                    *v = if y > 230 && cloud > 0.45 { 0.16 } else { 0.1 } + 0.002 * hash(x, y, 100 + k);
                }
                p
            })
            .collect();
        let (sky, note) = sky_of(planes).unwrap();
        assert_eq!((note, sky.sky_share()), (Some(AutoMaskNote::AllSky), 1.0));
    }

    #[test]
    fn frames_are_spread_and_hold_the_open_one() {
        assert_eq!(pick_frames(1, 0), [0]);
        assert_eq!(pick_frames(3, 1), [0, 1, 2]);
        let picked = pick_frames(648, 300);
        assert_eq!((picked.len(), picked[0], picked[11]), (12, 0, 647));
        assert!(picked.contains(&300));
        for total in 1..40 {
            for open in 0..total {
                let mut p = pick_frames(total, open);
                assert!(p.contains(&open));
                p.dedup();
                assert_eq!(p.len(), total.min(FRAMES), "{total} {open}");
            }
        }
    }

    #[test]
    fn bottom_is_the_bottom_on_screen() {
        let shown = scene(0, 0.02, 0);
        for turns in 0..4 {
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                let o = Orientation { rotation_quarter_turns: turns, flip_h, flip_v };
                // The file that is shown as `shown`.
                let (fw, fh) = if turns % 2 == 1 { (H, W) } else { (W, H) };
                let mut file = LinearImage::new_zeroed(fw as u32, fh as u32);
                for y in 0..H as u32 {
                    for x in 0..W as u32 {
                        let (sx, sy) = o.dst_to_src_px(x, y, fw as u32, fh as u32);
                        let i = (sy as usize * fw + sx as usize) * 3;
                        file.data[i..i + 3].fill((shown.data[y as usize * W + x as usize] * 65535.0) as u16);
                    }
                }
                let plane = Plane::reduced(&file, o);
                assert_eq!((plane.width, plane.height), (W, H));
                assert!((plane.data[W * 350 + 90] - shown.data[W * 350 + 90]).abs() < 1e-3);
                let labels = Labels {
                    width: W,
                    height: H,
                    data: (0..W * H).map(|i| !is_ground(i % W, i / W)).collect(),
                };
                let mask = labels.into_mask(o);
                assert_eq!((mask.width, mask.height), (fw as u32, fh as u32));
                let (sx, sy) = o.dst_to_src_px(520, 260, fw as u32, fh as u32);
                assert_eq!(mask.get(sx, sy), 0.0, "tree, {o:?}");
                let (sx, sy) = o.dst_to_src_px(300, 10, fw as u32, fh as u32);
                assert_eq!(mask.get(sx, sy), 1.0, "sky, {o:?}");
            }
        }
    }

    #[test]
    fn a_large_picture_is_reduced() {
        let mut img = LinearImage::new_zeroed(3100, 2000);
        img.data.fill(6553);
        let p = Plane::reduced(&img, Orientation::IDENTITY);
        assert_eq!((p.width, p.height), (1512, 975));
        assert!(p.data.iter().all(|v| (v - 0.1).abs() < 1e-4));
    }
}
