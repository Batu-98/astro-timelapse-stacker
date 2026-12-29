use crate::align::{align_stars, AlignConfig, StarTransform};
use crate::calibration::fast_median;
use crate::error::Result;
use crate::image_buf::{float_to_u16, LinearImage, SkyMask};
use crate::io::{apply_output_transfer, OutputGamma};
use crate::layered_tiff::{
    write_layered_tiff_sparse, SparseLayeredTiffLayer, SparseRgbaSpan,
};
use crate::stars::{detect_stars, Star, StarDetectConfig};
use nalgebra::Matrix3;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;

pub(crate) mod around;
mod trail;
use around::{continues, Alignments, Around, SCAN_REACH};
use trail::{extend, follows_the_ground, joined, peak, ridge_share, Line};

/// Detection sensitivity preset controlling SNR hysteresis and minimum streak length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeteorSensitivity {
    Low,
    #[default]
    Medium,
    High,
}

/// Output coordinate space for extracted meteor trail layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeteorCoordMode {
    /// Keep each meteor in its original captured sensor frame coordinates.
    #[default]
    Original,
    /// Warp every meteor layer to align with the star field of a single reference frame (Radiant composite).
    /// When `ref_frame_index` is `None`, the sequence middle frame is used automatically.
    AlignedToReference { ref_frame_index: Option<usize> },
}

/// Configuration for the bonus Meteor Trail Layered TIFF export.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeteorExportConfig {
    pub output_path: PathBuf,
    pub sensitivity: MeteorSensitivity,
    pub coord_mode: MeteorCoordMode,
}

/// Non-destructive classification label placed in the Photoshop layer name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrailClass {
    Meteor,
    PossiblePlane,
    PossibleSatellite,
}

impl TrailClass {
    pub fn label_prefix(self) -> &'static str {
        match self {
            TrailClass::Meteor => "[Meteor]",
            TrailClass::PossiblePlane => "[Plane?]",
            TrailClass::PossibleSatellite => "[Sat?]",
        }
    }
}

/// A found trail, in pixels of its frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoundTrail {
    pub frame: usize,
    pub p0: (f32, f32),
    pub p1: (f32, f32),
    pub width_px: f32,
    pub class: TrailClass,
}

/// Scan decoded frames as a run does. For tests and measurements.
#[doc(hidden)]
pub fn scan_frames(
    frames: &[LinearImage],
    sky_mask: Option<&SkyMask>,
    sensitivity: MeteorSensitivity,
) -> Vec<FoundTrail> {
    let Some(first) = frames.first() else {
        return Vec::new();
    };
    let (w, h) = (first.width, first.height);
    let align = AlignConfig::default();
    let alignments = Alignments::new(align, (w, h));
    let stars: Vec<Vec<Star>> =
        frames.iter().map(|f| detect_stars(f, sky_mask, &StarDetectConfig::default())).collect();
    let cfg = MeteorExportConfig { output_path: PathBuf::new(), sensitivity, coord_mode: MeteorCoordMode::Original };
    let mut tracker = MeteorTracker::new(cfg, align, w, h, OutputGamma::Linear, 0.0);
    for i in 0..frames.len() {
        let first = i.saturating_sub(SCAN_REACH);
        let near = &frames[first..(i + SCAN_REACH + 1).min(frames.len())];
        let between = |a: usize, b: usize| {
            let (a, b) = (first + a, first + b);
            alignments.get((a, &stars[a]), (b, &stars[b]))
        };
        let around = Around { frames: near.iter().collect(), centre: i - first, between: &between };
        tracker.scan_frame(i, "", &around, sky_mask);
    }
    tracker
        .trails
        .iter()
        .map(|t| FoundTrail { frame: t.frame_idx, p0: t.p0, p1: t.p1, width_px: t.width_px, class: t.class })
        .collect()
}

/// Summary statistics from scanning a sequence for meteor / linear sky trails.
#[derive(Clone, Debug, Default)]
pub struct MeteorReport {
    pub scanned_frames: usize,
    pub layers_written: usize,
    pub meteor_count: usize,
    pub plane_count: usize,
    pub satellite_count: usize,
    pub output_path: Option<PathBuf>,
}

impl MeteorReport {
    /// Why no layered TIFF was written.
    pub fn nothing_written(&self) -> String {
        let place = match self.meteor_count + self.plane_count + self.satellite_count {
            0 => "0 trails found".to_string(),
            n => format!("{n} trails found, none inside the saved picture"),
        };
        format!("{place} ({} frames scanned)", self.scanned_frames)
    }
}

#[derive(Clone, Copy, Debug)]
struct SensitivityParams {
    seed_sigma: f32,
    grow_sigma: f32,
    min_length_frac: f32,
    min_length_floor_px: f32,
    min_aspect: f32,
    max_perp_rms_px: f32,
}

impl MeteorSensitivity {
    fn params(self) -> SensitivityParams {
        match self {
            MeteorSensitivity::Low => SensitivityParams {
                seed_sigma: 8.0,
                grow_sigma: 4.0,
                min_length_frac: 0.014,
                min_length_floor_px: 22.0,
                min_aspect: 4.5,
                max_perp_rms_px: 4.5,
            },
            MeteorSensitivity::Medium => SensitivityParams {
                seed_sigma: 6.0,
                grow_sigma: 3.0,
                min_length_frac: 0.010,
                min_length_floor_px: 16.0,
                min_aspect: 3.8,
                max_perp_rms_px: 5.5,
            },
            MeteorSensitivity::High => SensitivityParams {
                seed_sigma: 4.5,
                grow_sigma: 2.4,
                min_length_frac: 0.007,
                min_length_floor_px: 12.0,
                min_aspect: 3.2,
                max_perp_rms_px: 6.5,
            },
        }
    }
}

/// Build a clean, meteor-free star-aligned sky background for `target` from aligned neighbor frames.
/// Pixels where all neighbors warp outside bounds or land on masked foreground fall back to `target`
/// so residual subtraction produces zero false detections along edges or horizon ridges.
pub fn build_clean_neighbor_bg(
    target: &LinearImage,
    neighbors: &[(&LinearImage, &StarTransform)],
    sky_mask: Option<&SkyMask>,
) -> LinearImage {
    if neighbors.is_empty() {
        return target.clone();
    }
    let width = target.width;
    let height = target.height;
    let effective_mask = sky_mask.filter(|m| !m.is_all_sky());

    let target_med = estimate_sky_median_rgb_local(target, effective_mask);
    let offsets: Vec<[f32; 3]> = neighbors
        .iter()
        .map(|(img, _)| {
            let m = estimate_sky_median_rgb_local(img, effective_mask);
            [target_med[0] - m[0], target_med[1] - m[1], target_med[2] - m[2]]
        })
        .collect();

    let mut out = LinearImage::new_zeroed(width, height);
    let n = neighbors.len();
    const STRIP_H: u32 = 64;
    let row_stride = (width as usize) * 3;

    out.data
        .par_chunks_mut(row_stride * (STRIP_H as usize))
        .enumerate()
        .for_each(|(strip_idx, strip_buf)| {
            let y0 = (strip_idx as u32) * STRIP_H;
            let strip_rows = (strip_buf.len() / row_stride) as u32;
            let mut rs = vec![0.0f32; n];
            let mut gs = vec![0.0f32; n];
            let mut bs = vec![0.0f32; n];

            for dy in 0..strip_rows {
                let y = y0 + dy;
                let row_off = (dy as usize) * row_stride;
                for x in 0..width {
                    let mask_a = effective_mask.map(|m| m.get(x, y)).unwrap_or(1.0);
                    let dst = row_off + (x as usize) * 3;
                    if mask_a < 0.25 {
                        let t = target.get_rgb_f32(x, y);
                        strip_buf[dst] = float_to_u16(t[0]);
                        strip_buf[dst + 1] = float_to_u16(t[1]);
                        strip_buf[dst + 2] = float_to_u16(t[2]);
                        continue;
                    }

                    let mut count = 0usize;
                    for k in 0..n {
                        if let Some(rgb) = sample_warped_sky_bilinear(
                            neighbors[k].0,
                            neighbors[k].1,
                            x as f32,
                            y as f32,
                            effective_mask,
                        ) {
                            let off = offsets[k];
                            rs[count] = (rgb[0] + off[0]).clamp(0.0, 1.0);
                            gs[count] = (rgb[1] + off[1]).clamp(0.0, 1.0);
                            bs[count] = (rgb[2] + off[2]).clamp(0.0, 1.0);
                            count += 1;
                        }
                    }

                    let rgb = if count == 0 {
                        target.get_rgb_f32(x, y)
                    } else if count == 1 {
                        [rs[0], gs[0], bs[0]]
                    } else if count == 2 {
                        // Use lower-biased blend to reject any trail that happens to fall in a neighbor
                        [rs[0].min(rs[1]), gs[0].min(gs[1]), bs[0].min(bs[1])]
                    } else {
                        [
                            fast_median(&mut rs[..count]),
                            fast_median(&mut gs[..count]),
                            fast_median(&mut bs[..count]),
                        ]
                    };
                    strip_buf[dst] = float_to_u16(rgb[0]);
                    strip_buf[dst + 1] = float_to_u16(rgb[1]);
                    strip_buf[dst + 2] = float_to_u16(rgb[2]);
                }
            }
        });

    out
}

#[inline]
fn sample_warped_sky_bilinear(
    src: &LinearImage,
    transform: &StarTransform,
    x_ref: f32,
    y_ref: f32,
    sky_mask: Option<&SkyMask>,
) -> Option<[f32; 3]> {
    let (sx, sy) = transform.map_point(x_ref, y_ref);
    let w = src.width as i32;
    let h = src.height as i32;
    if sx < 0.0 || sy < 0.0 || sx > (w - 1) as f32 || sy > (h - 1) as f32 {
        return None;
    }
    if let Some(mask) = sky_mask {
        if mask.sample_bilinear(sx, sy) < 0.45 {
            return None;
        }
    }
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let x1 = (x0 + 1).min((w - 1) as usize);
    let y1 = (y0 + 1).min((h - 1) as usize);
    let fx = sx - x0 as f32;
    let fy = sy - y0 as f32;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let wu = w as usize;
    let i00 = (y0 * wu + x0) * 3;
    let i10 = (y0 * wu + x1) * 3;
    let i01 = (y1 * wu + x0) * 3;
    let i11 = (y1 * wu + x1) * 3;
    const INV: f32 = 1.0 / 65535.0;
    Some([
        ((src.data[i00] as f32 * w00
            + src.data[i10] as f32 * w10
            + src.data[i01] as f32 * w01
            + src.data[i11] as f32 * w11)
            * INV)
            .clamp(0.0, 1.0),
        ((src.data[i00 + 1] as f32 * w00
            + src.data[i10 + 1] as f32 * w10
            + src.data[i01 + 1] as f32 * w01
            + src.data[i11 + 1] as f32 * w11)
            * INV)
            .clamp(0.0, 1.0),
        ((src.data[i00 + 2] as f32 * w00
            + src.data[i10 + 2] as f32 * w10
            + src.data[i01 + 2] as f32 * w01
            + src.data[i11 + 2] as f32 * w11)
            * INV)
            .clamp(0.0, 1.0),
    ])
}

#[derive(Clone, Debug)]
struct DetectedTrail {
    frame_idx: usize,
    frame_name: String,
    p0: (f32, f32),
    p1: (f32, f32),
    dir: (f32, f32),
    length_px: f32,
    width_px: f32,
    has_strobe: bool,
    is_uniform: bool,
    touches_border: bool,
    class: TrailClass,
    /// Tight cropped bounding box in `frame_idx` pixel space: `(left, top, width, height)`.
    left: u32,
    top: u32,
    patch_w: u32,
    patch_h: u32,
    /// Sparse non-transparent runs of linear straight `[R, G, B, A]` (`0..=65535`), sorted by `(y_rel, x_rel)`.
    spans: Vec<SparseRgbaSpan>,
}

struct ResidualMap {
    ds_w: u32,
    ds_h: u32,
    scale: u32,
    /// Downsampled positive residual after 3x3 dilation of clean_bg.
    ds_vals: Vec<f32>,
    /// Empirical 1-pixel sky difference noise sigma in full-res luminance units.
    sigma: f32,
    /// Additive RGB offset matching `clean_bg` median to `frame` median (`clean_bg_med - frame_med`).
    rgb_offset: [f32; 3],
}

/// Stateful meteor tracker invoked during `process_sequence_with_masters` to extract
/// cropped meteor patches frame-by-frame in bounded RAM, run sequence-wide temporal classification,
/// optionally warp patches to a single reference star frame, and write the final Layered TIFF.
pub struct MeteorTracker {
    cfg: MeteorExportConfig,
    align_cfg: AlignConfig,
    width: u32,
    height: u32,
    gamma: OutputGamma,
    exposure_stops: f32,
    /// Output orientation applied to the written layers so they register with the oriented export.
    orientation: crate::transform::Orientation,
    /// Part of the oriented canvas that is written; the search covers the whole frame.
    crop: Option<crate::crop::PxRect>,
    trails: Vec<DetectedTrail>,
    frame_stars: BTreeMap<usize, Vec<Star>>,
    scanned_frames: usize,
}

impl MeteorTracker {
    pub fn new(
        cfg: MeteorExportConfig,
        align_cfg: AlignConfig,
        width: u32,
        height: u32,
        gamma: OutputGamma,
        exposure_stops: f32,
    ) -> Self {
        Self {
            cfg,
            align_cfg,
            width,
            height,
            gamma,
            exposure_stops,
            orientation: crate::transform::Orientation::IDENTITY,
            crop: None,
            trails: Vec::new(),
            frame_stars: BTreeMap::new(),
            scanned_frames: 0,
        }
    }

    /// Write the layers in the given output orientation (detection still runs in source space).
    pub fn with_orientation(mut self, orientation: crate::transform::Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Write only this part of the oriented canvas, like the cropped export.
    pub fn with_crop(mut self, crop: Option<crate::crop::PxRect>) -> Self {
        self.crop = crop;
        self
    }

    /// Record detected stars for `frame_idx` when Radiant alignment (`AlignedToReference`) is enabled.
    pub fn record_frame_stars(&mut self, frame_idx: usize, stars: &[Star]) {
        if matches!(self.cfg.coord_mode, MeteorCoordMode::AlignedToReference { .. }) {
            self.frame_stars
                .entry(frame_idx)
                .or_insert_with(|| stars.to_vec());
        }
    }

    /// Scans the middle frame of `around` against the others.
    pub(crate) fn scan_frame(&mut self, frame_idx: usize, frame_name: &str, around: &Around, sky_mask: Option<&SkyMask>) {
        let to: Vec<_> = (0..around.frames.len())
            .filter(|&k| k != around.centre)
            .filter_map(|k| Some((around.frames[k], (around.between)(around.centre, k)?)))
            .collect();
        if to.is_empty() {
            return;
        }
        let neighbors: Vec<_> = to.iter().map(|(img, tf)| (*img, &**tf)).collect();
        let frame = around.frames[around.centre];
        let clean_bg = build_clean_neighbor_bg(frame, &neighbors, sky_mask);
        let first = self.trails.len();
        self.scan_against(frame_idx, frame_name, frame, &clean_bg, sky_mask);
        let mask = sky_mask.filter(|m| !m.is_all_sky());
        for trail in &mut self.trails[first..] {
            let line = Line { p0: trail.p0, p1: trail.p1 };
            trail.class = if trail.has_strobe {
                TrailClass::PossiblePlane
            } else if !continues(around, line, trail.width_px, mask) {
                TrailClass::Meteor
            } else if trail.width_px > 9.0 {
                TrailClass::PossiblePlane
            } else {
                TrailClass::PossibleSatellite
            };
        }
    }

    /// Scan a single frame against its star-aligned clean sky background (`clean_bg`),
    /// extracting cropped linear RGBA patches only if linear trails are detected.
    pub fn scan_against(
        &mut self,
        frame_idx: usize,
        frame_name: &str,
        frame: &LinearImage,
        clean_bg: &LinearImage,
        sky_mask: Option<&SkyMask>,
    ) {
        self.scanned_frames += 1;
        let effective_mask = sky_mask.filter(|m| !m.is_all_sky());
        let res = compute_residual_map(frame, clean_bg, effective_mask);
        let sens = self.cfg.sensitivity.params();
        let candidates = detect_trail_candidates(&res, self.width, self.height, sens);

        let reach = (self.width.max(self.height) as f32 * 0.002).max(8.0);
        let light = |x: f32, y: f32| light_above(frame, clean_bg, effective_mask, &res, x, y);
        let mut trails: Vec<TrailCandidate> = Vec::new();
        for mut cand in candidates {
            let line = Line { p0: cand.p0, p1: cand.p1 };
            if effective_mask.is_some_and(|m| follows_the_ground(line, m, reach))
                || is_cloud(&light, line, cand.width_px, res.sigma)
            {
                continue;
            }
            cand.set_line(extend(&light, line, cand.width_px));
            // Pieces of one trail lie on each other once they are whole.
            while let Some((i, whole)) = trails.iter().enumerate().find_map(|(i, t)| {
                let apart = (t.width_px.max(cand.width_px) / 2.0).max(2.0);
                Some((i, joined(t.line(), cand.line(), apart)?))
            }) {
                let other = trails.swap_remove(i);
                cand.width_px = cand.width_px.max(other.width_px);
                cand.set_line(whole);
            }
            trails.push(cand);
        }

        for mut cand in trails {
            analyze_longitudinal_profile(frame, clean_bg, effective_mask, &res, &mut cand);
            let patch = extract_cropped_rgba_patch(
                frame,
                clean_bg,
                effective_mask,
                &res,
                cand.p0,
                cand.p1,
                cand.width_px,
            );
            let Some((left, top, patch_w, patch_h, spans)) = patch else {
                continue;
            };

            let initial_class = if cand.has_strobe {
                TrailClass::PossiblePlane
            } else if cand.is_uniform && cand.touches_border {
                TrailClass::PossibleSatellite
            } else {
                TrailClass::Meteor
            };

            self.trails.push(DetectedTrail {
                frame_idx,
                frame_name: frame_name.to_string(),
                p0: cand.p0,
                p1: cand.p1,
                dir: cand.dir,
                length_px: cand.length_px,
                width_px: cand.width_px,
                has_strobe: cand.has_strobe,
                is_uniform: cand.is_uniform,
                touches_border: cand.touches_border,
                class: initial_class,
                left,
                top,
                patch_w,
                patch_h,
                spans,
            });
        }
    }

    /// Classify multi-frame moving aircraft/satellite trails without deleting them,
    /// optionally warp layers to a single reference star frame, and write the Layered TIFF.
    pub fn finalize(mut self, total_frames: usize) -> Result<MeteorReport> {
        if self.trails.is_empty() {
            return Ok(MeteorReport {
                scanned_frames: self.scanned_frames,
                layers_written: 0,
                meteor_count: 0,
                plane_count: 0,
                satellite_count: 0,
                output_path: None,
            });
        }

        // 1. Sequence-level temporal persistence classification (non-destructive)
        classify_temporal_persistence(&mut self.trails, self.width, self.height);

        // 2. Build anchor frame star transforms if Radiant alignment is active
        let anchor_transforms: BTreeMap<usize, StarTransform> = match self.cfg.coord_mode {
            MeteorCoordMode::Original => BTreeMap::new(),
            MeteorCoordMode::AlignedToReference { ref_frame_index } => {
                let anchor_idx = ref_frame_index
                    .unwrap_or(total_frames / 2)
                    .min(total_frames.saturating_sub(1));
                let unique_frames: Vec<usize> = self
                    .trails
                    .iter()
                    .map(|t| t.frame_idx)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                build_anchor_transforms(
                    anchor_idx,
                    &unique_frames,
                    &self.frame_stars,
                    self.width,
                    self.height,
                    &self.align_cfg,
                )
            }
        };

        // 3. Group trails by `(frame_idx, TrailClass)` so meteors & planes in the same frame stay separate layers
        let mut grouped: BTreeMap<(usize, TrailClass), Vec<&DetectedTrail>> = BTreeMap::new();
        for trail in &self.trails {
            grouped
                .entry((trail.frame_idx, trail.class))
                .or_default()
                .push(trail);
        }

        let gain = 2.0f32.powf(self.exposure_stops);
        let mut tiff_layers = Vec::with_capacity(grouped.len());
        let mut meteor_count = 0usize;
        let mut plane_count = 0usize;
        let mut satellite_count = 0usize;

        for ((frame_idx, class), group) in grouped {
            match class {
                TrailClass::Meteor => meteor_count += group.len(),
                TrailClass::PossiblePlane => plane_count += group.len(),
                TrailClass::PossibleSatellite => satellite_count += group.len(),
            }

            let base_name = strip_ext(&group[0].frame_name);
            let layer_name = format!("{} {}", class.label_prefix(), base_name);

            let tf = anchor_transforms.get(&frame_idx);
            if let Some(built) = merge_group_into_layer(
                &group,
                tf,
                self.width,
                self.height,
                self.gamma,
                gain,
                layer_name,
            ) {
                tiff_layers.push(built);
            }
        }

        let (mut canvas_w, mut canvas_h) = self.orientation.output_dimensions(self.width, self.height);
        if !self.orientation.is_identity() {
            tiff_layers = tiff_layers
                .iter()
                .map(|l| l.oriented(self.orientation, self.width, self.height))
                .filter(|l| !l.spans.is_empty())
                .collect();
        }
        if let Some(part) = self.crop {
            tiff_layers = tiff_layers.iter().filter_map(|l| l.cut(part)).collect();
            (canvas_w, canvas_h) = (part.w, part.h);
        }

        if tiff_layers.is_empty() {
            return Ok(MeteorReport {
                scanned_frames: self.scanned_frames,
                layers_written: 0,
                meteor_count,
                plane_count,
                satellite_count,
                output_path: None,
            });
        }

        write_layered_tiff_sparse(&self.cfg.output_path, canvas_w, canvas_h, &tiff_layers)?;
        Ok(MeteorReport {
            scanned_frames: self.scanned_frames,
            layers_written: tiff_layers.len(),
            meteor_count,
            plane_count,
            satellite_count,
            output_path: Some(self.cfg.output_path),
        })
    }
}

fn strip_ext(name: &str) -> &str {
    match name.rfind('.') {
        Some(idx) if idx > 0 => &name[..idx],
        _ => name,
    }
}

fn estimate_sky_median_rgb_local(img: &LinearImage, mask: Option<&SkyMask>) -> [f32; 3] {
    let n_pix = img.pixel_count();
    let step = (n_pix / 8192).max(1);
    let mut rs = Vec::with_capacity(8192);
    let mut gs = Vec::with_capacity(8192);
    let mut bs = Vec::with_capacity(8192);
    const INV: f32 = 1.0 / 65535.0;

    for i in (0..n_pix).step_by(step) {
        if let Some(m) = mask {
            if m.alpha[i] < 0.7 {
                continue;
            }
        }
        let base = i * 3;
        rs.push(img.data[base] as f32 * INV);
        gs.push(img.data[base + 1] as f32 * INV);
        bs.push(img.data[base + 2] as f32 * INV);
    }
    if rs.is_empty() {
        return [0.0, 0.0, 0.0];
    }
    [
        fast_median(&mut rs),
        fast_median(&mut gs),
        fast_median(&mut bs),
    ]
}

fn compute_residual_map(
    frame: &LinearImage,
    clean_bg: &LinearImage,
    mask: Option<&SkyMask>,
) -> ResidualMap {
    let w = frame.width;
    let h = frame.height;
    let frame_med = estimate_sky_median_rgb_local(frame, mask);
    let bg_med = estimate_sky_median_rgb_local(clean_bg, mask);
    let rgb_offset = [
        bg_med[0] - frame_med[0],
        bg_med[1] - frame_med[1],
        bg_med[2] - frame_med[2],
    ];
    let luma_offset = 0.2126 * rgb_offset[0] + 0.7152 * rgb_offset[1] + 0.0722 * rgb_offset[2];

    let n_pix = (w as usize) * (h as usize);
    const INV: f32 = 1.0 / 65535.0;
    let mut frame_luma = vec![0.0f32; n_pix];
    let mut bg_luma = vec![0.0f32; n_pix];

    frame_luma
        .par_iter_mut()
        .zip(bg_luma.par_iter_mut())
        .enumerate()
        .for_each(|(i, (fl, bl))| {
            let base = i * 3;
            let fr = frame.data[base] as f32 * INV;
            let fg = frame.data[base + 1] as f32 * INV;
            let fb = frame.data[base + 2] as f32 * INV;
            *fl = 0.2126 * fr + 0.7152 * fg + 0.0722 * fb + luma_offset;

            let br = clean_bg.data[base] as f32 * INV;
            let bg = clean_bg.data[base + 1] as f32 * INV;
            let bb = clean_bg.data[base + 2] as f32 * INV;
            *bl = 0.2126 * br + 0.7152 * bg + 0.0722 * bb;
        });

    // Estimate empirical un-dilated sky difference sigma via MAD
    let step = (n_pix / 32768).max(1);
    let mut diffs = Vec::with_capacity(32768);
    for i in (0..n_pix).step_by(step) {
        if let Some(m) = mask {
            if m.alpha[i] < 0.7 {
                continue;
            }
        }
        diffs.push((frame_luma[i] - bg_luma[i]).abs());
    }
    let sigma = if diffs.is_empty() {
        0.0025
    } else {
        (1.4826 * fast_median(&mut diffs)).max(0.0025)
    };

    // 3x3 morphological dilation of bg_luma and 2x max-pool when width >= 2000
    let scale = if w >= 2000 { 2 } else { 1 };
    let ds_w = w.div_ceil(scale);
    let ds_h = h.div_ceil(scale);
    let w_usize = w as usize;
    let h_usize = h as usize;

    let mut ds_vals = vec![0.0f32; (ds_w as usize) * (ds_h as usize)];
    ds_vals
        .par_chunks_mut(ds_w as usize)
        .enumerate()
        .for_each(|(dy, row_out)| {
            let y_start = dy * (scale as usize);
            let y_end = ((dy + 1) * (scale as usize)).min(h_usize);
            for (dx, out_cell) in row_out.iter_mut().enumerate().take(ds_w as usize) {
                let x_start = dx * (scale as usize);
                let x_end = ((dx + 1) * (scale as usize)).min(w_usize);
                let mut block_max = 0.0f32;
                for y in y_start..y_end {
                    if y < 2 || y + 2 >= h_usize {
                        continue;
                    }
                    let r_prev = (y - 1) * w_usize;
                    let r_cur = y * w_usize;
                    let r_next = (y + 1) * w_usize;
                    for x in x_start..x_end {
                        if x < 2 || x + 2 >= w_usize {
                            continue;
                        }
                        if let Some(m) = mask {
                            if m.alpha[r_cur + x] < 0.55 {
                                continue;
                            }
                        }
                        let dil = bg_luma[r_prev + x - 1]
                            .max(bg_luma[r_prev + x])
                            .max(bg_luma[r_prev + x + 1])
                            .max(bg_luma[r_cur + x - 1])
                            .max(bg_luma[r_cur + x])
                            .max(bg_luma[r_cur + x + 1])
                            .max(bg_luma[r_next + x - 1])
                            .max(bg_luma[r_next + x])
                            .max(bg_luma[r_next + x + 1]);
                        let res = frame_luma[r_cur + x] - dil;
                        if res > block_max {
                            block_max = res;
                        }
                    }
                }
                *out_cell = block_max;
            }
        });

    ResidualMap {
        ds_w,
        ds_h,
        scale,
        ds_vals,
        sigma,
        rgb_offset,
    }
}

struct TrailCandidate {
    p0: (f32, f32),
    p1: (f32, f32),
    dir: (f32, f32),
    length_px: f32,
    width_px: f32,
    pixels: Vec<(f32, f32, f32)>,
    has_strobe: bool,
    is_uniform: bool,
    touches_border: bool,
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Luminance of `frame` above the clean background, between the pixels; `None` outside the frame or
/// the sky.
fn light_above(
    frame: &LinearImage,
    clean_bg: &LinearImage,
    mask: Option<&SkyMask>,
    res: &ResidualMap,
    x: f32,
    y: f32,
) -> Option<f32> {
    if !(x >= 0.0 && y >= 0.0 && x < (frame.width - 1) as f32 && y < (frame.height - 1) as f32) {
        return None;
    }
    let (x0, y0) = (x as u32, y as u32);
    if mask.is_some_and(|m| m.get(x0, y0) < 0.5) {
        return None;
    }
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x, y| luma(frame.get_rgb_f32(x, y)) - luma(clean_bg.get_rgb_f32(x, y));
    let row = |y| at(x0, y) * (1.0 - fx) + at(x0 + 1, y) * fx;
    Some(row(y0) * (1.0 - fy) + row(y0 + 1) * fy + luma(res.rgb_offset))
}

/// Whether the trail is the edge of a cloud, or a band of cloud: wide, and faint for its width.
fn is_cloud(light: &trail::Sample, line: Line, width_px: f32, noise: f32) -> bool {
    ridge_share(light, line, width_px) < 0.6 || (width_px > 5.0 && peak(light, line, width_px) < 30.0 * noise)
}

impl TrailCandidate {
    fn line(&self) -> Line {
        Line { p0: self.p0, p1: self.p1 }
    }

    fn set_line(&mut self, line: Line) {
        (self.p0, self.p1, self.dir, self.length_px) = (line.p0, line.p1, line.dir(), line.length());
    }

    fn midpoint(&self) -> (f32, f32) {
        (0.5 * (self.p0.0 + self.p1.0), 0.5 * (self.p0.1 + self.p1.1))
    }

    /// Share of the length where the trail has pixels, in steps of 4 px.
    fn filled_share(&self) -> f32 {
        let mut filled = vec![false; (self.length_px / 4.0) as usize + 1];
        for &(x, y, _) in &self.pixels {
            let t = (x - self.p0.0) * self.dir.0 + (y - self.p0.1) * self.dir.1;
            let step = ((t / 4.0).max(0.0) as usize).min(filled.len() - 1);
            filled[step] = true;
        }
        filled.iter().filter(|&&f| f).count() as f32 / filled.len() as f32
    }
}

fn fit_line_from_weighted_pixels(pixels: &[(f32, f32, f32)]) -> Option<TrailCandidate> {
    if pixels.is_empty() {
        return None;
    }
    let mut sum_w = 0.0f64;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    for &(x, y, w) in pixels {
        let wf = w.max(1e-5) as f64;
        sum_w += wf;
        sum_x += (x as f64) * wf;
        sum_y += (y as f64) * wf;
    }
    let cx = sum_x / sum_w;
    let cy = sum_y / sum_w;

    let mut sxx = 0.0f64;
    let mut syy = 0.0f64;
    let mut sxy = 0.0f64;
    for &(x, y, w) in pixels {
        let wf = w.max(1e-5) as f64;
        let dx = x as f64 - cx;
        let dy = y as f64 - cy;
        sxx += wf * dx * dx;
        syy += wf * dy * dy;
        sxy += wf * dx * dy;
    }

    // Major eigenvector of 2x2 symmetric covariance matrix
    let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let ux = theta.cos() as f32;
    let uy = theta.sin() as f32;

    let mut min_t = f32::INFINITY;
    let mut max_t = f32::NEG_INFINITY;
    let mut perp_sq_sum = 0.0f64;
    for &(x, y, w) in pixels {
        let dx = x - cx as f32;
        let dy = y - cy as f32;
        let t = dx * ux + dy * uy;
        let perp = (-dx * uy + dy * ux) as f64;
        min_t = min_t.min(t);
        max_t = max_t.max(t);
        perp_sq_sum += (w.max(1e-5) as f64) * perp * perp;
    }

    let length_px = (max_t - min_t).max(0.0);
    let perp_rms = (perp_sq_sum / sum_w).sqrt() as f32;
    let width_px = (2.4 * perp_rms).max(2.0);
    let p0 = (cx as f32 + min_t * ux, cy as f32 + min_t * uy);
    let p1 = (cx as f32 + max_t * ux, cy as f32 + max_t * uy);

    Some(TrailCandidate {
        p0,
        p1,
        dir: (ux, uy),
        length_px,
        width_px,
        pixels: pixels.to_vec(),
        has_strobe: false,
        is_uniform: false,
        touches_border: false,
    })
}

fn point_to_line_dist(pt: (f32, f32), origin: (f32, f32), dir: (f32, f32)) -> f32 {
    let dx = pt.0 - origin.0;
    let dy = pt.1 - origin.1;
    (-dx * dir.1 + dy * dir.0).abs()
}

fn segment_endpoint_gap(a0: (f32, f32), a1: (f32, f32), b0: (f32, f32), b1: (f32, f32)) -> f32 {
    let d = |p: (f32, f32), q: (f32, f32)| (p.0 - q.0).hypot(p.1 - q.1);
    d(a0, b0)
        .min(d(a0, b1))
        .min(d(a1, b0))
        .min(d(a1, b1))
}

fn detect_trail_candidates(
    res: &ResidualMap,
    full_w: u32,
    full_h: u32,
    sens: SensitivityParams,
) -> Vec<TrailCandidate> {
    let ds_w = res.ds_w as usize;
    let ds_h = res.ds_h as usize;
    let seed_thresh = sens.seed_sigma * res.sigma;
    let grow_thresh = sens.grow_sigma * res.sigma;
    let min_area = if res.scale >= 2 { 5usize } else { 10usize };
    let max_dim = full_w.max(full_h) as f32;
    let min_length_px = (max_dim * sens.min_length_frac).max(sens.min_length_floor_px);

    let mut visited = vec![false; ds_w * ds_h];
    let mut queue = VecDeque::new();
    let mut raw_segments: Vec<TrailCandidate> = Vec::new();
    let half_scale = 0.5 * (res.scale as f32 - 1.0);

    for sy in 0..ds_h {
        for sx in 0..ds_w {
            let start_idx = sy * ds_w + sx;
            if visited[start_idx] || res.ds_vals[start_idx] < seed_thresh {
                continue;
            }
            visited[start_idx] = true;
            queue.push_back((sx, sy));
            let mut comp_pixels = Vec::new();
            let mut max_val = 0.0f32;

            while let Some((cx, cy)) = queue.pop_front() {
                let idx = cy * ds_w + cx;
                let v = res.ds_vals[idx];
                max_val = max_val.max(v);
                comp_pixels.push((
                    cx as f32 * res.scale as f32 + half_scale,
                    cy as f32 * res.scale as f32 + half_scale,
                    v,
                ));

                for oy in -1isize..=1 {
                    let ny = cy as isize + oy;
                    if ny < 0 || ny >= ds_h as isize {
                        continue;
                    }
                    for ox in -1isize..=1 {
                        if ox == 0 && oy == 0 {
                            continue;
                        }
                        let nx = cx as isize + ox;
                        if nx < 0 || nx >= ds_w as isize {
                            continue;
                        }
                        let nidx = (ny as usize) * ds_w + (nx as usize);
                        if !visited[nidx] && res.ds_vals[nidx] >= grow_thresh {
                            visited[nidx] = true;
                            queue.push_back((nx as usize, ny as usize));
                        }
                    }
                }
            }

            if comp_pixels.len() < min_area || max_val < seed_thresh {
                continue;
            }
            if let Some(cand) = fit_line_from_weighted_pixels(&comp_pixels) {
                // Keep small collinear fragments down to min_length_px * 0.25 for merging
                if cand.length_px >= (min_length_px * 0.22).max(6.0)
                    && cand.length_px / cand.width_px >= 1.8
                {
                    raw_segments.push(cand);
                }
            }
        }
    }

    // Cap raw segments before merging to guarantee bounded worst-case runtime (e.g. moonlit clouds)
    const MAX_RAW_SEGMENTS: usize = 256;
    if raw_segments.len() > MAX_RAW_SEGMENTS {
        raw_segments.sort_by(|a, b| {
            let fa: f32 = a.pixels.iter().map(|p| p.2).sum();
            let fb: f32 = b.pixels.iter().map(|p| p.2).sum();
            fb.total_cmp(&fa)
        });
        raw_segments.truncate(MAX_RAW_SEGMENTS);
    }

    // Final strict geometric filtering against stars, hot pixels, and diffuse clouds
    let max_width_px = (max_dim * 0.015).max(28.0);
    let is_trail = |c: &TrailCandidate| {
        c.length_px >= min_length_px
            && (c.length_px / c.width_px.max(1.0)) >= sens.min_aspect
            && c.width_px / 2.4 <= sens.max_perp_rms_px
            && c.width_px <= max_width_px
    };
    // The ragged edge of trees and hills leaves many short pieces that line up by chance when they
    // are tried again, so a second try has to give a long, thin and mostly unbroken line.
    let is_clear_trail = |c: &TrailCandidate| {
        is_trail(c)
            && c.length_px >= 2.0 * min_length_px
            && c.width_px / 2.4 <= 0.5 * sens.max_perp_rms_px
            && c.filled_share() >= 0.4
    };
    let max_perp_offset = (max_dim * 0.008).max(8.0);
    let max_gap = (max_dim * 0.04).max(45.0);
    let mut trails = Vec::new();
    let mut left_over: Vec<LeftOver> = cluster_collinear(raw_segments, max_perp_offset, max_gap)
        .into_iter()
        .map(|cluster| take_trail(cluster, &is_trail, &mut trails))
        .collect();
    // Trails side by side landed in one cluster: try again with less room beside the line.
    let mut offset = 0.5 * max_perp_offset;
    while offset > MIN_PERP_OFFSET {
        let mut next = Vec::new();
        for LeftOver { pieces, tried } in left_over {
            let count = pieces.len();
            for cluster in cluster_collinear(pieces, offset, max_gap) {
                // The same pieces would give the same line again.
                next.push(if tried && cluster.len() == count {
                    LeftOver { pieces: cluster, tried }
                } else {
                    take_trail(cluster, &is_clear_trail, &mut trails)
                });
            }
        }
        left_over = next;
        offset *= 0.5;
    }
    trails
}

/// Below this the offset is no more than the width of a thin trail.
const MIN_PERP_OFFSET: f32 = 0.75;

/// Pieces that no patch shows yet.
struct LeftOver {
    pieces: Vec<TrailCandidate>,
    /// Exactly these pieces were already joined to one line.
    tried: bool,
}

/// Joins `pieces` to one line and adds it to `trails` when `accept` says it is a trail. All pieces
/// are left over when it is none, otherwise those that reach out of the patch of the line.
fn take_trail(
    mut pieces: Vec<TrailCandidate>,
    accept: &impl Fn(&TrailCandidate) -> bool,
    trails: &mut Vec<TrailCandidate>,
) -> LeftOver {
    let count = pieces.len();
    if count == 1 {
        if accept(&pieces[0]) {
            trails.append(&mut pieces);
        }
        return LeftOver { pieces, tried: true };
    }
    let pixels: Vec<_> = pieces.iter().flat_map(|m| m.pixels.iter().copied()).collect();
    if let Some(joined) = fit_line_from_weighted_pixels(&pixels).filter(|c| accept(c)) {
        let reach = patch_core_radius(joined.width_px);
        pieces.retain(|m| {
            [m.p0, m.p1].iter().any(|&end| point_to_line_dist(end, joined.p0, joined.dir) > reach)
        });
        trails.push(joined);
    }
    let tried = pieces.len() == count;
    LeftOver { pieces, tried }
}

/// Groups segments that continue each other: same direction, at most `max_perp_offset` beside and
/// `max_gap` apart. O(n^2) Union-Find.
fn cluster_collinear(
    segments: Vec<TrailCandidate>,
    max_perp_offset: f32,
    max_gap: f32,
) -> Vec<Vec<TrailCandidate>> {
    let angle_cos_thresh = (10.0f32).to_radians().cos();
    let seg_cnt = segments.len();
    let mut parent: Vec<usize> = (0..seg_cnt).collect();
    fn find_root(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for i in 0..seg_cnt {
        for j in (i + 1)..seg_cnt {
            let ri = find_root(&mut parent, i);
            let rj = find_root(&mut parent, j);
            if ri == rj {
                continue;
            }
            let a = &segments[i];
            let b = &segments[j];
            let dot = (a.dir.0 * b.dir.0 + a.dir.1 * b.dir.1).abs();
            if dot < angle_cos_thresh {
                continue;
            }
            let perp_a = point_to_line_dist(b.midpoint(), a.midpoint(), a.dir);
            let perp_b = point_to_line_dist(a.midpoint(), b.midpoint(), b.dir);
            if perp_a > max_perp_offset || perp_b > max_perp_offset {
                continue;
            }
            let gap = segment_endpoint_gap(a.p0, a.p1, b.p0, b.p1);
            if gap <= max_gap {
                parent[rj] = ri;
            }
        }
    }

    let mut clusters: BTreeMap<usize, Vec<TrailCandidate>> = BTreeMap::new();
    for (i, seg) in segments.into_iter().enumerate() {
        let root = find_root(&mut parent, i);
        clusters.entry(root).or_default().push(seg);
    }
    clusters.into_values().collect()
}

fn analyze_longitudinal_profile(
    frame: &LinearImage,
    clean_bg: &LinearImage,
    mask: Option<&SkyMask>,
    res: &ResidualMap,
    cand: &mut TrailCandidate,
) {
    let w = frame.width as i32;
    let h = frame.height as i32;
    let margin = 12.0;
    let near_edge = |p: (f32, f32)| -> bool {
        if p.0 < margin || p.1 < margin || p.0 > (w as f32 - margin) || p.1 > (h as f32 - margin) {
            return true;
        }
        if let Some(m) = mask {
            let ix = p.0.round().clamp(0.0, (w - 1) as f32) as u32;
            let iy = p.1.round().clamp(0.0, (h - 1) as f32) as u32;
            if m.get(ix, iy) < 0.7 {
                return true;
            }
        }
        false
    };
    cand.touches_border = near_edge(cand.p0) || near_edge(cand.p1);

    let bins = (cand.length_px.round() as usize).clamp(32, 200);
    let mut profile = vec![0.0f32; bins];
    let perp = (-cand.dir.1, cand.dir.0);
    let luma_offset =
        0.2126 * res.rgb_offset[0] + 0.7152 * res.rgb_offset[1] + 0.0722 * res.rgb_offset[2];

    for (bi, slot) in profile.iter_mut().enumerate() {
        let t = (bi as f32 + 0.5) / bins as f32;
        let bx = cand.p0.0 + (cand.p1.0 - cand.p0.0) * t;
        let by = cand.p0.1 + (cand.p1.1 - cand.p0.1) * t;
        let mut local_max = 0.0f32;
        for off in -3..=3 {
            let sx = (bx + perp.0 * off as f32).round() as i32;
            let sy = (by + perp.1 * off as f32).round() as i32;
            if sx < 0 || sy < 0 || sx >= w || sy >= h {
                continue;
            }
            let ux = sx as u32;
            let uy = sy as u32;
            let fr = frame.get_rgb_f32(ux, uy);
            let bg = clean_bg.get_rgb_f32(ux, uy);
            let fl = 0.2126 * fr[0] + 0.7152 * fr[1] + 0.0722 * fr[2] + luma_offset;
            let bl = 0.2126 * bg[0] + 0.7152 * bg[1] + 0.0722 * bg[2];
            local_max = local_max.max((fl - bl).max(0.0));
        }
        *slot = local_max;
    }

    cand.has_strobe |= blinks(&profile, res.sigma);

    // Measure interior uniformity (satellites are flat; meteors flare and taper at endpoints)
    let lo_idx = (bins as f32 * 0.15) as usize;
    let hi_idx = (bins as f32 * 0.85) as usize;
    if hi_idx > lo_idx + 4 {
        let mut interior = profile[lo_idx..hi_idx].to_vec();
        interior.sort_unstable_by(|a, b| a.total_cmp(b));
        let p25 = interior[interior.len() / 4];
        let p50 = interior[interior.len() / 2];
        let p75 = interior[(interior.len() * 3) / 4].max(1e-6);
        let ends_bright = profile[0..lo_idx.max(1)]
            .iter()
            .chain(profile[hi_idx..].iter())
            .filter(|&&v| v >= 0.45 * p50)
            .count()
            >= ((lo_idx + (bins - hi_idx)) / 2);
        if p25 / p75 >= 0.68 && ends_bright {
            cand.is_uniform = true;
        }
    }
}

/// Whether the light along a trail flashes at regular intervals, like that of an aircraft.
fn blinks(profile: &[f32], noise: f32) -> bool {
    // One bright pixel of noise is no flash.
    let around = |i: usize| &profile[i.saturating_sub(1)..(i + 2).min(profile.len())];
    let profile: Vec<f32> =
        (0..profile.len()).map(|i| around(i).iter().sum::<f32>() / around(i).len() as f32).collect();
    let global_max = profile.iter().copied().fold(0.0f32, f32::max);
    let min_peak_height = (noise * 5.0).max(global_max * 0.25);
    let mut peak_positions = Vec::new();
    for i in 2..profile.len() - 2 {
        let v = profile[i];
        if v >= min_peak_height
            && v > profile[i - 1]
            && v >= profile[i + 1]
            && v > profile[i - 2]
            && v >= profile[i + 2]
        {
            if let Some(&last_i) = peak_positions.last() {
                // Ensure a deep valley between strobe flashes
                let valley = profile[last_i..=i]
                    .iter()
                    .copied()
                    .fold(f32::INFINITY, f32::min);
                if valley < 0.55 * v.min(profile[last_i]) && (i - last_i) >= 3 {
                    peak_positions.push(i);
                }
            } else {
                peak_positions.push(i);
            }
        }
    }
    if peak_positions.len() >= 3 {
        let intervals: Vec<f32> = peak_positions
            .windows(2)
            .map(|w| (w[1] - w[0]) as f32)
            .collect();
        let mean_iv = intervals.iter().sum::<f32>() / intervals.len() as f32;
        let var_iv = intervals
            .iter()
            .map(|&v| (v - mean_iv).powi(2))
            .sum::<f32>()
            / intervals.len() as f32;
        let cv = var_iv.sqrt() / mean_iv.max(1e-3);
        // Behind clouds a trail also gets dark in places, but a flash is short for its distance to the next.
        let is_short = |&at: &usize| {
            let bright = |v: &&f32| **v >= 0.55 * profile[at];
            let len = profile[at..].iter().take_while(bright).count()
                + profile[..at].iter().rev().take_while(bright).count();
            len as f32 <= 0.5 * mean_iv
        };
        return cv < 0.38 && peak_positions.iter().all(is_short);
    }
    false
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len2 = abx * abx + aby * aby;
    if len2 < 1e-6 {
        return (px - a.0).hypot(py - a.1);
    }
    let t = (((px - a.0) * abx + (py - a.1) * aby) / len2).clamp(0.0, 1.0);
    let qx = a.0 + t * abx;
    let qy = a.1 + t * aby;
    (px - qx).hypot(py - qy)
}

/// Distance from the line up to which a patch shows a trail of this width in full.
fn patch_core_radius(width_px: f32) -> f32 {
    (width_px * 1.3).max(3.5)
}

fn extract_cropped_rgba_patch(
    frame: &LinearImage,
    clean_bg: &LinearImage,
    mask: Option<&SkyMask>,
    res: &ResidualMap,
    p0: (f32, f32),
    p1: (f32, f32),
    width_px: f32,
) -> Option<(u32, u32, u32, u32, Vec<SparseRgbaSpan>)> {
    let pad = (width_px * 2.5 + 10.0).clamp(14.0, 48.0);
    let min_x = p0.0.min(p1.0) - pad;
    let max_x = p0.0.max(p1.0) + pad;
    let min_y = p0.1.min(p1.1) - pad;
    let max_y = p0.1.max(p1.1) + pad;

    let x0 = (min_x.floor().max(0.0) as u32).min(frame.width.saturating_sub(1));
    let y0 = (min_y.floor().max(0.0) as u32).min(frame.height.saturating_sub(1));
    let x1 = (max_x.ceil().max(0.0) as u32 + 1).min(frame.width);
    let y1 = (max_y.ceil().max(0.0) as u32 + 1).min(frame.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let core_r = patch_core_radius(width_px);
    let feather_r = (width_px * 1.2).max(4.0);
    let outer_r = core_r + feather_r;

    let mut abs_min_x = u32::MAX;
    let mut abs_min_y = u32::MAX;
    let mut abs_max_x = 0u32;
    let mut abs_max_y = 0u32;
    let mut raw_spans: Vec<SparseRgbaSpan> = Vec::new();

    for y in y0..y1 {
        let yf = y as f32;
        let mut run_start: Option<u32> = None;
        let mut run_pixels: Vec<[u16; 4]> = Vec::new();

        for x in x0..x1 {
            let xf = x as f32;
            let d_perp = dist_point_to_segment(xf, yf, p0, p1);
            let mut emit: Option<[u16; 4]> = None;

            if d_perp <= outer_r {
                let spatial_w = 1.0 - smoothstep(core_r, outer_r, d_perp);
                if spatial_w > 1e-4 {
                    let mask_w = mask.map(|m| m.get(x, y)).unwrap_or(1.0);
                    if mask_w > 1e-3 {
                        let fr = frame.get_rgb_f32(x, y);
                        let bg = clean_bg.get_rgb_f32(x, y);
                        let rr = (fr[0] + res.rgb_offset[0] - bg[0]).max(0.0);
                        let rg = (fr[1] + res.rgb_offset[1] - bg[1]).max(0.0);
                        let rb = (fr[2] + res.rgb_offset[2] - bg[2]).max(0.0);
                        let rluma = 0.2126 * rr + 0.7152 * rg + 0.0722 * rb;
                        let sig_w = smoothstep(1.5 * res.sigma, 4.5 * res.sigma, rluma);
                        let alpha = (spatial_w * mask_w * sig_w).clamp(0.0, 1.0);
                        if alpha > 1e-3 {
                            emit = Some([
                                float_to_u16(rr),
                                float_to_u16(rg),
                                float_to_u16(rb),
                                float_to_u16(alpha),
                            ]);
                        }
                    }
                }
            }

            if let Some(px) = emit {
                abs_min_x = abs_min_x.min(x);
                abs_max_x = abs_max_x.max(x);
                abs_min_y = abs_min_y.min(y);
                abs_max_y = abs_max_y.max(y);
                if run_start.is_none() {
                    run_start = Some(x);
                }
                run_pixels.push(px);
            } else if let Some(xs) = run_start.take() {
                raw_spans.push(SparseRgbaSpan {
                    y_rel: y,
                    x_rel: xs,
                    pixels: std::mem::take(&mut run_pixels),
                });
            }
        }
        if let Some(xs) = run_start.take() {
            raw_spans.push(SparseRgbaSpan {
                y_rel: y,
                x_rel: xs,
                pixels: run_pixels,
            });
        }
    }

    if raw_spans.is_empty() {
        return None;
    }

    let left = abs_min_x;
    let top = abs_min_y;
    let pw = abs_max_x - abs_min_x + 1;
    let ph = abs_max_y - abs_min_y + 1;
    for sp in &mut raw_spans {
        sp.y_rel -= top;
        sp.x_rel -= left;
    }

    Some((left, top, pw, ph, raw_spans))
}

fn classify_temporal_persistence(trails: &mut [DetectedTrail], width: u32, height: u32) {
    let max_dim = width.max(height) as f32;
    let angle_cos_thresh = (14.0f32).to_radians().cos();
    let perp_thresh = (max_dim * 0.015).max(22.0);
    let n = trails.len();
    let mut linked_counts = vec![0usize; n];
    let mut group_has_strobe = vec![false; n];
    let mut group_has_uniform_edge = vec![false; n];

    for i in 0..n {
        if trails[i].has_strobe {
            group_has_strobe[i] = true;
        }
        if trails[i].is_uniform && trails[i].touches_border {
            group_has_uniform_edge[i] = true;
        }
        for j in 0..n {
            if i == j {
                continue;
            }
            let frame_delta = trails[i].frame_idx.abs_diff(trails[j].frame_idx);
            if frame_delta == 0 || frame_delta > 2 {
                continue;
            }
            let a = &trails[i];
            let b = &trails[j];
            if (a.dir.0 * b.dir.0 + a.dir.1 * b.dir.1).abs() < angle_cos_thresh {
                continue;
            }
            let mid_a = (0.5 * (a.p0.0 + a.p1.0), 0.5 * (a.p0.1 + a.p1.1));
            let mid_b = (0.5 * (b.p0.0 + b.p1.0), 0.5 * (b.p0.1 + b.p1.1));
            if point_to_line_dist(mid_b, mid_a, a.dir) > perp_thresh
                || point_to_line_dist(mid_a, mid_b, b.dir) > perp_thresh
            {
                continue;
            }
            // Must move along the trajectory (not identical static reflection) and be roughly collinear
            let mid_sep = (mid_a.0 - mid_b.0).hypot(mid_a.1 - mid_b.1);
            let gap = segment_endpoint_gap(a.p0, a.p1, b.p0, b.p1);
            let max_allowed_gap = (0.65 * (a.length_px + b.length_px) + 50.0) * frame_delta as f32;
            if mid_sep >= 0.25 * a.length_px.min(b.length_px) && gap <= max_allowed_gap {
                linked_counts[i] += 1;
                if b.has_strobe {
                    group_has_strobe[i] = true;
                }
                if b.is_uniform && b.touches_border {
                    group_has_uniform_edge[i] = true;
                }
            }
        }
    }

    for (i, trail) in trails.iter_mut().enumerate() {
        if group_has_strobe[i] {
            trail.class = TrailClass::PossiblePlane;
        } else if linked_counts[i] >= 1 {
            // Continuing across >= 2 nearby frames: classify as Satellite unless wide/strobe
            trail.class = if trail.width_px > 9.0 && !group_has_uniform_edge[i] {
                TrailClass::PossiblePlane
            } else {
                TrailClass::PossibleSatellite
            };
        } else if trail.is_uniform && trail.touches_border {
            trail.class = TrailClass::PossibleSatellite;
        }
    }
}

fn build_anchor_transforms(
    anchor_idx: usize,
    target_frames: &[usize],
    frame_stars: &BTreeMap<usize, Vec<Star>>,
    width: u32,
    height: u32,
    align_cfg: &AlignConfig,
) -> BTreeMap<usize, StarTransform> {
    const MAX_CHAIN_STEPS: usize = 40;
    const MAX_CHAIN_ACC_RMS: f32 = 12.0;

    let mut out = BTreeMap::new();
    let Some(anchor_stars) = frame_stars.get(&anchor_idx) else {
        return out;
    };

    // Shared cache of adjacent homographies `(a -> b) => Option<(H, rms_px)>` across all target frames
    type AdjHomographyCache = HashMap<(usize, usize), Option<(Matrix3<f64>, f32)>>;
    let mut adj_cache: AdjHomographyCache = HashMap::new();
    let mut get_adj_homography = |a: usize, b: usize| -> Option<(Matrix3<f64>, f32)> {
        if let Some(&cached) = adj_cache.get(&(a, b)) {
            return cached;
        }
        let res = match (frame_stars.get(&a), frame_stars.get(&b)) {
            (Some(s_a), Some(s_b)) => {
                match align_stars(s_a, s_b, width, height, align_cfg) {
                    Ok(tf) if tf.inlier_count >= 10 && tf.rms_error_px <= 4.0 => {
                        Some((tf.homography, tf.rms_error_px))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        adj_cache.insert((a, b), res);
        if let Some((h, rms)) = res {
            if let Some(inv) = h.try_inverse() {
                adj_cache.entry((b, a)).or_insert(Some((inv, rms)));
            }
        }
        res
    };

    for &fidx in target_frames {
        if fidx == anchor_idx {
            out.insert(fidx, StarTransform::identity());
            continue;
        }
        let Some(target_stars) = frame_stars.get(&fidx) else {
            continue;
        };

        // 1. Direct star alignment (anchor -> target) with local mesh if reliable
        if let Ok(tf) = align_stars(anchor_stars, target_stars, width, height, align_cfg) {
            if tf.inlier_count >= 10 && tf.rms_error_px <= 5.0 {
                out.insert(fidx, tf);
                continue;
            }
        }

        // 2. Cached, quality-guarded fallback chain of adjacent homographies from anchor_idx to fidx
        let steps = anchor_idx.abs_diff(fidx);
        if steps > MAX_CHAIN_STEPS {
            log::warn!(
                "Frame {} is {} steps from anchor {} (> max chain {}); keeping original position.",
                fidx,
                steps,
                anchor_idx,
                MAX_CHAIN_STEPS
            );
            continue;
        }

        let mut chained_h = Matrix3::<f64>::identity();
        let mut acc_rms_sq = 0.0f32;
        let mut ok = true;
        if fidx > anchor_idx {
            for k in anchor_idx..fidx {
                if let Some((h_step, rms)) = get_adj_homography(k, k + 1) {
                    chained_h = h_step * chained_h;
                    acc_rms_sq += rms * rms;
                } else {
                    ok = false;
                    break;
                }
            }
        } else {
            for k in (fidx..anchor_idx).rev() {
                if let Some((h_step, rms)) = get_adj_homography(k + 1, k) {
                    chained_h = h_step * chained_h;
                    acc_rms_sq += rms * rms;
                } else {
                    ok = false;
                    break;
                }
            }
        }
        let acc_rms = acc_rms_sq.sqrt();
        if ok && acc_rms <= MAX_CHAIN_ACC_RMS {
            out.insert(
                fidx,
                StarTransform {
                    homography: chained_h,
                    local_mesh: None,
                    inlier_count: 0,
                    rms_error_px: acc_rms,
                    lens: None,
                },
            );
        } else {
            log::warn!(
                "Could not reliably align meteor layer from frame {} to anchor {} (acc_rms={:.2}px); keeping original position.",
                fidx,
                anchor_idx,
                acc_rms
            );
        }
    }

    out
}

#[inline]
fn map_point_forward(inv_h: &Matrix3<f64>, x: f32, y: f32) -> Option<(f32, f32)> {
    let xd = x as f64;
    let yd = y as f64;
    let vx = inv_h[(0, 0)] * xd + inv_h[(0, 1)] * yd + inv_h[(0, 2)];
    let vy = inv_h[(1, 0)] * xd + inv_h[(1, 1)] * yd + inv_h[(1, 2)];
    let vz = inv_h[(2, 0)] * xd + inv_h[(2, 1)] * yd + inv_h[(2, 2)];
    if vz.abs() < 1e-9 {
        return None;
    }
    Some(((vx / vz) as f32, (vy / vz) as f32))
}

fn build_row_span_index(trail: &DetectedTrail) -> Vec<(usize, usize)> {
    let mut ranges = vec![(0usize, 0usize); trail.patch_h as usize];
    let mut i = 0usize;
    while i < trail.spans.len() {
        let y = trail.spans[i].y_rel as usize;
        let start = i;
        while i < trail.spans.len() && trail.spans[i].y_rel as usize == y {
            i += 1;
        }
        if y < ranges.len() {
            ranges[y] = (start, i);
        }
    }
    ranges
}

#[inline]
fn fetch_sparse_premul(trail: &DetectedTrail, row_ranges: &[(usize, usize)], x: usize, y: usize) -> [f32; 4] {
    if y >= row_ranges.len() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let (s0, s1) = row_ranges[y];
    let xu = x as u32;
    const INV: f32 = 1.0 / 65535.0;
    for sp in &trail.spans[s0..s1] {
        if xu >= sp.x_rel {
            let off = (xu - sp.x_rel) as usize;
            if off < sp.pixels.len() {
                let px = sp.pixels[off];
                let a = px[3] as f32 * INV;
                return [
                    px[0] as f32 * INV * a,
                    px[1] as f32 * INV * a,
                    px[2] as f32 * INV * a,
                    a,
                ];
            }
        }
    }
    [0.0, 0.0, 0.0, 0.0]
}

fn sample_sparse_bilinear_premul(
    trail: &DetectedTrail,
    row_ranges: &[(usize, usize)],
    sx: f32,
    sy: f32,
) -> [f32; 4] {
    let lx = sx - trail.left as f32;
    let ly = sy - trail.top as f32;
    let pw = trail.patch_w as i32;
    let ph = trail.patch_h as i32;
    if lx < 0.0 || ly < 0.0 || lx > (pw - 1) as f32 || ly > (ph - 1) as f32 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let x0 = lx.floor() as usize;
    let y0 = ly.floor() as usize;
    let x1 = (x0 + 1).min((pw - 1) as usize);
    let y1 = (y0 + 1).min((ph - 1) as usize);
    let fx = lx - x0 as f32;
    let fy = ly - y0 as f32;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let p00 = fetch_sparse_premul(trail, row_ranges, x0, y0);
    let p10 = fetch_sparse_premul(trail, row_ranges, x1, y0);
    let p01 = fetch_sparse_premul(trail, row_ranges, x0, y1);
    let p11 = fetch_sparse_premul(trail, row_ranges, x1, y1);
    let pa = p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11;
    if pa <= 1e-4 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let pr = p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11;
    let pg = p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11;
    let pb = p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11;
    [
        (pr / pa).clamp(0.0, 1.0),
        (pg / pa).clamp(0.0, 1.0),
        (pb / pa).clamp(0.0, 1.0),
        pa.clamp(0.0, 1.0),
    ]
}

#[inline]
fn encode_linear_rgba_px(px: [f32; 4], gamma: OutputGamma, gain: f32) -> [u16; 4] {
    [
        float_to_u16(apply_output_transfer(px[0], gamma, gain)),
        float_to_u16(apply_output_transfer(px[1], gamma, gain)),
        float_to_u16(apply_output_transfer(px[2], gamma, gain)),
        float_to_u16(px[3]),
    ]
}

fn pack_sorted_row_pixels(
    abs_y: u32,
    row: &[(u32, [u16; 4])],
    out_spans: &mut Vec<SparseRgbaSpan>,
    min_x: &mut u32,
    min_y: &mut u32,
    max_x: &mut u32,
    max_y: &mut u32,
) {
    if row.is_empty() {
        return;
    }
    *min_y = (*min_y).min(abs_y);
    *max_y = (*max_y).max(abs_y);
    let mut run_start = row[0].0;
    let mut prev_x = row[0].0;
    let mut run_px = vec![row[0].1];
    *min_x = (*min_x).min(run_start);
    *max_x = (*max_x).max(run_start);

    for &(x, px) in &row[1..] {
        *min_x = (*min_x).min(x);
        *max_x = (*max_x).max(x);
        if x == prev_x + 1 {
            run_px.push(px);
            prev_x = x;
        } else {
            out_spans.push(SparseRgbaSpan {
                y_rel: abs_y,
                x_rel: run_start,
                pixels: std::mem::take(&mut run_px),
            });
            run_start = x;
            prev_x = x;
            run_px.push(px);
        }
    }
    out_spans.push(SparseRgbaSpan {
        y_rel: abs_y,
        x_rel: run_start,
        pixels: run_px,
    });
}

fn merge_group_into_layer(
    group: &[&DetectedTrail],
    transform: Option<&StarTransform>,
    canvas_w: u32,
    canvas_h: u32,
    gamma: OutputGamma,
    gain: f32,
    name: String,
) -> Option<SparseLayeredTiffLayer> {
    const INV: f32 = 1.0 / 65535.0;
    let mut abs_spans: Vec<SparseRgbaSpan> = Vec::new();
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    if let Some(tf) = transform {
        let inv_h = tf.homography.try_inverse()?;
        let row_indices: Vec<Vec<(usize, usize)>> =
            group.iter().map(|t| build_row_span_index(t)).collect();

        // Build per-destination-scanline `[x_min..=x_max]` envelopes from sparse source spans
        let mut dst_rows: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
        for trail in group {
            for sp in &trail.spans {
                let sy = (trail.top + sp.y_rel) as f32;
                let sx0 = (trail.left + sp.x_rel) as f32;
                let sx1 = (trail.left + sp.x_rel + sp.pixels.len().saturating_sub(1) as u32) as f32;
                let Some((ax0, ay0)) = map_point_forward(&inv_h, sx0, sy) else {
                    continue;
                };
                let Some((ax1, ay1)) = map_point_forward(&inv_h, sx1, sy) else {
                    continue;
                };
                let ry0 = (ay0.min(ay1).floor() as i32 - 14).max(0) as u32;
                let ry1 = ((ay0.max(ay1).ceil() as i32 + 14).max(0) as u32).min(canvas_h - 1);
                let rx0 = (ax0.min(ax1).floor() as i32 - 14).max(0) as u32;
                let rx1 = ((ax0.max(ax1).ceil() as i32 + 14).max(0) as u32).min(canvas_w - 1);
                for dy in ry0..=ry1 {
                    dst_rows
                        .entry(dy)
                        .and_modify(|e| {
                            e.0 = e.0.min(rx0);
                            e.1 = e.1.max(rx1);
                        })
                        .or_insert((rx0, rx1));
                }
            }
        }

        let mut row_pixels: Vec<(u32, [u16; 4])> = Vec::new();
        for (dst_y, (rx0, rx1)) in dst_rows {
            row_pixels.clear();
            let ay = dst_y as f32;
            for dst_x in rx0..=rx1 {
                let (sx, sy) = tf.map_point(dst_x as f32, ay);
                let mut best = [0.0f32; 4];
                for (ti, trail) in group.iter().enumerate() {
                    let s = sample_sparse_bilinear_premul(trail, &row_indices[ti], sx, sy);
                    if s[3] > best[3] {
                        best = s;
                    }
                }
                if best[3] > 1e-4 {
                    row_pixels.push((dst_x, encode_linear_rgba_px(best, gamma, gain)));
                }
            }
            pack_sorted_row_pixels(
                dst_y,
                &row_pixels,
                &mut abs_spans,
                &mut min_x,
                &mut min_y,
                &mut max_x,
                &mut max_y,
            );
        }
    } else if group.len() == 1 {
        let trail = group[0];
        for sp in &trail.spans {
            let abs_y = trail.top + sp.y_rel;
            if abs_y >= canvas_h {
                continue;
            }
            let mut row_pixels: Vec<(u32, [u16; 4])> = Vec::with_capacity(sp.pixels.len());
            for (dx, &px) in sp.pixels.iter().enumerate() {
                let abs_x = trail.left + sp.x_rel + dx as u32;
                if abs_x >= canvas_w || px[3] == 0 {
                    continue;
                }
                let lin = [
                    px[0] as f32 * INV,
                    px[1] as f32 * INV,
                    px[2] as f32 * INV,
                    px[3] as f32 * INV,
                ];
                row_pixels.push((abs_x, encode_linear_rgba_px(lin, gamma, gain)));
            }
            pack_sorted_row_pixels(
                abs_y,
                &row_pixels,
                &mut abs_spans,
                &mut min_x,
                &mut min_y,
                &mut max_x,
                &mut max_y,
            );
        }
    } else {
        let mut by_row: BTreeMap<u32, Vec<(u32, [u16; 4])>> = BTreeMap::new();
        for trail in group {
            for sp in &trail.spans {
                let abs_y = trail.top + sp.y_rel;
                if abs_y >= canvas_h {
                    continue;
                }
                let entry = by_row.entry(abs_y).or_default();
                for (dx, &px) in sp.pixels.iter().enumerate() {
                    let abs_x = trail.left + sp.x_rel + dx as u32;
                    if abs_x < canvas_w && px[3] > 0 {
                        entry.push((abs_x, px));
                    }
                }
            }
        }
        let mut merged_row: Vec<(u32, [u16; 4])> = Vec::new();
        for (abs_y, mut pts) in by_row {
            pts.sort_unstable_by_key(|p| p.0);
            merged_row.clear();
            for (x, px) in pts {
                if let Some(last) = merged_row.last_mut() {
                    if last.0 == x {
                        if px[3] > last.1[3] {
                            last.1 = px;
                        }
                        continue;
                    }
                }
                merged_row.push((x, px));
            }
            for (_, px) in &mut merged_row {
                let lin = [
                    px[0] as f32 * INV,
                    px[1] as f32 * INV,
                    px[2] as f32 * INV,
                    px[3] as f32 * INV,
                ];
                *px = encode_linear_rgba_px(lin, gamma, gain);
            }
            pack_sorted_row_pixels(
                abs_y,
                &merged_row,
                &mut abs_spans,
                &mut min_x,
                &mut min_y,
                &mut max_x,
                &mut max_y,
            );
        }
    }

    if abs_spans.is_empty() || min_x > max_x || min_y > max_y {
        return None;
    }

    let out_w = max_x - min_x + 1;
    let out_h = max_y - min_y + 1;
    for sp in &mut abs_spans {
        sp.y_rel -= min_y;
        sp.x_rel -= min_x;
    }

    Some(SparseLayeredTiffLayer {
        name,
        left: min_x,
        top: min_y,
        width: out_w,
        height: out_h,
        visible: true,
        spans: abs_spans,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Brightness along real meteors of tests/TL02, in units of the noise.
    #[rustfmt::skip]
    const FAINT_METEOR: [f32; 200] = [
        1., 1., 1., 1., 0., 1., 1., 1., 1., 2., 2., 0., 1., 2., 1., 1., 2., 2., 1., 2., 1., 3., 2., 2., 2.,
        2., 2., 1., 1., 1., 2., 2., 3., 1., 5., 1., 3., 1., 3., 3., 3., 1., 2., 3., 4., 2., 2., 1., 3., 2.,
        2., 3., 3., 3., 3., 3., 3., 1., 2., 2., 3., 3., 3., 3., 4., 4., 3., 4., 3., 4., 4., 4., 4., 2., 5.,
        5., 7., 6., 6., 5., 5., 6., 4., 6., 8., 7., 7., 6., 5., 7., 7., 7., 8., 4., 6., 10., 5., 6., 6., 7.,
        6., 7., 7., 8., 6., 8., 9., 6., 7., 6., 9., 8., 7., 5., 6., 7., 6., 6., 5., 8., 4., 6., 5., 7., 9.,
        9., 8., 6., 6., 7., 8., 10., 9., 5., 6., 6., 7., 7., 5., 5., 5., 6., 4., 5., 5., 7., 5., 4., 4., 6.,
        6., 7., 7., 6., 4., 5., 6., 5., 5., 3., 2., 4., 1., 3., 4., 5., 4., 4., 4., 4., 4., 4., 3., 5., 4.,
        4., 4., 4., 3., 2., 3., 2., 2., 2., 1., 2., 3., 1., 1., 3., 3., 1., 1., 1., 1., 1., 1., 1., 1., 1.,
    ];
    #[rustfmt::skip]
    const METEOR_BEHIND_CLOUDS: [f32; 200] = [
        4., 8., 5., 5., 4., 7., 7., 5., 6., 6., 8., 7., 4., 4., 4., 5., 4., 3., 5., 4., 7., 6., 3., 5., 5.,
        5., 5., 7., 9., 10., 11., 8., 9., 7., 7., 6., 3., 4., 2., 2., 3., 5., 4., 5., 7., 7., 7., 8., 7.,
        13., 11., 13., 12., 13., 10., 14., 13., 12., 11., 16., 17., 12., 9., 13., 9., 9., 7., 11., 12., 11.,
        10., 12., 11., 7., 10., 12., 15., 11., 13., 12., 14., 14., 17., 13., 9., 16., 12., 12., 17., 10.,
        15., 15., 13., 11., 9., 11., 9., 7., 11., 6., 7., 4., 5., 8., 7., 11., 12., 11., 9., 11., 14., 15.,
        11., 11., 11., 10., 10., 12., 12., 12., 12., 14., 8., 12., 9., 10., 10., 8., 5., 4., 4., 3., 3., 0.,
        2., 3., 2., 2., 2., 1., 3., 3., 5., 3., 6., 4., 5., 4., 3., 5., 7., 6., 6., 5., 11., 13., 12., 10.,
        16., 13., 12., 4., 2., 2., 1., 1., 1., 2., 1., 0., 0., 1., 1., 0., 1., 2., 1., 2., 1., 2., 3., 0.,
        1., 2., 3., 1., 1., 2., 1., 2., 1., 3., 4., 5., 5., 10., 7., 6., 5., 3.,
    ];

    #[test]
    fn noise_and_clouds_do_not_make_a_meteor_blink() {
        assert!(!blinks(&FAINT_METEOR, 1.0));
        assert!(!blinks(&METEOR_BEHIND_CLOUDS, 1.0));
    }

    #[test]
    fn regular_flashes_blink() {
        let flash = |i: usize, every: usize| if i % every < 4 { 20.0 } else { 3.0 };
        for every in [12, 20, 45] {
            let profile: Vec<f32> = (0..200).map(|i| flash(i + every - 10, every) + (i * 7 % 3) as f32).collect();
            assert!(blinks(&profile, 1.0), "every {every}");
        }
    }

    #[test]
    fn trails_beside_the_crop_are_not_called_no_trails() {
        let mut report = MeteorReport { scanned_frames: 9, ..Default::default() };
        assert_eq!(report.nothing_written(), "0 trails found (9 frames scanned)");
        report.plane_count = 2;
        assert_eq!(report.nothing_written(), "2 trails found, none inside the saved picture (9 frames scanned)");
    }

    #[test]
    fn a_faint_trail_that_ends_outside_the_patch_of_a_bright_one_is_kept() {
        // Bright from x = 100 to 400, faint 20 px beside it from 100 to 1000: the joined line is
        // tilted and passes the middle of the faint trail, but not its ends.
        let (ds_w, ds_h, sigma) = (600u32, 100u32, 0.01f32);
        let mut ds_vals = vec![0.0; (ds_w * ds_h) as usize];
        ds_vals[40 * 600 + 50..40 * 600 + 200].fill(200.0 * sigma);
        ds_vals[50 * 600 + 50..50 * 600 + 500].fill(6.5 * sigma);
        let res = ResidualMap { ds_w, ds_h, scale: 2, ds_vals, sigma, rgb_offset: [0.0; 3] };
        let found = detect_trail_candidates(&res, 6000, 4000, MeteorSensitivity::Medium.params());
        assert!(found.iter().any(|c| (c.p0.1 - 100.0).abs() < 3.0 && (c.p1.1 - 100.0).abs() < 3.0 && c.length_px > 850.0));
    }

    /// Trails found in a 6000 px wide frame. Each streak is `(y, brightness in sigma, dash)`:
    /// horizontal from x = 100 to 700, in dashes of that many cells when `dash` is not 0.
    fn found_rows(streaks: &[(usize, f32, usize)]) -> Vec<f32> {
        let (ds_w, ds_h, sigma) = (400u32, 100u32, 0.01f32);
        let mut ds_vals = vec![0.0; (ds_w * ds_h) as usize];
        for &(y, brightness, dash) in streaks {
            for x in 50..350 {
                if dash == 0 || (x / dash) % 2 == 0 {
                    ds_vals[y / 2 * ds_w as usize + x] = brightness * sigma;
                }
            }
        }
        let res = ResidualMap { ds_w, ds_h, scale: 2, ds_vals, sigma, rgb_offset: [0.0; 3] };
        let mut rows: Vec<f32> = detect_trail_candidates(&res, 6000, 4000, MeteorSensitivity::Medium.params())
            .iter()
            .map(|c| {
                assert!(c.length_px > 550.0, "whole trail, not a piece: {} px", c.length_px);
                0.5 * (c.p0.1 + c.p1.1)
            })
            .collect();
        rows.sort_by(f32::total_cmp);
        rows
    }

    fn assert_rows(streaks: &[(usize, f32, usize)], expected: &[f32]) {
        let rows = found_rows(streaks);
        let same = rows.len() == expected.len() && rows.iter().zip(expected).all(|(a, b)| (a - b).abs() < 3.0);
        assert!(same, "{streaks:?}: found at {rows:?}, expected {expected:?}");
    }

    #[test]
    fn close_parallel_trails_are_all_kept() {
        for gap in [16, 30, 44] {
            assert_rows(&[(80, 40.0, 0), (80 + gap, 40.0, 0)], &[80.0, 80.0 + gap as f32]);
            // Dashed, as the lights of an aircraft: the dashes of each row stay together.
            assert_rows(&[(80, 40.0, 20), (80 + gap, 40.0, 20)], &[80.0, 80.0 + gap as f32]);
        }
        assert_rows(&[(60, 40.0, 0), (90, 40.0, 0), (120, 40.0, 0)], &[60.0, 90.0, 120.0]);
    }

    #[test]
    fn a_faint_trail_beside_a_bright_one_is_kept() {
        assert_rows(&[(80, 200.0, 0), (100, 10.0, 0)], &[80.0, 100.0]);
    }

    /// Bits of sky between branches: short pieces strewn around a line.
    #[test]
    fn scattered_pieces_of_a_ragged_edge_are_no_trails() {
        let (ds_w, ds_h, sigma) = (400u32, 100u32, 0.01f32);
        let mut ds_vals = vec![0.0; (ds_w * ds_h) as usize];
        for (i, row) in [38, 52, 41, 60, 39, 55, 44, 61, 40, 53].into_iter().enumerate() {
            let start = row * ds_w as usize + 40 + i * 32;
            ds_vals[start..start + 12].fill(40.0 * sigma);
        }
        let res = ResidualMap { ds_w, ds_h, scale: 2, ds_vals, sigma, rgb_offset: [0.0; 3] };
        let found = detect_trail_candidates(&res, 6000, 4000, MeteorSensitivity::Medium.params());
        assert!(found.is_empty(), "{} trails", found.len());
    }

    /// The ends reach out of the patch of the joined line, so the pieces are tried again.
    #[test]
    fn a_bent_trail_is_not_found_twice_at_the_same_place() {
        let (ds_w, ds_h, sigma) = (400u32, 100u32, 0.01f32);
        let mut ds_vals = vec![0.0; (ds_w * ds_h) as usize];
        for x in (50..149).chain(152..251) {
            let from_middle = (x as f32 - 150.0).abs();
            let y = 50.0 - 0.05 * from_middle;
            let brightness = if from_middle < 50.0 { 200.0 } else { 7.0 };
            ds_vals[y.round() as usize * ds_w as usize + x] = brightness * sigma;
        }
        let res = ResidualMap { ds_w, ds_h, scale: 2, ds_vals, sigma, rgb_offset: [0.0; 3] };
        let found = detect_trail_candidates(&res, 6000, 4000, MeteorSensitivity::Medium.params());
        let lines: Vec<_> = found.iter().map(|c| (c.p0, c.p1)).collect();
        assert!(!lines.is_empty());
        for (i, line) in lines.iter().enumerate() {
            assert!(!lines[..i].contains(line), "found twice: {lines:?}");
        }
    }

    #[test]
    fn a_dashed_trail_stays_one_trail() {
        assert_rows(&[(80, 40.0, 20)], &[80.0]);
        // So close that one patch holds both.
        assert_rows(&[(80, 40.0, 0), (86, 40.0, 0)], &[83.0]);
    }
}
