//! Runs a single image stack: load, align and warp one frame after the other, then combine.

use crate::align::{GuidedAligner, StarTransform};
use crate::compute::install_or_run;
use crate::error::{Result, TlError};
use crate::frame_store::{FrameStore, StoreLayout, StorePlace};
use crate::gpu::{AutoCombiner, ComputeRunInfo};
use crate::image_buf::{LinearImage, SkyMask};
use crate::lens::{sky_motion, CalibrationFrame, MIN_MOTION};
use crate::pipeline::{PassthroughMode, StackConfig, StageTimings};
use crate::single_image::{
    fits_in_memory, fits_on_disk, single_image_required_bytes, SingleImageConfig,
};
use crate::stars::{detect_stars, Star};
use crate::sysinfo::{available_memory_bytes, free_disk_bytes};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Below this many frames the sky turns too little for the lens to matter.
const LENS_MIN_FRAMES: usize = 9;
/// Frames to measure the lens from. Nearby ones are enough, and they align safely.
const LENS_FRAMES: usize = 8;
const LENS_MAX_STEP: usize = 32;

type Load<'a> = &'a mut dyn FnMut(usize, &mut StageTimings) -> Result<LinearImage>;

/// Everything a single image stack needs besides the frames themselves.
pub(crate) struct SingleStack<'a> {
    pub(crate) cfg: &'a StackConfig,
    pub(crate) single: &'a SingleImageConfig,
    pub(crate) output_dir: &'a Path,
    /// Number of input frames, and the one the others are aligned to.
    pub(crate) total: usize,
    pub(crate) ref_index: usize,
    pub(crate) reference: &'a LinearImage,
    pub(crate) ref_stars: &'a [Star],
    /// Prepared sky mask, used for star detection and stacking.
    pub(crate) mask: Option<&'a SkyMask>,
    /// Set when the reference has too few stars to align anything to it.
    pub(crate) passthrough: Option<PassthroughMode>,
    pub(crate) cancel: Option<&'a AtomicBool>,
    pub(crate) pool: Option<&'a rayon::ThreadPool>,
}

pub(crate) struct SingleStackResult {
    pub(crate) image: LinearImage,
    pub(crate) compute: ComputeRunInfo,
    pub(crate) frames_combined: usize,
    pub(crate) in_parts: bool,
    pub(crate) failures: usize,
    /// Frames aligned to the reference, with the sums of their matched stars and RMS errors.
    pub(crate) aligned: usize,
    pub(crate) matches_sum: usize,
    pub(crate) rms_sum: f32,
}

/// What a single image stack is doing, for the progress display.
pub(crate) enum SingleStep {
    /// The lens is measured from `.1` frames; `.0` are done, the last one read has index `.2`.
    MeasuringLens(usize, usize, usize),
    /// This many frames are loaded; the last one has this index.
    Loaded(usize, usize),
    /// Combining part `.0` of `.1`.
    Combining(usize, usize),
}

/// Whether to stack through a temporary file (`true`) or in RAM. An error if neither works.
pub(crate) fn choose_place(
    frames: usize,
    ram_need: u64,
    free_ram: Option<u64>,
    disk_need: u64,
    free_disk: Option<u64>,
    allow_parts: bool,
) -> Result<bool> {
    let Some(free_ram) = free_ram.filter(|_| !fits_in_memory(ram_need, free_ram)) else {
        return Ok(false);
    };
    if !allow_parts {
        return Err(TlError::NotEnoughMemory {
            frames,
            required_mb: ram_need >> 20,
            available_mb: free_ram >> 20,
        });
    }
    match free_disk {
        Some(free) if !fits_on_disk(disk_need, free_disk) => {
            Err(TlError::NotEnoughDisk {
                required_mb: disk_need >> 20,
                available_mb: free >> 20,
            })
        }
        _ => Ok(true),
    }
}

impl SingleStack<'_> {
    /// `load` returns the calibrated frame of an index.
    pub(crate) fn run(
        &self,
        timings: &mut StageTimings,
        load: Load,
        on_step: &mut dyn FnMut(SingleStep),
    ) -> Result<SingleStackResult> {
        let (width, height) = (self.reference.width, self.reference.height);
        // A starless reference has no sky motion to separate from the ground.
        let mask = self.mask.filter(|_| self.passthrough.is_none());
        let layout = StoreLayout::new(width, height, mask, self.cfg.stack.ground_mode);
        // Only the reference goes into the image in this case: loading the others is no use.
        let ref_only = self.passthrough == Some(PassthroughMode::ReferenceOnly);
        let frames = if ref_only { 1 } else { self.total };

        let disk_need = layout.bytes(frames);
        let edge_bytes = disk_need - frames as u64 * 6 * width as u64 * height as u64;
        let ram_need = single_image_required_bytes(frames - 1, width, height) + edge_bytes;
        let free_ram = available_memory_bytes();
        let in_parts = choose_place(
            self.total,
            ram_need,
            free_ram,
            disk_need,
            free_disk_bytes(self.output_dir),
            self.single.allow_parts,
        )?;
        let place = if in_parts {
            StorePlace::File { dir: self.output_dir }
        } else {
            StorePlace::Ram
        };
        let mut aligner = GuidedAligner::new(self.ref_stars, width, height, self.cfg.align);
        let lens_matters = self.total >= LENS_MIN_FRAMES && self.cfg.align.enable_local_mesh;
        if lens_matters && self.passthrough.is_none() {
            self.measure_lens(&mut aligner, timings, load, on_step)?;
        }
        let mut store = FrameStore::new(layout, frames, place)?;
        let mut result = SingleStackResult {
            image: LinearImage::new_zeroed(0, 0),
            compute: ComputeRunInfo::default(),
            frames_combined: 0,
            in_parts,
            failures: 0,
            aligned: 0,
            matches_sum: 0,
            rms_sum: 0.0,
        };

        let identity = StarTransform::identity();
        let t_warp = Instant::now();
        let ref_sky = store.layout().sky_median(self.reference);
        install_or_run(self.pool, || {
            store.push(self.reference, &identity, true, [0.0; 3])
        })?;
        timings.stack_secs += t_warp.elapsed().as_secs_f64();
        let mut loaded = 1;
        on_step(SingleStep::Loaded(loaded, self.ref_index));

        // Walk away from the reference on each side: neighbours help to align far frames.
        let before = (0..self.ref_index).rev();
        let after = self.ref_index + 1..self.total;
        let others = before.chain(after).take(if ref_only { 0 } else { usize::MAX });
        for index in others {
            if index == self.ref_index + 1 {
                aligner.restart();
            }
            let image = self.load(index, timings, load)?;
            let transform = if self.passthrough.is_some() {
                Some(identity.clone())
            } else {
                self.align(&mut aligner, index, &image, timings, &mut result)
            };
            if let Some(transform) = transform {
                let t_warp = Instant::now();
                install_or_run(self.pool, || {
                    let offset = if self.cfg.stack.normalize_sky_brightness {
                        let sky = store.layout().sky_median(&image);
                        std::array::from_fn(|c| ref_sky[c] - sky[c])
                    } else {
                        [0.0; 3]
                    };
                    store.push(&image, &transform, false, offset)
                })?;
                timings.stack_secs += t_warp.elapsed().as_secs_f64();
            }
            loaded += 1;
            on_step(SingleStep::Loaded(loaded, index));
        }

        let t_combine = Instant::now();
        let pixels = width as usize * height as usize;
        let mut combiner = AutoCombiner::new(self.cfg.compute.compute_mode, pixels);
        result.image = store.combine(
            self.reference,
            &self.cfg.stack,
            read_size(free_ram),
            &mut combiner,
            self.cancel,
            self.pool,
            &mut |part, parts| on_step(SingleStep::Combining(part, parts)),
        )?;
        result.compute = combiner.run_info();
        result.frames_combined = store.frames();
        timings.stack_secs += t_combine.elapsed().as_secs_f64();
        Ok(result)
    }

    fn load(&self, index: usize, timings: &mut StageTimings, load: Load) -> Result<LinearImage> {
        self.check_cancel()?;
        let image = load(index, timings)?;
        let (width, height) = (self.reference.width, self.reference.height);
        if (image.width, image.height) != (width, height) {
            return Err(TlError::DimensionMismatch {
                expected_w: width,
                expected_h: height,
                got_w: image.width,
                got_h: image.height,
            });
        }
        Ok(image)
    }

    /// Read some frames around the reference and let the aligner find the lens from their stars.
    fn measure_lens(
        &self,
        aligner: &mut GuidedAligner,
        timings: &mut StageTimings,
        load: Load,
        on_step: &mut dyn FnMut(SingleStep),
    ) -> Result<()> {
        let (before, after) = (self.ref_index, self.total - 1 - self.ref_index);
        // Half from each side; a side that is too short leaves the rest to the other one.
        let half = LENS_FRAMES / 2;
        let left = half.max(LENS_FRAMES.saturating_sub(after)).min(before);
        let right = (LENS_FRAMES - left).min(after);
        let step = |span: usize, count: usize| (span / count.max(1)).clamp(1, LENS_MAX_STEP);
        let farthest = (step(before, left) * left).max(step(after, right) * right);
        let mut frames = Vec::with_capacity(LENS_FRAMES);
        for (backward, span, count) in [(true, before, left), (false, after, right)] {
            aligner.restart();
            let goal = frames.len() + count;
            let mut step = step(span, count);
            let mut offset = 0;
            for _ in 0..2 * count {
                if frames.len() == goal || offset + step > span {
                    break;
                }
                let at = offset + step;
                let index = if backward { self.ref_index - at } else { self.ref_index + at };
                let image = self.load(index, timings, load)?;
                let stars = self.detect(&image, timings);
                let t_align = Instant::now();
                match aligner.align(stars.clone()) {
                    Ok(rough) => {
                        let motion = sky_motion(&rough, image.width, image.height);
                        if frames.is_empty() && motion * (farthest as f64) < MIN_MOTION * at as f64 {
                            log::info!("The sky turns too little to measure the lens");
                            on_step(SingleStep::MeasuringLens(1, left + right, index));
                            aligner.restart();
                            return Ok(());
                        }
                        frames.push(CalibrationFrame { stars, rough });
                        offset = at;
                    }
                    // Too far from the last one, or clouds: try a nearer frame, then go past it.
                    Err(_) if step > 1 => step /= 2,
                    Err(_) => offset = at,
                }
                timings.align_secs += t_align.elapsed().as_secs_f64();
                on_step(SingleStep::MeasuringLens(frames.len(), left + right, index));
            }
        }
        self.check_cancel()?;
        let t_align = Instant::now();
        if !aligner.calibrate(&frames) {
            log::info!("No lens found from {} frames: aligning without it", frames.len());
        }
        aligner.restart();
        timings.align_secs += t_align.elapsed().as_secs_f64();
        Ok(())
    }

    fn detect(&self, image: &LinearImage, timings: &mut StageTimings) -> Vec<Star> {
        let t_stars = Instant::now();
        let stars = install_or_run(self.pool, || {
            detect_stars(image, self.mask, &self.cfg.star_detect)
        });
        timings.star_detect_secs += t_stars.elapsed().as_secs_f64();
        stars
    }

    fn align(
        &self,
        aligner: &mut GuidedAligner,
        index: usize,
        image: &LinearImage,
        timings: &mut StageTimings,
        result: &mut SingleStackResult,
    ) -> Option<StarTransform> {
        let stars = self.detect(image, timings);
        let t_align = Instant::now();
        let aligned = aligner.align(stars);
        timings.align_secs += t_align.elapsed().as_secs_f64();
        match aligned {
            Ok(tf) => {
                result.aligned += 1;
                result.matches_sum += tf.inlier_count;
                result.rms_sum += tf.rms_error_px;
                Some(tf)
            }
            Err(e) => {
                log::warn!(
                    "Single image: skipping unaligned frame {index} (ref {}): {e}",
                    self.ref_index
                );
                result.failures += 1;
                None
            }
        }
    }

    fn check_cancel(&self) -> Result<()> {
        match self.cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(TlError::Cancelled),
            _ => Ok(()),
        }
    }
}

/// Bytes to read from the temporary file at once: large reads are faster, but RAM is short.
fn read_size(free_ram: Option<u64>) -> usize {
    (free_ram.unwrap_or(1 << 30) / 4).clamp(64 << 20, 2 << 30) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_place_table() {
        const MB: u64 = 1 << 20;
        const RESERVE: u64 = 1 << 30;
        let place = |free_ram: Option<u64>, free_disk: Option<u64>, allow| {
            choose_place(41, 1000 * MB, free_ram, 900 * MB, free_disk, allow)
        };
        let enough = Some(1000 * MB + RESERVE);
        let short = Some(1000 * MB + RESERVE - 1);
        let disk = Some(900 * MB + RESERVE);
        assert!(!place(enough, None, false).unwrap());
        assert!(!place(enough, Some(0), true).unwrap(), "RAM is used when it is enough");
        assert!(!place(None, Some(0), true).unwrap(), "unknown RAM skips the check");
        assert!(place(short, disk, true).unwrap());
        assert!(place(short, None, true).unwrap(), "unknown disk space skips the check");
        match place(short, disk, false) {
            Err(TlError::NotEnoughMemory { frames, required_mb, available_mb }) => {
                assert_eq!((frames, required_mb, available_mb), (41, 1000, 2023));
            }
            other => panic!("{other:?}"),
        }
        match place(short, Some(900 * MB + RESERVE - 1), true) {
            Err(TlError::NotEnoughDisk { required_mb, available_mb }) => {
                assert_eq!((required_mb, available_mb), (900, 1923));
            }
            other => panic!("{other:?}"),
        }
    }
}
