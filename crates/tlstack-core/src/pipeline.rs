use crate::align::{align_stars, AlignConfig, StarTransform};
use crate::auto_mask::{find_sky_mask, AutoMaskNote};
use crate::astro::{apply_astro_with_refs, AstroConfig, AstroState, StarColorResult};
use crate::star_color::StarColorRefs;
use crate::star_correct::{
    learning_ranges, warmup_ranges, CorrectionRun, PartialMap, SkyFrame, StarCorrectionReport, WindowStars,
    LEARN_STACKS,
};
use crate::cache::ScaledRadius;
use crate::catalog::StarCatalog;
use crate::develop::{apply_develop, DevelopConfig};
use crate::exif::{read_frame_meta, resolve_optics, FrameMeta, OpticsOverride};
use crate::keyframes::{sequence_exif_gains, KeyframeConfig, ResolvedKeyframes};
use crate::crop::Crop;
use crate::masks::{MaskPlanes, MaskStack};
use crate::calibration::{
    build_master_dark_from_paths, build_master_flat_from_paths, calibrate_bayer, calibrate_rgb,
    MasterDark, MasterFlat,
};
use crate::compute::{install_or_run, ComputeSettings};
use crate::demosaic::demosaic_bayer;
use crate::error::{Result, TlError};
use crate::ffmpeg::find_ffmpeg;
use crate::fits::write_fits;
use crate::flicker::{apply_gain_in_place, deflicker_gains, measure_frame_luma, FlickerConfig};
use crate::gpu::{
    apply_develop_and_masks_with_compute, should_attempt_gpu, stack_window_with_compute,
    ComputeRunInfo,
};
use crate::image_buf::{DecodedFrame, LinearImage, SkyMask};
use crate::io::{
    decode_frame, save_image_with_watermark, FfmpegVideoWriter, InputColorSpace, OutputFormat,
    OutputGamma, VideoAspect, VideoCodec, VideoFitMode, VideoQuality, VideoResolution,
};
use crate::meteor::{
    around::{Alignments, Around, SCAN_REACH},
    keep::{owner, Cut, MeteorLight},
    MeteorCoordMode,
    MeteorExportConfig, MeteorReport, MeteorSensitivity, MeteorTracker,
};
use crate::platesolve::{
    detect_for_solve, focal_px, solve, wcs_cards, FocalSweep, PlateSolution, SolveFailure, SolveInput,
    SolveOptions,
};
use crate::rc_astro::{RcAstro, RcAstroSettings};
use crate::single_image::{sanitize_stem, unique_output_path, SingleImageConfig};
use crate::single_stack::{SingleStack, SingleStep};
use crate::stack::{sky_offsets, GroundMode, StackMode, StackParams};
use crate::stars::{detect_stars, Star, StarDetectConfig};
use crate::sysinfo::process_memory_mb;
use crate::transform::Orientation;
use crate::watermark::{LoadedWatermark, WatermarkConfig};
use nalgebra::Matrix3;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Earth's sidereal rotation rate in radians per second.
pub const SIDEREAL_RATE_RAD_S: f64 = 7.292_115e-5;
/// Maximum timestamp gap (seconds) for carrying a plate-solve hint to the next window.
pub const MAX_HINT_GAP_S: f64 = 600.0;

/// Optional per-window plate solving configuration.
#[derive(Clone, Debug)]
pub struct PlateSolveConfig {
    pub catalog: Arc<StarCatalog>,
    pub optics: OpticsOverride,
    pub budget: Duration,
    /// Try every window, whatever it costs. When false, windows that follow slow failures are
    /// skipped in growing steps, so a cloudy stretch cannot take the full budget each time.
    pub every_window: bool,
}

/// Star colour calibration of a single stacked window.
#[derive(Clone, Debug, Serialize)]
pub struct WindowStarColor {
    pub output_index: usize,
    pub center_frame: String,
    #[serde(flatten)]
    pub result: StarColorResult,
}

/// Spaces out solve attempts after slow failures.
#[derive(Debug, Default)]
struct SolveBackoff {
    failures: u32,
    skip: u32,
}

impl SolveBackoff {
    const SLOW: Duration = Duration::from_secs(1);
    const MAX_SKIP: u32 = 31;

    /// Whether the next window should be left out.
    fn skip_next(&mut self) -> bool {
        let skip = self.skip > 0;
        self.skip = self.skip.saturating_sub(1);
        skip
    }

    fn record(&mut self, solved: bool, took: Duration) {
        if solved {
            *self = Self::default();
        } else if took >= Self::SLOW {
            self.failures += 1;
            self.skip = (1u32 << self.failures.min(5)) - 1;
            debug_assert!(self.skip <= Self::MAX_SKIP);
        }
    }
}

/// Plate-solve outcome for a single stacked window.
#[derive(Clone, Debug, Serialize)]
pub struct WindowSolve {
    pub output_index: usize,
    pub center_frame: String,
    pub result: std::result::Result<PlateSolution, SolveFailure>,
}

/// Seconds since an arbitrary epoch from EXIF `"YYYY:MM:DD HH:MM:SS"` (days-from-civil; `None` on parse error).
pub(crate) fn exif_datetime_seconds(s: &str) -> Option<f64> {
    let (date, time) = s.trim().split_once(' ')?;
    let mut dp = date.split(':');
    let y: i64 = dp.next()?.parse().ok()?;
    if !(1..=9999).contains(&y) {
        return None;
    }
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut tp = time.split(':');
    let hh: u32 = tp.next()?.parse().ok()?;
    let mm: u32 = tp.next()?.parse().ok()?;
    let ss: u32 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max_day = match m {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if d > max_day {
        return None;
    }
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh as i64 * 3_600 + mm as i64 * 60 + ss as i64) as f64)
}

fn rz(angle_rad: f64) -> Matrix3<f64> {
    let (s, c) = angle_rad.sin_cos();
    Matrix3::new(c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0)
}

#[allow(clippy::too_many_arguments)]
fn solve_window(
    output_index: usize,
    center_path: &Path,
    center_frame: &str,
    stacked: &LinearImage,
    mask: Option<&SkyMask>,
    ps: &PlateSolveConfig,
    solved_optics: &mut Option<(Option<f64>, Option<f64>)>,
    prev_solve: &mut Option<(PlateSolution, Option<f64>)>,
    pool: Option<&rayon::ThreadPool>,
) -> WindowSolve {
    let meta = read_frame_meta(center_path).ok();
    let time_s = meta
        .as_ref()
        .and_then(|m| m.datetime_original.as_deref())
        .and_then(exif_datetime_seconds);
    let (blind_focal, pitch) = *solved_optics.get_or_insert_with(|| {
        let default_meta = FrameMeta::default();
        let m = meta.as_ref().unwrap_or(&default_meta);
        if let Some(o) = resolve_optics(m, &ps.optics, stacked.width, stacked.height) {
            (
                Some(focal_px(o.focal_length_mm as f64, o.pixel_pitch_um as f64)),
                Some(o.pixel_pitch_um as f64),
            )
        } else {
            (
                None,
                ps.optics
                    .pixel_pitch_um
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .or(m.focal_plane_pitch_um.filter(|v| v.is_finite() && *v > 0.0))
                    .map(|v| v as f64),
            )
        }
    });
    let stars = install_or_run(pool, || detect_for_solve(stacked, mask));
    let hint_attempt = prev_solve.as_ref().and_then(|(prev, prev_time)| {
        let (t_prev, t_cur) = ((*prev_time)?, time_s?);
        let dt = t_cur - t_prev;
        if dt > 0.0 && dt <= MAX_HINT_GAP_S {
            Some((prev.clone(), rz(SIDEREAL_RATE_RAD_S * dt) * prev.rotation_matrix()))
        } else {
            None
        }
    });
    let hinted_ok = hint_attempt.and_then(|(prev, hint)| {
        let input = SolveInput {
            stars: &stars,
            width: stacked.width,
            height: stacked.height,
            mask,
            focal_px: Some(prev.focal_px),
            pitch_um: pitch,
            epoch: None,
        };
        let opts = SolveOptions {
            budget: ps.budget,
            focal_sweep: FocalSweep::Off,
            hint: Some(hint),
            hint_lens: Some((prev.k1, prev.pp_shift_px)),
        };
        solve(&input, &ps.catalog, &opts).ok()
    });
    let result = match hinted_ok {
        Some(sol) => Ok(sol),
        None => {
            let input = SolveInput {
                stars: &stars,
                width: stacked.width,
                height: stacked.height,
                mask,
                focal_px: blind_focal,
                pitch_um: pitch,
                epoch: None,
            };
            let opts = SolveOptions {
                budget: ps.budget,
                focal_sweep: FocalSweep::Auto,
                hint: None,
                hint_lens: None,
            };
            solve(&input, &ps.catalog, &opts)
        }
    };
    match &result {
        Ok(sol) => {
            log::info!(
                "Window {} ({}): plate solved RA={:.3} Dec={:.3} matched={} hinted={} ({}ms)",
                output_index + 1,
                center_frame,
                sol.center_ra_deg,
                sol.center_dec_deg,
                sol.matched,
                sol.hinted,
                sol.elapsed_ms,
            );
            *prev_solve = Some((sol.clone(), time_s));
        }
        Err(err) => {
            log::info!(
                "Window {} ({}): plate solve failed: {}",
                output_index + 1,
                center_frame,
                err.reason,
            );
            *prev_solve = None;
        }
    }
    WindowSolve {
        output_index,
        center_frame: center_frame.to_string(),
        result,
    }
}

/// How start/end boundary frames are handled when `window_size > 1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeHandling {
    /// Only emit full windows of size `N`: yields `(M - N) / stride + 1` frames with uniform noise level.
    #[default]
    FullWindowsOnly,
    /// Emit an output frame centered on every stride step `0, stride, 2*stride, ...` by clamping the
    /// window at sequence boundaries (keeps exact 1:1 frame count when `stride == 1`).
    KeepFrameCount,
}

/// What to emit for a window whose reference frame has too few stars to align (daylight,
/// twilight, heavy cloud).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PassthroughMode {
    /// Pass the reference frame through untouched.
    #[default]
    ReferenceOnly,
    /// Combine the window's frames without alignment (lower noise; anything that moves blurs).
    UnalignedBlend,
}

/// Graceful handling of starless windows instead of reporting every neighbour as unaligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct PassthroughConfig {
    pub enabled: bool,
    /// A reference frame with fewer detected stars than this is treated as starless.
    pub min_stars: usize,
    pub mode: PassthroughMode,
}

impl Default for PassthroughConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            // No more than the aligner's own minimum: by default only windows that could not have
            // been aligned anyway are passed through.
            min_stars: 4,
            mode: PassthroughMode::ReferenceOnly,
        }
    }
}

impl PassthroughConfig {
    /// True when a window with this many reference stars should skip alignment.
    pub fn applies(&self, window_size: usize, ref_stars: usize) -> bool {
        self.enabled && window_size > 1 && ref_stars < self.min_stars
    }
}

/// Frames and transforms to stack for a starless window.
fn passthrough_inputs<'a>(
    mode: PassthroughMode,
    frames: &[&'a LinearImage],
    ref_rel: usize,
) -> (Vec<&'a LinearImage>, Vec<StarTransform>, usize) {
    match mode {
        PassthroughMode::ReferenceOnly => {
            (vec![frames[ref_rel]], vec![StarTransform::identity()], 0)
        }
        PassthroughMode::UnalignedBlend => (
            frames.to_vec(),
            vec![StarTransform::identity(); frames.len()],
            ref_rel,
        ),
    }
}

/// Optional direct FFmpeg video export settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoExportConfig {
    pub output_path: PathBuf,
    pub fps: u32,
    pub codec: VideoCodec,
    #[serde(default)]
    pub resolution: VideoResolution,
    #[serde(default)]
    pub aspect: VideoAspect,
    #[serde(default)]
    pub fit_mode: VideoFitMode,
    #[serde(default)]
    pub quality: VideoQuality,
}

/// Complete configuration for a Timelapse Stacker job.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackConfig {
    /// Number of consecutive frames to stack per output frame (`N >= 1`; 1 = no stacking).
    pub window_size: usize,
    /// Step between successive windows (`1` = smooth sliding window, `N` = disjoint chunks).
    pub stride: usize,
    /// Boundary behavior at the start/end of the sequence.
    pub edge_handling: EdgeHandling,
    /// Alignment & wide-angle local distortion mesh settings.
    pub align: AlignConfig,
    /// Star detection settings.
    pub star_detect: StarDetectConfig,
    /// Stacking & horizon blending settings.
    pub stack: StackParams,
    /// Feather radius in pixels applied to the Sky Mask before blending.
    pub mask_feather_px: f32,
    /// Automatic hot/cold pixel sigma threshold (`None` disables automatic removal).
    pub hot_pixel_sigma: Option<f32>,
    /// Assumed color space for non-RAW inputs (TIFF/PNG/JPEG).
    pub input_color: InputColorSpace,
    /// Output sequence format (16-bit TIFF, 16-bit PNG, or 8-bit JPEG).
    pub output_format: OutputFormat,
    /// Output transfer curve (sRGB, Rec.709, or Linear).
    pub output_gamma: OutputGamma,
    /// Optional output exposure adjustment in EV stops (default: 0.0).
    pub exposure_stops: f32,
    /// Whether to write image sequence files to `output_dir`.
    pub write_sequence: bool,
    /// Output filename prefix (e.g. `"stacked_"` -> `stacked_00001.tif`).
    pub output_prefix: String,
    /// Optional direct FFmpeg video export (streams stacked frames directly to ffmpeg).
    pub video_export: Option<VideoExportConfig>,
    /// Optional bonus Photoshop-compatible Layered TIFF containing only frames with detected meteor/sky trails.
    #[serde(default)]
    pub meteor_export: Option<MeteorExportConfig>,
    /// Add each meteor back to one output frame of a timelapse, found with this sensitivity. When
    /// the layers are written as well, their sensitivity counts for both. Ignored while
    /// [`StackConfig::keep_meteors_problem`] has something to say.
    #[serde(default)]
    pub keep_meteors: Option<MeteorSensitivity>,
    /// What an earlier search for the sky brought, so that it is not searched again.
    #[serde(skip)]
    pub found_scan_mask: Option<Arc<ScanMask>>,
    /// Stack every input frame into one image instead of a timelapse. While set, the window
    /// settings, sequence, video and meteor outputs and anti-flicker are ignored.
    #[serde(default)]
    pub single_image: Option<SingleImageConfig>,
    /// Non-destructive output orientation (applied on preview & export; never mutates source files).
    #[serde(default)]
    pub orientation: Orientation,
    /// Optional output watermark composited in output gamma/sRGB space (straight-alpha).
    #[serde(default)]
    pub watermark: WatermarkConfig,
    /// Runtime CPU thread budget and compute profile.
    #[serde(default)]
    pub compute: ComputeSettings,
    /// Starless / daylight window handling.
    #[serde(default)]
    pub passthrough: PassthroughConfig,
    /// Ramp-preserving anti-flicker (measured in a first pass, applied per input frame).
    #[serde(default)]
    pub flicker: FlickerConfig,
    /// Astro stage applied to every stacked output frame (each option independent, all off by default).
    #[serde(default)]
    pub astro: AstroConfig,
    /// Develop stage (tone, colour, curves) applied after the astro stage; off by default.
    #[serde(default)]
    pub develop: DevelopConfig,
    /// Holy Grail: metadata exposure-step compensation and develop keyframes.
    #[serde(default)]
    pub keyframes: KeyframeConfig,
    /// Layered local adjustments, applied right after the develop stage. Per sequence,
    /// like keyframes: stored in the sidecar, not in presets.
    #[serde(default)]
    pub masks: MaskStack,
    /// Part of the turned picture kept in every output, cut just before the watermark. Per
    /// sequence, like the mask layers: stored in the sidecar, not in presets.
    #[serde(default)]
    pub crop: Crop,
    /// Optional plate solving of each stacked window before the astro stage.
    #[serde(skip)]
    pub plate_solve: Option<PlateSolveConfig>,
    /// BlurXTerminator and NoiseXTerminator on each stacked window, before the astro stage.
    #[serde(default)]
    pub rc_astro: RcAstroSettings,
    /// The `rc-astro` program. Without it the tools stay off, whatever `rc_astro` says.
    #[serde(skip)]
    pub rc_astro_exe: Option<PathBuf>,
    /// The `ffmpeg` program for the video. `None` looks in the usual places.
    #[serde(skip)]
    pub ffmpeg_exe: Option<PathBuf>,
}

impl Default for StackConfig {
    fn default() -> Self {
        Self {
            window_size: 3,
            stride: 1,
            edge_handling: EdgeHandling::FullWindowsOnly,
            align: AlignConfig::default(),
            star_detect: StarDetectConfig::default(),
            stack: StackParams::default(),
            mask_feather_px: 12.0,
            hot_pixel_sigma: Some(5.0),
            input_color: InputColorSpace::Srgb,
            output_format: OutputFormat::Tiff16,
            output_gamma: OutputGamma::Srgb,
            exposure_stops: 0.0,
            write_sequence: true,
            output_prefix: "stacked_".to_string(),
            video_export: None,
            meteor_export: None,
            keep_meteors: None,
            found_scan_mask: None,
            single_image: None,
            orientation: Orientation::IDENTITY,
            watermark: WatermarkConfig::default(),
            compute: ComputeSettings::default(),
            passthrough: PassthroughConfig::default(),
            flicker: FlickerConfig::default(),
            astro: AstroConfig::default(),
            develop: DevelopConfig::default(),
            keyframes: KeyframeConfig::default(),
            masks: MaskStack::default(),
            crop: Crop::default(),
            plate_solve: None,
            rc_astro: RcAstroSettings::default(),
            rc_astro_exe: None,
            ffmpeg_exe: None,
        }
    }
}

impl StackConfig {
    /// Whether a run with these settings writes anything.
    pub fn has_output(&self) -> bool {
        self.single_image.is_some()
            || self.write_sequence
            || self.video_export.is_some()
            || self.meteor_export.is_some()
    }

    /// Why meteors cannot be kept with these settings; `None` when they can.
    pub fn keep_meteors_problem(&self) -> Option<&'static str> {
        if self.single_image.is_some() {
            Some("Meteors are kept in timelapses only.")
        } else if self.stack.mode == StackMode::Mean {
            Some("Mean shows each meteor in several frames. Choose Kappa-Sigma or Median to keep meteors.")
        } else if self.window_size < 3 {
            Some("Keeping meteors needs at least 3 frames per stack.")
        } else {
            None
        }
    }

    /// The meteor scan of a run: the sensitivity, where the layers go, and whether meteors are
    /// kept. `None` when nothing needs it.
    fn meteor_scan(&self, stacks: bool) -> Option<(MeteorExportConfig, bool)> {
        let keep = self.keep_meteors.filter(|_| stacks && self.keep_meteors_problem().is_none());
        let scan = self.meteor_export.clone().or_else(|| {
            let coord_mode = MeteorCoordMode::Original;
            keep.map(|sensitivity| MeteorExportConfig { output_path: PathBuf::new(), sensitivity, coord_mode })
        });
        scan.map(|scan| (scan, keep.is_some()))
    }

    /// Whether the star shape correction runs. BlurXTerminator corrects star shapes itself.
    pub fn star_correction_on(&self) -> bool {
        self.star_correction_wanted() && !(self.rc_astro.bxt_enabled && self.rc_astro_exe.is_some())
    }

    fn star_correction_wanted(&self) -> bool {
        self.astro.star_shape_enabled && self.astro.star_shape_strength > 1e-3
    }

    /// The report for a correction that was asked for but left to BlurXTerminator.
    fn star_correction_left_out(&self) -> Option<StarCorrectionReport> {
        (self.star_correction_wanted() && !self.star_correction_on()).then(StarCorrectionReport::left_to_bxt)
    }

    /// Whether a stack around a reference frame with this many stars shows the night sky.
    fn is_starry(&self, ref_stars: usize) -> bool {
        ref_stars >= self.passthrough.min_stars.max(4)
    }

    /// Check the RC Astro program and licences. `None` when no tool is to run.
    fn open_rc_astro(&self) -> Result<Option<RcAstro>> {
        match &self.rc_astro_exe {
            Some(exe) if self.rc_astro.is_active() => RcAstro::open(exe, self.rc_astro).map(Some),
            _ => Ok(None),
        }
    }

    /// The program that writes the video; `None` when no video is written.
    pub fn video_program(&self) -> Result<Option<PathBuf>> {
        if self.video_export.is_none() || self.single_image.is_some() {
            return Ok(None);
        }
        find_ffmpeg(self.ffmpeg_exe.as_deref()).map(Some).ok_or(TlError::FfmpegMissing)
    }

    /// Without ffmpeg, turn the video off when there is another output. Returns whether it did;
    /// an error means that the video was the only output.
    pub fn leave_out_video_without_ffmpeg(&mut self) -> Result<bool> {
        let Err(missing) = self.video_program() else {
            return Ok(false);
        };
        let video = self.video_export.take();
        if self.has_output() {
            return Ok(true);
        }
        self.video_export = video;
        Err(missing)
    }

    /// A single image, and its preview, keeps the brightness of the reference frame: it is one
    /// picture, and the frames are added to it one by one.
    fn stack_params(&self) -> StackParams {
        StackParams { match_reference: self.single_image.is_some(), ..self.stack }
    }

    /// The settings a run over `frames` input frames really uses. A single image stack is one
    /// window over all frames with every timelapse output off; anti-flicker evens out
    /// brightness between output frames, so it has nothing to do there.
    fn effective(&self, frames: usize) -> Result<Cow<'_, StackConfig>> {
        let Some(single) = &self.single_image else {
            return Ok(Cow::Borrowed(self));
        };
        if frames < 2 {
            return Err(TlError::InvalidConfig(format!(
                "A single image needs at least 2 frames, found {frames}"
            )));
        }
        if let Some(r) = single.ref_index.filter(|r| *r >= frames) {
            return Err(TlError::InvalidConfig(format!(
                "Reference frame {r} is outside the {frames} input frames"
            )));
        }
        Ok(Cow::Owned(StackConfig {
            window_size: frames,
            write_sequence: false,
            video_export: None,
            meteor_export: None,
            keep_meteors: None,
            flicker: FlickerConfig::default(),
            ..self.clone()
        }))
    }

    /// The files a run over `frames` input frames writes in `output_dir` or at the paths of its
    /// video and meteor layers, replacing what is there. Empty for a single image, which always
    /// takes a free name. The meteor file is only written when there are trails.
    pub fn output_files(&self, frames: usize, output_dir: &Path) -> Result<Vec<PathBuf>> {
        if self.single_image.is_some() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        if self.write_sequence || self.video_export.is_some() {
            let count = self.windows(frames)?.len();
            let count = if self.write_sequence { count } else { 0 };
            files.extend((0..count).map(|i| output_dir.join(self.sequence_file_name(i))));
        }
        files.extend(self.video_export.as_ref().map(|v| v.output_path.clone()));
        files.extend(self.meteor_export.as_ref().map(|m| m.output_path.clone()));
        Ok(files)
    }

    /// The first file of a run over `frames` input frames that would replace one of `sources`.
    /// Names are compared before paths are resolved, which would be slow for every frame.
    pub fn source_at_risk<'a>(
        &self,
        frames: usize,
        sources: impl IntoIterator<Item = &'a PathBuf>,
        output_dir: &Path,
    ) -> Option<PathBuf> {
        let outputs = self.output_files(frames, output_dir).ok()?;
        if outputs.is_empty() {
            return None;
        }
        let mut by_name: HashMap<String, Vec<&PathBuf>> = HashMap::new();
        for src in sources {
            by_name.entry(lower_file_name(src)).or_default().push(src);
        }
        for path in outputs {
            if !path.exists() {
                continue;
            }
            if let Some(same_name) = by_name.get(&lower_file_name(&path)) {
                let target = path.canonicalize().ok();
                if target.is_some() && same_name.iter().any(|s| s.canonicalize().ok() == target) {
                    return Some(path);
                }
            }
        }
        None
    }

    /// Whether the image sequence goes into a folder of the input frames, where the next run would
    /// take it for photos.
    pub fn writes_among_sources(&self, input_frames: &[PathBuf], output_dir: &Path) -> bool {
        if !self.write_sequence || self.single_image.is_some() || !output_dir.exists() {
            return false;
        }
        let Ok(out_canon) = output_dir.canonicalize() else {
            return false;
        };
        let mut seen: std::collections::HashSet<&Path> = std::collections::HashSet::new();
        for frame in input_frames {
            let Some(parent) = frame.parent() else {
                continue;
            };
            let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            if seen.insert(parent) && parent.canonicalize().ok().as_ref() == Some(&out_canon) {
                return true;
            }
        }
        false
    }

    fn sequence_file_name(&self, out_idx: usize) -> String {
        format!("{}{:05}.{}", self.output_prefix, out_idx + 1, self.output_format.extension())
    }

    fn windows(&self, frames: usize) -> Result<Vec<(usize, usize, usize)>> {
        match &self.single_image {
            Some(single) => Ok(vec![(0, frames, single.ref_index.unwrap_or(frames / 2))]),
            None => plan_windows(frames, self.window_size, self.stride, self.edge_handling),
        }
    }
}

/// Per-stage wall-clock timing breakdown collected during sequence processing.
#[derive(Clone, Copy, Debug, Default)]
pub struct StageTimings {
    pub calibration_masters_secs: f64,
    pub decode_calibrate_secs: f64,
    pub demosaic_secs: f64,
    pub star_detect_secs: f64,
    pub align_secs: f64,
    pub stack_secs: f64,
    pub write_secs: f64,
    pub meteor_detect_secs: f64,
    /// Anti-flicker first pass (brightness measurement of every input frame).
    pub flicker_measure_secs: f64,
    pub plate_solve_secs: f64,
    /// Learning the lens smear and the stars before the first output frame.
    pub star_prepare_secs: f64,
    /// Star shape correction of the output frames.
    pub star_correct_secs: f64,
    /// BlurXTerminator and NoiseXTerminator together.
    pub rc_astro_secs: f64,
    pub astro_secs: f64,
    pub develop_secs: f64,
    /// Layered local adjustments (included separately from `develop_secs`).
    pub masks_secs: f64,
}

/// Real-time progress update sent to CLI / GUI observers.
#[derive(Clone, Debug)]
pub struct ProgressUpdate {
    pub stage: String,
    pub completed_outputs: usize,
    pub total_outputs: usize,
    pub current_frame_name: String,
    pub matched_stars: usize,
    pub rms_error_px: f32,
    pub alignment_failures: usize,
    pub elapsed_secs: f64,
    pub frames_per_sec: f64,
    pub eta_secs: Option<f64>,
    pub rss_mb: Option<f64>,
    pub peak_rss_mb: Option<f64>,
}

/// Summary report returned upon successful sequence processing.
#[derive(Clone, Debug)]
pub struct RunReport {
    pub input_frames: usize,
    pub output_frames: usize,
    pub elapsed_secs: f64,
    pub avg_matched_stars: f32,
    pub avg_rms_error_px: f32,
    pub alignment_failures: usize,
    pub stage_timings: StageTimings,
    pub peak_rss_mb: Option<f64>,
    pub output_paths: Vec<PathBuf>,
    /// Single image runs: frames that went into the image, the reference included (0 otherwise).
    pub frames_combined: usize,
    /// Single image runs: RAM was short, so the image was stacked through a temporary file.
    pub in_parts: bool,
    pub meteor_report: Option<MeteorReport>,
    /// The meteors added back to the stacks. `None` when they are not kept.
    pub kept_meteors: Option<KeptMeteors>,
    /// What the user should know about the sky mask of the meteor scan.
    pub scan_mask_note: Option<String>,
    /// Output frames emitted through the starless passthrough path.
    pub passthrough_frames: usize,
    /// Input frames whose brightness was adjusted by metadata exposure-step compensation.
    pub exif_compensated_frames: usize,
    /// Keyframes naming a file that is not part of the sequence (ignored).
    pub unmatched_keyframes: Vec<String>,
    /// Compute backend actually used during the run (e.g. `"CPU"` or `"GPU (NVIDIA ... / Dx12)"`).
    pub compute_backend_used: String,
    /// Warning emitted when GPU execution failed or was unavailable and fell back to CPU.
    pub gpu_fallback_warning: Option<String>,
    /// Plate solve result for each stacked window (empty when plate solving is off).
    pub plate_solutions: Vec<WindowSolve>,
    /// Star colour calibration of each stacked window (empty when it is off).
    pub star_colors: Vec<WindowStarColor>,
    /// What the star shape correction did. `None` when it is off.
    pub star_correction: Option<StarCorrectionReport>,
}

/// Meteors that a run added back to its stacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptMeteors {
    pub count: usize,
    /// Names of the input frames they come from.
    pub frames: Vec<String>,
    /// Meteors of frames that are in no stack: left out, passed through or not aligned.
    pub not_placed: usize,
}

impl std::fmt::Display for KeptMeteors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let frames = self.frames.len();
        write!(f, "Meteors kept: {}", self.count)?;
        if frames > 0 {
            write!(f, " in {frames} frame{}", if frames == 1 { "" } else { "s" })?;
        }
        if self.not_placed > 0 {
            write!(f, ", {} could not be placed", self.not_placed)?;
        }
        Ok(())
    }
}

/// Result of a fast single-window preview (for instant Before/After GUI inspection).
#[derive(Clone, Debug)]
pub struct PreviewResult {
    pub reference_image: LinearImage,
    pub stacked_image: LinearImage,
    pub reference_stars: Vec<Star>,
    pub avg_inliers: usize,
    pub avg_rms_px: f32,
    pub alignment_failures: usize,
    pub elapsed_secs: f64,
    /// True when the window was starless and went through the passthrough path.
    pub passthrough: bool,
    /// Compute backend actually used for stacking this preview.
    pub compute_backend_used: String,
    /// Warning emitted if GPU stacking failed and fell back to CPU.
    pub gpu_fallback_warning: Option<String>,
    /// Catalog stars of the stacked frame, or why it has no plate solution. `None` when plate
    /// solving is off.
    pub star_color_refs: Option<std::result::Result<Arc<StarColorRefs>, String>>,
    /// `stacked_image` with the star shape correction at full strength.
    pub corrected_image: Option<LinearImage>,
    /// What the star shape correction did. `None` when it is off.
    pub star_correction: Option<StarCorrectionReport>,
    /// The light of the meteors that this picture gets in an export, if there are any. Not in
    /// `stacked_image`: it belongs after the astro stage, which the viewer applies.
    pub meteors: Option<Arc<MeteorLight>>,
    /// The mask that was searched for the meteor scan, to be used as
    /// [`StackConfig::found_scan_mask`] from now on.
    pub scan_mask: Option<Arc<ScanMask>>,
}

/// Compute the list of `(window_start, window_end_exclusive, ref_idx_in_window)` specs for a sequence.
pub fn plan_windows(
    num_frames: usize,
    window_size: usize,
    stride: usize,
    edge_handling: EdgeHandling,
) -> Result<Vec<(usize, usize, usize)>> {
    if window_size < 1 {
        return Err(TlError::InvalidConfig("window_size must be >= 1".into()));
    }
    if stride < 1 {
        return Err(TlError::InvalidConfig("stride must be >= 1".into()));
    }
    if num_frames == 0 {
        return Err(TlError::InvalidConfig("No input frames provided".into()));
    }
    let mut windows = Vec::new();
    match edge_handling {
        EdgeHandling::FullWindowsOnly => {
            if num_frames < window_size {
                return Err(TlError::InvalidConfig(format!(
                    "Need at least {} frames for window_size={}, found {}",
                    window_size, window_size, num_frames
                )));
            }
            let mut start = 0usize;
            while start + window_size <= num_frames {
                let end = start + window_size;
                let ref_rel = window_size / 2;
                windows.push((start, end, ref_rel));
                start += stride;
            }
        }
        EdgeHandling::KeepFrameCount => {
            let half_left = window_size / 2;
            let half_right = window_size - half_left - 1;
            let mut center = 0usize;
            while center < num_frames {
                let start = center.saturating_sub(half_left);
                let end = (center + half_right + 1).min(num_frames);
                let ref_rel = center - start;
                windows.push((start, end, ref_rel));
                center += stride;
            }
        }
    }
    Ok(windows)
}

struct CachedFrame {
    index: usize,
    image: LinearImage,
    stars: Vec<Star>,
    /// Stars of the sky alone, for the meteor scan, when `stars` also holds lights on the ground.
    sky_stars: Option<Vec<Star>>,
}

impl CachedFrame {
    fn scan_stars(&self) -> &[Star] {
        self.sky_stars.as_ref().unwrap_or(&self.stars)
    }
}

fn decode_and_calibrate_frame_timed(
    path: &Path,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    cfg: &StackConfig,
) -> Result<(LinearImage, f64, f64)> {
    let t_dc = Instant::now();
    let decoded = decode_frame(path, cfg.input_color)?;
    match decoded {
        DecodedFrame::Bayer(mut bayer) => {
            calibrate_bayer(&mut bayer, dark, flat, cfg.hot_pixel_sigma)?;
            let dc_secs = t_dc.elapsed().as_secs_f64();
            let t_dm = Instant::now();
            let img = demosaic_bayer(&bayer);
            let dm_secs = t_dm.elapsed().as_secs_f64();
            Ok((img, dc_secs, dm_secs))
        }
        DecodedFrame::LinearRgb(mut rgb) => {
            calibrate_rgb(&mut rgb, dark, flat, cfg.hot_pixel_sigma)?;
            let dc_secs = t_dc.elapsed().as_secs_f64();
            Ok((rgb, dc_secs, 0.0))
        }
    }
}

/// Decode and calibrate a frame and apply its brightness gain.
fn load_frame(
    path: &Path,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    cfg: &StackConfig,
    gain: f32,
) -> Result<(LinearImage, f64, f64)> {
    let (mut img, dc_secs, dm_secs) = decode_and_calibrate_frame_timed(path, dark, flat, cfg)?;
    apply_gain_in_place(&mut img, gain);
    Ok((img, dc_secs, dm_secs))
}

fn decode_and_calibrate_frame(
    path: &Path,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    cfg: &StackConfig,
) -> Result<LinearImage> {
    Ok(decode_and_calibrate_frame_timed(path, dark, flat, cfg)?.0)
}

/// Load, calibrate, demosaic, and star-detect a single frame once.
pub fn load_prepared_frame(
    path: &Path,
    dark: Option<&MasterDark>,
    flat: Option<&MasterFlat>,
    mask_for_stars: Option<&SkyMask>,
    cfg: &StackConfig,
) -> Result<(LinearImage, Vec<Star>)> {
    let image = decode_and_calibrate_frame(path, dark, flat, cfg)?;
    let stars = if cfg.window_size > 1 {
        detect_stars(&image, mask_for_stars, &cfg.star_detect)
    } else {
        Vec::new()
    };
    Ok((image, stars))
}

/// Build Master Dark & Master Flat by streaming calibration files one at a time in bounded RAM.
pub fn build_calibration_masters(
    dark_paths: &[PathBuf],
    flat_paths: &[PathBuf],
    input_color: InputColorSpace,
) -> Result<(Option<MasterDark>, Option<MasterFlat>)> {
    let master_dark = if !dark_paths.is_empty() {
        Some(build_master_dark_from_paths(dark_paths, input_color)?)
    } else {
        None
    };

    let master_flat = if !flat_paths.is_empty() {
        Some(build_master_flat_from_paths(flat_paths, input_color)?)
    } else {
        None
    };

    Ok((master_dark, master_flat))
}

/// Stream-process an entire timelapse sequence using a bounded Ring Buffer of size `window_size`.
/// Every input frame is decoded, calibrated, demosaiced, and star-detected **at most once**.
#[allow(clippy::too_many_arguments)]
pub fn process_sequence(
    input_frames: &[PathBuf],
    output_dir: &Path,
    sky_mask: Option<&SkyMask>,
    dark_paths: &[PathBuf],
    flat_paths: &[PathBuf],
    cfg: &StackConfig,
    cancel: Option<Arc<AtomicBool>>,
    mut on_progress: impl FnMut(ProgressUpdate),
) -> Result<RunReport> {
    let t0 = Instant::now();
    let effective = cfg.effective(input_frames.len())?;
    let cfg = effective.as_ref();
    let windows = cfg.windows(input_frames.len())?;
    if !cfg.has_output() {
        return Err(no_output_error());
    }
    let sources = input_frames.iter().chain(dark_paths).chain(flat_paths);
    if let Some(path) = cfg.source_at_risk(input_frames.len(), sources, output_dir) {
        return Err(TlError::WouldReplaceSource { path });
    }
    cfg.video_program()?;

    let init_mem = process_memory_mb();
    on_progress(ProgressUpdate {
        stage: "Building calibration masters...".into(),
        completed_outputs: 0,
        total_outputs: windows.len(),
        current_frame_name: String::new(),
        matched_stars: 0,
        rms_error_px: 0.0,
        alignment_failures: 0,
        elapsed_secs: t0.elapsed().as_secs_f64(),
        frames_per_sec: 0.0,
        eta_secs: None,
        rss_mb: init_mem.map(|m| m.rss_mb),
        peak_rss_mb: init_mem.map(|m| m.peak_rss_mb),
    });
    let t_cal = Instant::now();
    let (master_dark, master_flat) = cfg
        .compute
        .run_in_pool(|| build_calibration_masters(dark_paths, flat_paths, cfg.input_color))?;
    let cal_secs = t_cal.elapsed().as_secs_f64();

    let mut report = process_sequence_with_masters(
        input_frames,
        output_dir,
        sky_mask,
        master_dark.as_ref(),
        master_flat.as_ref(),
        cfg,
        cancel,
        on_progress,
    )?;
    report.stage_timings.calibration_masters_secs = cal_secs;
    report.elapsed_secs = t0.elapsed().as_secs_f64();
    Ok(report)
}

/// Stream-process a timelapse sequence using pre-built/cached `MasterDark` and `MasterFlat`.
#[allow(clippy::too_many_arguments)]
pub fn process_sequence_with_masters(
    input_frames: &[PathBuf],
    output_dir: &Path,
    sky_mask: Option<&SkyMask>,
    master_dark: Option<&MasterDark>,
    master_flat: Option<&MasterFlat>,
    cfg: &StackConfig,
    cancel: Option<Arc<AtomicBool>>,
    mut on_progress: impl FnMut(ProgressUpdate),
) -> Result<RunReport> {
    let t0 = Instant::now();
    let effective = cfg.effective(input_frames.len())?;
    let cfg = effective.as_ref();
    if !cfg.has_output() {
        return Err(no_output_error());
    }
    if let Some(path) = cfg.source_at_risk(input_frames.len(), input_frames, output_dir) {
        return Err(TlError::WouldReplaceSource { path });
    }
    let ffmpeg = cfg.video_program()?;
    let single = cfg.single_image.as_ref();
    let mut frames_combined = 0usize;
    let mut in_parts = false;

    let is_meteor_only =
        !cfg.write_sequence && cfg.video_export.is_none() && cfg.meteor_export.is_some();
    let windows = if is_meteor_only {
        if input_frames.len() < 2 {
            return Err(TlError::InvalidConfig(
                "Need at least 2 frames for meteor trail detection".into(),
            ));
        }
        // The scan looks at the frames around each frame itself.
        plan_windows(input_frames.len(), 2, 1, EdgeHandling::KeepFrameCount)?
    } else {
        cfg.windows(input_frames.len())?
    };

    let rc_astro = if is_meteor_only { None } else { cfg.open_rc_astro()? };

    if cfg.write_sequence {
        std::fs::create_dir_all(output_dir)?;
    }

    // Load optional watermark once for the entire sequence (skipped in meteor-only mode)
    let loaded_watermark: Option<LoadedWatermark> = if !is_meteor_only && cfg.watermark.is_active()
    {
        let wm_path = cfg.watermark.image_path.as_ref().expect("checked by is_active");
        Some(LoadedWatermark::load_from_path(wm_path)?)
    } else {
        None
    };
    let wm_pair = loaded_watermark.as_ref().map(|wm| (wm, &cfg.watermark));
    let worker_pool = cfg.compute.build_pool();

    // Holds the frames of the active window only, and those the meteor scan still needs.
    let mut ring: VecDeque<CachedFrame> = VecDeque::new();
    let mut tf_cache: HashMap<(usize, usize), StarTransform> = HashMap::new();
    let mut prepared_mask: Option<SkyMask> = None;
    // The mask of the meteor scan, at the size of the frames.
    let mut prepared_scan_mask: Option<SkyMask> = None;
    let mut video_writer: Option<FfmpegVideoWriter> = None;
    let mut meteor_tracker: Option<MeteorTracker> = None;
    let mut scan_alignments: Option<Alignments> = None;
    // While meteors are searched, every frame is loaded and scanned once, in order.
    let scan = cfg.meteor_scan(!is_meteor_only);
    let scan_on = scan.is_some();
    let mut kept = scan.as_ref().and_then(|(_, keep)| keep.then(KeptMeteors::default));
    let (mut loaded, mut next_scan) = (0usize, 0usize);
    let mut output_paths = Vec::with_capacity(if is_meteor_only { 0 } else { windows.len() });
    let mut total_inliers = 0usize;
    let mut total_rms = 0.0f64;
    let mut align_samples = 0usize;
    let mut total_alignment_failures = 0usize;
    let mut expected_dims: Option<(u32, u32)> = None;
    let mut timings = StageTimings::default();
    let mut passthrough_frames = 0usize;
    let mut astro_state = AstroState::default();
    let mut plate_solutions: Vec<WindowSolve> = Vec::new();
    let mut star_colors: Vec<WindowStarColor> = Vec::new();
    let mut correction = (cfg.star_correction_on() && !is_meteor_only).then(CorrectionRun::default);
    let mut solve_backoff = SolveBackoff::default();
    let mut prev_solve: Option<(PlateSolution, Option<f64>)> = None;
    let mut solved_optics: Option<(Option<f64>, Option<f64>)> = None;

    // Holy Grail step compensation comes first: anti-flicker then measures frames that
    // already have their steps removed, so the two never correct the same jump twice.
    let exif_gains: Option<Arc<Vec<f32>>> = if cfg.keyframes.exif_compensation && !is_meteor_only {
        let gains = install_or_run(worker_pool.as_ref(), || sequence_exif_gains(input_frames));
        gains.iter().any(|g| (g - 1.0).abs() > 1e-4).then_some(gains)
    } else {
        None
    };
    let exif_compensated_frames = exif_gains
        .as_ref()
        .map_or(0, |g| g.iter().filter(|v| (**v - 1.0).abs() > 1e-4).count());
    let resolved_keyframes = cfg.keyframes.resolve(input_frames);
    // Alpha planes of the mask layers: built for the first output frame, reused for the rest.
    let mut mask_planes: Option<MaskPlanes> = None;

    let flicker_gains: Option<Vec<f32>> =
        if cfg.flicker.is_active() && !is_meteor_only && input_frames.len() >= 3 {
            let t_fl = Instant::now();
            // Same rule as the stack itself: in all-sky mode a leftover painted mask is ignored.
            let gains = measure_flicker_gains(
                input_frames,
                (
                    sky_mask.filter(|_| cfg.stack.ground_mode != GroundMode::AllSky),
                    exif_gains.as_ref().map(|g| g.as_slice()),
                ),
                cfg,
                worker_pool.as_ref(),
                cancel.as_ref(),
                (t0, windows.len()),
                &mut on_progress,
            )?;
            timings.flicker_measure_secs = t_fl.elapsed().as_secs_f64();
            Some(gains)
        } else {
            None
        };
    let scan_mask = if scan_on {
        let t_md = Instant::now();
        if searches_the_sky(sky_mask, cfg) {
            let stage = "Finding the sky for the meteor scan".into();
            on_progress(preparation_progress(stage, &input_frames[0], windows.len(), t0));
        }
        let found = install_or_run(worker_pool.as_ref(), || {
            find_scan_mask(input_frames, sky_mask, cfg, cancel.as_deref())
        })?;
        timings.meteor_detect_secs += t_md.elapsed().as_secs_f64();
        found
    } else {
        ScanMask::default()
    };
    let gain_for = |idx: usize| {
        exif_gains.as_ref().map_or(1.0, |g| g[idx]) * flicker_gains.as_ref().map_or(1.0, |g| g[idx])
    };
    if let Some(run) = correction.as_mut().filter(|_| single.is_none()) {
        let t_prep = Instant::now();
        let stacker = RangeStacker {
            keep: None,
            frames: input_frames,
            dark: master_dark,
            flat: master_flat,
            sky_mask,
            cfg,
            gain: &gain_for,
            cancel: cancel.as_deref(),
            size_and_mask: OnceLock::new(),
        };
        let mut on_step = |stage: String, path: &Path| {
            on_progress(preparation_progress(stage, path, windows.len(), t0));
        };
        run.learn(&learn_lens_smear(&stacker, worker_pool.as_ref(), &mut on_step)?);
        if let Some((_, first_end, _)) = windows.first().filter(|_| run.has_map()) {
            meet_the_stars(run, &stacker, *first_end, worker_pool.as_ref(), &mut on_step)?;
        }
        timings.star_prepare_secs = t_prep.elapsed().as_secs_f64();
    }
    let mut gpu_stages = 0usize;
    let mut fallback_stages = 0usize;
    let mut gpu_label: Option<String> = None;
    let mut gpu_fallback_warning: Option<String> = None;
    let mut record_compute = |info: ComputeRunInfo| {
        if info.used_gpu {
            gpu_stages += 1;
            gpu_label = Some(info.backend_label);
        } else if info.fallback_warning.is_some() {
            fallback_stages += 1;
        }
        if gpu_fallback_warning.is_none() {
            gpu_fallback_warning = info.fallback_warning;
        }
    };

    let longest_window = windows.iter().map(|(start, end, _)| end - start).max().unwrap_or(1);
    // Behind the last window only the scan goes on, to the last frame.
    let rest = (input_frames.len(), input_frames.len(), 0);
    for (out_idx, &(win_start, win_end, ref_rel)) in windows.iter().chain(scan_on.then_some(&rest)).enumerate() {
        if let Some(flag) = &cancel {
            if flag.load(Ordering::Relaxed) {
                return Err(TlError::Cancelled);
            }
        }

        let forget = |ring: &mut VecDeque<CachedFrame>, next_scan: usize| {
            let scan_start = if scan_on { next_scan.saturating_sub(SCAN_REACH) } else { win_start };
            let first = win_start.min(scan_start);
            while ring.front().is_some_and(|f| f.index < first) {
                ring.pop_front();
            }
        };
        forget(&mut ring, next_scan);
        tf_cache.retain(|&(a, b), _| a >= win_start && b >= win_start);

        // Load any missing frames in `[win_start, win_end)`. A single image keeps only its
        // reference here and loads the others one by one while stacking.
        let (load_start, load_end) = match single {
            Some(_) => (win_start + ref_rel, win_start + ref_rel + 1),
            None if scan_on => (loaded, (win_end + SCAN_REACH).min(input_frames.len())),
            None => (win_start, win_end),
        };
        for (frame_idx, path) in input_frames.iter().enumerate().take(load_end).skip(load_start) {
            if ring.iter().any(|c| c.index == frame_idx) {
                continue;
            }
            if let Some(flag) = &cancel {
                if flag.load(Ordering::Relaxed) {
                    return Err(TlError::Cancelled);
                }
            }

            let (image, dc_secs, dm_secs) = install_or_run(worker_pool.as_ref(), || {
                load_frame(path, master_dark, master_flat, cfg, gain_for(frame_idx))
            })?;
            timings.decode_calibrate_secs += dc_secs;
            timings.demosaic_secs += dm_secs;

            match expected_dims {
                None => {
                    expected_dims = Some((image.width, image.height));
                    prepare_first_frame_outputs(
                        (image.width, image.height),
                        sky_mask,
                        &scan_mask,
                        scan.as_ref(),
                        ffmpeg.as_deref(),
                        cfg,
                        &mut prepared_mask,
                        &mut prepared_scan_mask,
                        &mut video_writer,
                        &mut scan_alignments,
                        &mut meteor_tracker,
                        &mut timings,
                    )?;
                }
                Some((ew, eh)) => {
                    if image.width != ew || image.height != eh {
                        return Err(TlError::DimensionMismatch {
                            expected_w: ew,
                            expected_h: eh,
                            got_w: image.width,
                            got_h: image.height,
                        });
                    }
                }
            }

            // Detect stars only AFTER image dimensions are verified against prepared_mask
            let t_sd = Instant::now();
            let stars = if cfg.window_size > 1 || scan_on || correction.is_some() {
                install_or_run(worker_pool.as_ref(), || {
                    detect_stars(&image, prepared_mask.as_ref(), &cfg.star_detect)
                })
            } else {
                Vec::new()
            };
            let sky_stars = install_or_run(worker_pool.as_ref(), || {
                sky_stars(&image, prepared_mask.as_ref(), prepared_scan_mask.as_ref(), cfg)
            });
            timings.star_detect_secs += t_sd.elapsed().as_secs_f64();

            let frame = CachedFrame { index: frame_idx, image, stars, sky_stars };
            if let Some(tracker) = meteor_tracker.as_mut() {
                tracker.record_frame_stars(frame_idx, frame.scan_stars());
            }
            ring.push_back(frame);
            loaded = loaded.max(frame_idx + 1);

            if let (Some(tracker), Some(alignments)) = (meteor_tracker.as_mut(), &scan_alignments) {
                let t_md = Instant::now();
                let ready = if loaded == input_frames.len() { loaded } else { loaded.saturating_sub(SCAN_REACH) };
                while next_scan < ready {
                    let near: Vec<_> = ring.iter().map(|c| (c.index, &c.image, c.scan_stars())).collect();
                    let name = file_name(&input_frames[next_scan]);
                    install_or_run(worker_pool.as_ref(), || {
                        scan_among((next_scan, name), &near, prepared_scan_mask.as_ref(), alignments, tracker);
                    });
                    next_scan += 1;
                }
                forget(&mut ring, next_scan);
                alignments.forget_before(next_scan.saturating_sub(SCAN_REACH));
                timings.meteor_detect_secs += t_md.elapsed().as_secs_f64();
            }
        }
        if out_idx == windows.len() {
            break;
        }

        // Gather references for the current window from the ring buffer
        let win_frames: Vec<&CachedFrame> = ring
            .iter()
            .filter(|c| c.index >= win_start && c.index < win_end)
            .collect();
        let ref_frame = win_frames[if single.is_some() { 0 } else { ref_rel }];
        let (w, h) = (ref_frame.image.width, ref_frame.image.height);

        // Align every neighbor frame in the window to the center reference frame;
        // frames that fail alignment are excluded rather than stacked unaligned.
        let mut aligned_imgs: Vec<&LinearImage> = Vec::with_capacity(win_frames.len());
        let mut aligned_transforms: Vec<StarTransform> = Vec::with_capacity(win_frames.len());
        // The number of each aligned frame in the sequence.
        let mut aligned_frames: Vec<usize> = Vec::with_capacity(win_frames.len());
        let mut aligned_ref_rel = 0usize;
        let mut win_inliers_sum = 0usize;
        let mut win_rms_sum = 0.0f32;
        let mut win_neighbors = 0usize;
        let mut win_alignment_failures = 0usize;

        let passthrough = !is_meteor_only
            && cfg
                .passthrough
                .applies(cfg.window_size, ref_frame.stars.len());
        if passthrough {
            passthrough_frames += 1;
        }
        let single_result = match single {
            Some(single) => {
                let total = input_frames.len();
                let job = SingleStack {
                    cfg,
                    single,
                    output_dir,
                    total,
                    ref_index: ref_frame.index,
                    reference: &ref_frame.image,
                    ref_stars: &ref_frame.stars,
                    mask: prepared_mask.as_ref(),
                    passthrough: passthrough.then_some(cfg.passthrough.mode),
                    cancel: cancel.as_deref(),
                    pool: worker_pool.as_ref(),
                };
                let mut load = |idx: usize, timings: &mut StageTimings| {
                    let (image, dc_secs, dm_secs) = install_or_run(worker_pool.as_ref(), || {
                        load_frame(&input_frames[idx], master_dark, master_flat, cfg, gain_for(idx))
                    })?;
                    timings.decode_calibrate_secs += dc_secs;
                    timings.demosaic_secs += dm_secs;
                    Ok(image)
                };
                let (mut loaded, mut last) = (0, ref_frame.index);
                let result = job.run(&mut timings, &mut load, &mut |step| {
                    let stage = match step {
                        SingleStep::MeasuringLens(done, of, index) => {
                            last = index;
                            format!("Measuring the lens: frame {done}/{of}")
                        }
                        SingleStep::Loaded(count, index) => {
                            (loaded, last) = (count, index);
                            format!("Loading frame {count}/{total}")
                        }
                        SingleStep::Combining(_, 1) => format!("Stacking {total} frames"),
                        SingleStep::Combining(part, parts) => {
                            format!("Stacking {total} frames: part {part}/{parts}")
                        }
                    };
                    let path = &input_frames[last];
                    on_progress(single_image_progress(stage, loaded, total, path, t0));
                })?;
                win_neighbors = result.aligned;
                win_inliers_sum = result.matches_sum;
                win_rms_sum = result.rms_sum;
                win_alignment_failures = result.failures;
                total_alignment_failures += result.failures;
                frames_combined = result.frames_combined;
                in_parts = result.in_parts;
                Some(result)
            }
            None => None,
        };
        if passthrough && single.is_none() {
            let imgs: Vec<&LinearImage> = win_frames.iter().map(|c| &c.image).collect();
            (aligned_imgs, aligned_transforms, aligned_ref_rel) =
                passthrough_inputs(cfg.passthrough.mode, &imgs, ref_rel);
        }

        let t_align = Instant::now();
        if !passthrough && single.is_none() {
            let aligned = align_window_frames(
                out_idx,
                &win_frames,
                ref_rel,
                ref_frame,
                (w, h),
                cfg,
                &mut tf_cache,
            );
            aligned_imgs = aligned.images;
            aligned_transforms = aligned.transforms;
            aligned_frames = aligned.frames;
            aligned_ref_rel = aligned.ref_rel;
            win_inliers_sum = aligned.inliers_sum;
            win_rms_sum = aligned.rms_sum;
            win_neighbors = aligned.neighbors;
            win_alignment_failures = aligned.failures;
            total_alignment_failures += aligned.failures;
        }
        timings.align_secs += t_align.elapsed().as_secs_f64();

        let avg_inliers = win_inliers_sum
            .checked_div(win_neighbors)
            .unwrap_or(ref_frame.stars.len());
        let avg_rms = if win_neighbors > 0 {
            win_rms_sum / win_neighbors as f32
        } else {
            0.0
        };
        if win_neighbors > 0 {
            total_inliers += win_inliers_sum;
            total_rms += win_rms_sum as f64;
            align_samples += win_neighbors;
        }

        let cur_name = input_frames[ref_frame.index]
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        if !is_meteor_only {
            let t_stack = Instant::now();
            // A starless window has no sky motion to separate from the ground.
            let stack_mask = prepared_mask.as_ref().filter(|_| !passthrough);
            let (mut stacked, stack_info) = match single_result {
                Some(result) => (result.image, result.compute),
                None => install_or_run(worker_pool.as_ref(), || {
                    stack_window_with_compute(
                        &aligned_imgs,
                        &aligned_transforms,
                        aligned_ref_rel,
                        stack_mask,
                        &cfg.stack_params(),
                        cfg.compute.compute_mode,
                    )
                }),
            };
            record_compute(stack_info);
            timings.stack_secs += t_stack.elapsed().as_secs_f64();

            // The meteors of the frames that belong to this output, against the plain stack.
            let mut meteor_light = MeteorLight::default();
            if let (Some(kept), Some(tracker)) = (kept.as_mut().filter(|_| !passthrough), &meteor_tracker) {
                let t_md = Instant::now();
                let stack = StackedFrames {
                    numbers: &aligned_frames,
                    images: &aligned_imgs,
                    transforms: &aligned_transforms,
                    reference: aligned_ref_rel,
                    plain: &stacked,
                    mask: stack_mask,
                    params: cfg.stack_params(),
                };
                let mine = |frame: usize| owner(&windows, frame) == Some(out_idx);
                let (light, placed) = install_or_run(worker_pool.as_ref(), || {
                    stack.meteors(tracker, mine, prepared_scan_mask.as_ref())
                });
                meteor_light = light;
                for (frame, count) in placed {
                    kept.count += count;
                    kept.frames.push(file_name(&input_frames[frame]).to_string());
                }
                timings.meteor_detect_secs += t_md.elapsed().as_secs_f64();
            }

            // Plate solve before the astro stage when enabled.
            let mut color_refs = None;
            if let Some(ps) = cfg
                .plate_solve
                .as_ref()
                .filter(|ps| ps.every_window || !solve_backoff.skip_next())
            {
                let t_ps = Instant::now();
                let center_path = &input_frames[win_start + ref_rel];
                let solved = solve_window(
                    out_idx,
                    center_path,
                    &cur_name,
                    &stacked,
                    prepared_mask.as_ref(),
                    ps,
                    &mut solved_optics,
                    &mut prev_solve,
                    worker_pool.as_ref(),
                );
                solve_backoff.record(solved.result.is_ok(), t_ps.elapsed());
                if cfg.astro.wants_plate_solution() {
                    color_refs = solved.result.as_ref().ok().map(|sol| {
                        StarColorRefs::new(sol, &ps.catalog, stacked.width, stacked.height)
                    });
                }
                plate_solutions.push(solved);
                timings.plate_solve_secs += t_ps.elapsed().as_secs_f64();
            }

            // Star shape correction: on the plain stack, before any tool that cleans the noise.
            if let Some(run) = correction.as_mut() {
                let t_sc = Instant::now();
                let old_end = if out_idx > 0 { windows[out_idx - 1].1 } else { win_start };
                let window = WindowStars {
                    reference: &ref_frame.stars,
                    new_share: (win_end - old_end.max(win_start)) as f32 / longest_window as f32,
                    frames_share: (win_end - win_start) as f32 / longest_window as f32,
                };
                if cfg.is_starry(ref_frame.stars.len()) {
                    install_or_run(worker_pool.as_ref(), || {
                        let window = single.is_none().then_some(window);
                        run.correct(&mut stacked, prepared_mask.as_ref(), cfg.astro.star_shape_strength, window)
                    });
                } else {
                    run.skip();
                }
                timings.star_correct_secs += t_sc.elapsed().as_secs_f64();
            }

            // RC Astro: on linear data, and before the star tools so that they measure the
            // cleaned picture. Meteor scan and plate solving have used the plain stack.
            if let Some(rc) = &rc_astro {
                let t_rc = Instant::now();
                install_or_run(worker_pool.as_ref(), || {
                    rc.apply(&mut stacked, prepared_mask.as_ref(), passthrough, cancel.as_deref())
                })
                .map_err(|e| match e {
                    TlError::RcAstro(m) => TlError::RcAstro(format!("{cur_name}: {m}")),
                    other => other,
                })?;
                timings.rc_astro_secs += t_rc.elapsed().as_secs_f64();
            }

            // Astro stage: after the meteor scan (which compares against the plain stack),
            // before orientation, so the sky mask still lines up.
            if cfg.astro.is_active() {
                let t_astro = Instant::now();
                install_or_run(worker_pool.as_ref(), || {
                    apply_astro_with_refs(
                        &mut stacked,
                        prepared_mask.as_ref(),
                        &cfg.astro,
                        &mut astro_state,
                        color_refs.as_ref(),
                    )
                });
                if let Some(result) = astro_state.star_color() {
                    star_colors.push(WindowStarColor {
                        output_index: out_idx,
                        center_frame: cur_name.to_string(),
                        result,
                    });
                }
                timings.astro_secs += t_astro.elapsed().as_secs_f64();
            }

            // The tools above never see the meteors; the colours below apply to them as well.
            meteor_light.add_to(&mut stacked, Orientation::IDENTITY);

            apply_window_develop_and_masks(
                &mut stacked,
                ref_frame.index,
                sky_mask,
                cfg,
                &resolved_keyframes,
                &mut mask_planes,
                worker_pool.as_ref(),
                &mut timings,
                &mut record_compute,
            );

            save_window_outputs(
                &stacked,
                out_idx,
                single,
                output_dir,
                cfg,
                wm_pair,
                &plate_solutions,
                &mut video_writer,
                cancel.as_deref(),
                worker_pool.as_ref(),
                &mut output_paths,
                &mut timings,
            )?;
        }

        let completed = out_idx + 1;
        let elapsed_secs = t0.elapsed().as_secs_f64();
        let frames_per_sec = completed as f64 / elapsed_secs.max(1e-6);
        let remaining = windows.len().saturating_sub(completed);
        let eta_secs = if completed > 0 && remaining > 0 {
            Some((remaining as f64) / frames_per_sec.max(1e-6))
        } else if remaining == 0 {
            Some(0.0)
        } else {
            None
        };
        let mem = process_memory_mb();

        let stage = if is_meteor_only {
            format!("Scanning meteors {}/{}", completed, windows.len())
        } else {
            format!("Stacking window {}/{}", completed, windows.len())
        };
        // Single image runs count loaded frames, plus one step for the image itself.
        let (stage, completed, total) = match single {
            Some(_) => ("Image saved".into(), input_frames.len() + 1, input_frames.len() + 1),
            None => (stage, completed, windows.len()),
        };
        on_progress(ProgressUpdate {
            stage,
            completed_outputs: completed,
            total_outputs: total,
            current_frame_name: cur_name,
            matched_stars: avg_inliers,
            rms_error_px: avg_rms,
            alignment_failures: win_alignment_failures,
            elapsed_secs,
            frames_per_sec,
            eta_secs,
            rss_mb: mem.map(|m| m.rss_mb),
            peak_rss_mb: mem.map(|m| m.peak_rss_mb),
        });
    }

    if let Some(vw) = video_writer {
        let t_finish = Instant::now();
        vw.finish()?;
        timings.write_secs += t_finish.elapsed().as_secs_f64();
    }

    if let (Some(kept), Some(tracker)) = (&mut kept, &meteor_tracker) {
        kept.not_placed = tracker.meteor_count() - kept.count;
    }
    let meteor_report = match meteor_tracker.take().filter(|_| cfg.meteor_export.is_some()) {
        Some(tracker) => Some(finalize_meteor_report(
            tracker,
            input_frames.len(),
            windows.len(),
            t0,
            worker_pool.as_ref(),
            &mut on_progress,
            &mut timings,
        )?),
        None => None,
    };

    let compute_backend_used = match (gpu_stages, fallback_stages) {
        (g, f) if g > 0 && f > 0 => format!(
            "{} ({f} stage(s) fell back to CPU)",
            gpu_label.unwrap_or_else(|| "GPU".to_string())
        ),
        (g, _) if g > 0 => gpu_label.unwrap_or_else(|| "GPU".to_string()),
        (_, f) if f > 0 => "CPU (fallback)".to_string(),
        _ => "CPU".to_string(),
    };
    let final_mem = process_memory_mb();
    Ok(RunReport {
        input_frames: input_frames.len(),
        output_frames: if is_meteor_only { 0 } else { windows.len() },
        elapsed_secs: t0.elapsed().as_secs_f64(),
        avg_matched_stars: if align_samples > 0 {
            total_inliers as f32 / align_samples as f32
        } else {
            0.0
        },
        avg_rms_error_px: if align_samples > 0 {
            (total_rms / align_samples as f64) as f32
        } else {
            0.0
        },
        alignment_failures: total_alignment_failures,
        stage_timings: timings,
        peak_rss_mb: final_mem.map(|m| m.peak_rss_mb),
        output_paths,
        frames_combined,
        in_parts,
        meteor_report,
        kept_meteors: kept,
        scan_mask_note: scan_mask.note,
        passthrough_frames,
        exif_compensated_frames,
        unmatched_keyframes: resolved_keyframes.unmatched.clone(),
        compute_backend_used,
        gpu_fallback_warning,
        plate_solutions,
        star_colors,
        star_correction: correction.map(CorrectionRun::report).or_else(|| cfg.star_correction_left_out().filter(|_| !is_meteor_only)),
    })
}

fn no_output_error() -> TlError {
    TlError::InvalidConfig(
        "No output enabled: enable image sequence, video export, or meteor layer export.".into(),
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_first_frame_outputs(
    (width, height): (u32, u32),
    sky_mask: Option<&SkyMask>,
    scan_mask: &ScanMask,
    scan: Option<&(MeteorExportConfig, bool)>,
    ffmpeg: Option<&Path>,
    cfg: &StackConfig,
    prepared_mask: &mut Option<SkyMask>,
    prepared_scan_mask: &mut Option<SkyMask>,
    video_writer: &mut Option<FfmpegVideoWriter>,
    scan_alignments: &mut Option<Alignments>,
    meteor_tracker: &mut Option<MeteorTracker>,
    timings: &mut StageTimings,
) -> Result<()> {
    if sky_mask.is_some() {
        *prepared_mask = prepare_mask(sky_mask, width, height, cfg);
    }
    *prepared_scan_mask = scan_mask.mask.as_ref().map(|m| fit_mask(m, width, height, cfg));
    if let (Some(vcfg), Some(ffmpeg)) = (&cfg.video_export, ffmpeg) {
        let t_vw = Instant::now();
        let (vid_w, vid_h) = cfg.crop.output_dimensions((width, height), cfg.orientation);
        *video_writer = Some(FfmpegVideoWriter::spawn_with_options(
            ffmpeg,
            &vcfg.output_path,
            vid_w,
            vid_h,
            vcfg.fps,
            vcfg.codec,
            vcfg.resolution,
            vcfg.aspect,
            vcfg.fit_mode,
            vcfg.quality,
            cfg.output_gamma,
            cfg.exposure_stops,
        )?);
        timings.write_secs += t_vw.elapsed().as_secs_f64();
    }
    if let Some((mcfg, _)) = scan {
        *scan_alignments = Some(Alignments::new(cfg.align, (width, height)));
        let tracker = MeteorTracker::new(
            mcfg.clone(),
            cfg.align,
            width,
            height,
            cfg.output_gamma,
            cfg.exposure_stops,
        )
        .with_orientation(cfg.orientation)
        .with_crop(cfg.crop.pixels((width, height), cfg.orientation));
        let layers = cfg.meteor_export.is_some();
        *meteor_tracker = Some(if layers { tracker } else { tracker.without_layers() });
    }
    Ok(())
}

struct WindowAlignment<'a> {
    images: Vec<&'a LinearImage>,
    transforms: Vec<StarTransform>,
    frames: Vec<usize>,
    ref_rel: usize,
    inliers_sum: usize,
    rms_sum: f32,
    neighbors: usize,
    failures: usize,
}

fn align_window_frames<'a>(
    out_idx: usize,
    win_frames: &[&'a CachedFrame],
    ref_rel: usize,
    ref_frame: &CachedFrame,
    (w, h): (u32, u32),
    cfg: &StackConfig,
    tf_cache: &mut HashMap<(usize, usize), StarTransform>,
) -> WindowAlignment<'a> {
    let mut out = WindowAlignment {
        images: Vec::with_capacity(win_frames.len()),
        transforms: Vec::with_capacity(win_frames.len()),
        frames: Vec::with_capacity(win_frames.len()),
        ref_rel: 0,
        inliers_sum: 0,
        rms_sum: 0.0,
        neighbors: 0,
        failures: 0,
    };
    for (k, cf) in win_frames.iter().enumerate() {
        if k == ref_rel {
            out.ref_rel = out.images.len();
            out.frames.push(cf.index);
            out.images.push(&cf.image);
            out.transforms.push(StarTransform::identity());
        } else if let Some(cached_tf) = tf_cache.get(&(ref_frame.index, cf.index)).cloned() {
            out.inliers_sum += cached_tf.inlier_count;
            out.rms_sum += cached_tf.rms_error_px;
            out.neighbors += 1;
            out.frames.push(cf.index);
            out.images.push(&cf.image);
            out.transforms.push(cached_tf);
        } else {
            match align_stars(&ref_frame.stars, &cf.stars, w, h, &cfg.align) {
                Ok(tf) => {
                    out.inliers_sum += tf.inlier_count;
                    out.rms_sum += tf.rms_error_px;
                    out.neighbors += 1;
                    if tf.local_mesh.is_none() {
                        if let Some(inv_h) = tf.homography.try_inverse() {
                            tf_cache.entry((cf.index, ref_frame.index)).or_insert(
                                StarTransform {
                                    homography: inv_h,
                                    local_mesh: None,
                                    inlier_count: tf.inlier_count,
                                    rms_error_px: tf.rms_error_px,
                                    lens: None,
                                },
                            );
                        }
                    }
                    out.frames.push(cf.index);
                    out.images.push(&cf.image);
                    out.transforms.push(tf);
                }
                Err(e) => {
                    log::warn!(
                        "Window {}: skipping unaligned frame {} (ref {}): {}",
                        out_idx + 1,
                        cf.index,
                        ref_frame.index,
                        e
                    );
                    out.failures += 1;
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn apply_window_develop_and_masks(
    stacked: &mut LinearImage,
    ref_index: usize,
    sky_mask: Option<&SkyMask>,
    cfg: &StackConfig,
    resolved_keyframes: &ResolvedKeyframes,
    mask_planes: &mut Option<MaskPlanes>,
    worker_pool: Option<&rayon::ThreadPool>,
    timings: &mut StageTimings,
    record_compute: &mut dyn FnMut(ComputeRunInfo),
) {
    // Develop & local adjustment layers (sensor orientation, before final rotate/flip).
    // When GPU is active, both stages fuse into a single GPU upload/readback pass.
    let dev_needed =
        cfg.develop.is_active() || (cfg.develop.enabled && !resolved_keyframes.is_empty());
    let mask_needed = cfg.masks.is_active();
    if mask_needed {
        let (mw, mh) = (stacked.width, stacked.height);
        if !mask_planes.as_ref().is_some_and(|p| p.matches(&cfg.masks, mw, mh)) {
            let t_mb = Instant::now();
            install_or_run(worker_pool, || {
                // In All-Sky mode the painted mask is ignored everywhere: all sky.
                let sky = sky_mask.filter(|_| cfg.stack.ground_mode != GroundMode::AllSky);
                *mask_planes = Some(MaskPlanes::build(&cfg.masks, mw, mh, sky));
            });
            timings.masks_secs += t_mb.elapsed().as_secs_f64();
        }
    }
    if dev_needed && mask_needed && should_attempt_gpu(cfg.compute.compute_mode, stacked.pixel_count()) {
        let t_dev = Instant::now();
        let develop = resolved_keyframes.develop_for(&cfg.develop, ref_index);
        let info = install_or_run(worker_pool, || {
            apply_develop_and_masks_with_compute(
                stacked,
                &develop,
                None,
                mask_planes
                    .as_ref()
                    .map(|p| (&cfg.masks, p, Orientation::IDENTITY)),
                cfg.compute.compute_mode,
            )
        });
        record_compute(info);
        timings.develop_secs += t_dev.elapsed().as_secs_f64();
        return;
    }
    if dev_needed {
        let t_dev = Instant::now();
        let develop = resolved_keyframes.develop_for(&cfg.develop, ref_index);
        if should_attempt_gpu(cfg.compute.compute_mode, stacked.pixel_count()) {
            let info = install_or_run(worker_pool, || {
                apply_develop_and_masks_with_compute(
                    stacked,
                    &develop,
                    None,
                    None,
                    cfg.compute.compute_mode,
                )
            });
            record_compute(info);
        } else {
            install_or_run(worker_pool, || apply_develop(stacked, &develop, None));
        }
        timings.develop_secs += t_dev.elapsed().as_secs_f64();
    }
    if mask_needed {
        let t_masks = Instant::now();
        if let Some(planes) = mask_planes.as_ref() {
            if should_attempt_gpu(cfg.compute.compute_mode, stacked.pixel_count()) {
                let off_dev = DevelopConfig::default();
                let info = install_or_run(worker_pool, || {
                    apply_develop_and_masks_with_compute(
                        stacked,
                        &off_dev,
                        None,
                        Some((&cfg.masks, planes, Orientation::IDENTITY)),
                        cfg.compute.compute_mode,
                    )
                });
                record_compute(info);
            } else {
                install_or_run(worker_pool, || {
                    planes.apply(stacked, &cfg.masks, Orientation::IDENTITY);
                });
            }
        }
        timings.masks_secs += t_masks.elapsed().as_secs_f64();
    }
}

#[allow(clippy::too_many_arguments)]
fn save_window_outputs(
    stacked: &LinearImage,
    out_idx: usize,
    single: Option<&SingleImageConfig>,
    output_dir: &Path,
    cfg: &StackConfig,
    wm_pair: Option<(&LoadedWatermark, &WatermarkConfig)>,
    plate_solutions: &[WindowSolve],
    video_writer: &mut Option<FfmpegVideoWriter>,
    cancel: Option<&AtomicBool>,
    worker_pool: Option<&rayon::ThreadPool>,
    output_paths: &mut Vec<PathBuf>,
    timings: &mut StageTimings,
) -> Result<()> {
    let t_write = Instant::now();
    let oriented_owned = if cfg.orientation.is_identity() {
        None
    } else {
        Some(install_or_run(worker_pool, || {
            cfg.orientation.apply_to_image(stacked)
        }))
    };
    let oriented = oriented_owned.as_ref().unwrap_or(stacked);
    let crop = cfg.crop.pixels((stacked.width, stacked.height), cfg.orientation);
    let cropped = crop.map(|part| install_or_run(worker_pool, || part.cut(oriented)));
    let export_img = cropped.as_ref().unwrap_or(oriented);
    // FITS output carries the plate solution of this window.
    let wcs = plate_solutions
        .last()
        .filter(|ws| cfg.output_format == OutputFormat::Fits32 && ws.output_index == out_idx)
        .and_then(|ws| ws.result.as_ref().ok())
        .map(|sol| wcs_cards(sol, stacked.width, stacked.height, cfg.orientation, crop));
    let save = |path: &Path| match &wcs {
        Some(cards) => {
            std::fs::create_dir_all(output_dir)?;
            write_fits(path, export_img, 2f32.powf(cfg.exposure_stops), cards)
        }
        None => save_image_with_watermark(
            export_img,
            path,
            cfg.output_format,
            cfg.output_gamma,
            cfg.exposure_stops,
            wm_pair,
        ),
    };
    if let Some(single) = single {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(TlError::Cancelled);
        }
        std::fs::create_dir_all(output_dir)?;
        // The free name is picked only now, so queued jobs never choose the same one.
        let out_path = unique_output_path(
            output_dir,
            &sanitize_stem(&single.file_stem),
            cfg.output_format.extension(),
        );
        install_or_run(worker_pool, || save(&out_path))?;
        output_paths.push(out_path);
    }
    if cfg.write_sequence {
        let out_path = output_dir.join(cfg.sequence_file_name(out_idx));
        install_or_run(worker_pool, || save(&out_path))?;
        output_paths.push(out_path);
    }
    if let Some(vw) = video_writer.as_mut() {
        install_or_run(worker_pool, || {
            vw.write_frame_with_watermark(export_img, wm_pair)
        })?;
    }
    timings.write_secs += t_write.elapsed().as_secs_f64();
    Ok(())
}

fn finalize_meteor_report(
    tracker: MeteorTracker,
    total_frames: usize,
    total_outputs: usize,
    t0: Instant,
    worker_pool: Option<&rayon::ThreadPool>,
    on_progress: &mut impl FnMut(ProgressUpdate),
    timings: &mut StageTimings,
) -> Result<MeteorReport> {
    let t_md = Instant::now();
    let mem = process_memory_mb();
    on_progress(ProgressUpdate {
        stage: "Finalizing & writing meteor layers TIFF...".into(),
        completed_outputs: total_outputs,
        total_outputs,
        current_frame_name: String::new(),
        matched_stars: 0,
        rms_error_px: 0.0,
        alignment_failures: 0,
        elapsed_secs: t0.elapsed().as_secs_f64(),
        frames_per_sec: 0.0,
        eta_secs: Some(0.0),
        rss_mb: mem.map(|m| m.rss_mb),
        peak_rss_mb: mem.map(|m| m.peak_rss_mb),
    });
    let report = install_or_run(worker_pool, || tracker.finalize(total_frames))?;
    timings.meteor_detect_secs += t_md.elapsed().as_secs_f64();
    Ok(report)
}

/// Progress before the first output frame.
fn preparation_progress(stage: String, path: &Path, total_outputs: usize, t0: Instant) -> ProgressUpdate {
    ProgressUpdate {
        completed_outputs: 0,
        total_outputs,
        frames_per_sec: 0.0,
        ..single_image_progress(stage, 0, 0, path, t0)
    }
}

/// Progress while a single image stack loads its `total` frames. The image itself counts as
/// one more step.
fn single_image_progress(
    stage: String,
    loaded: usize,
    total: usize,
    path: &Path,
    t0: Instant,
) -> ProgressUpdate {
    let elapsed_secs = t0.elapsed().as_secs_f64();
    let frames_per_sec = loaded as f64 / elapsed_secs.max(1e-6);
    let mem = process_memory_mb();
    ProgressUpdate {
        stage,
        completed_outputs: loaded,
        total_outputs: total + 1,
        current_frame_name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        matched_stars: 0,
        rms_error_px: 0.0,
        alignment_failures: 0,
        elapsed_secs,
        frames_per_sec,
        // The stacking time is not known yet, so no estimate is better than a wrong one.
        eta_secs: None,
        rss_mb: mem.map(|m| m.rss_mb),
        peak_rss_mb: mem.map(|m| m.peak_rss_mb),
    }
}

/// Anti-flicker first pass: one brightness value per input frame, then one gain per frame.
/// Frames are decoded a few at a time and dropped again, so peak memory is a handful of
/// decoded frames regardless of sequence length.
fn measure_flicker_gains(
    input_frames: &[PathBuf],
    (sky_mask, input_gains): (Option<&SkyMask>, Option<&[f32]>),
    cfg: &StackConfig,
    pool: Option<&rayon::ThreadPool>,
    cancel: Option<&Arc<AtomicBool>>,
    (t0, total_outputs): (Instant, usize),
    on_progress: &mut impl FnMut(ProgressUpdate),
) -> Result<Vec<f32>> {
    const MAX_PARALLEL_DECODES: usize = 4;
    let batch = cfg.compute.effective_threads().clamp(1, MAX_PARALLEL_DECODES);
    let mut lumas = Vec::with_capacity(input_frames.len());
    for chunk in input_frames.chunks(batch) {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(TlError::Cancelled);
        }
        let measured: Result<Vec<f32>> = install_or_run(pool, || {
            chunk
                .par_iter()
                .map(|path| {
                    decode_frame(path, cfg.input_color)
                        .map(|frame| measure_frame_luma(&frame, sky_mask))
                })
                .collect()
        });
        lumas.extend(measured?);
        let mem = process_memory_mb();
        on_progress(ProgressUpdate {
            stage: format!(
                "Measuring brightness {}/{}",
                lumas.len(),
                input_frames.len()
            ),
            completed_outputs: 0,
            total_outputs,
            current_frame_name: String::new(),
            matched_stars: 0,
            rms_error_px: 0.0,
            alignment_failures: 0,
            elapsed_secs: t0.elapsed().as_secs_f64(),
            frames_per_sec: 0.0,
            eta_secs: None,
            rss_mb: mem.map(|m| m.rss_mb),
            peak_rss_mb: mem.map(|m| m.peak_rss_mb),
        });
    }
    // Measure the sequence as it will be stacked: with any earlier input gain applied.
    if let Some(gains) = input_gains {
        for (l, g) in lumas.iter_mut().zip(gains) {
            *l *= g;
        }
    }
    Ok(deflicker_gains(&lumas, &cfg.flicker))
}

/// The stars the meteor scan aligns by, when those of the stack may be lights on the ground.
fn sky_stars(
    image: &LinearImage,
    mask: Option<&SkyMask>,
    scan_mask: Option<&SkyMask>,
    cfg: &StackConfig,
) -> Option<Vec<Star>> {
    let scan_only = scan_mask.filter(|m| mask.is_none_or(SkyMask::is_all_sky) && !m.is_all_sky());
    scan_only.map(|scan_mask| detect_stars(image, Some(scan_mask), &cfg.star_detect))
}

/// Scans the frame with this number and name against the frames around it, which are among
/// `frames` as far as they exist, in order: number, picture and stars.
fn scan_among(
    (index, name): (usize, &str),
    frames: &[(usize, &LinearImage, &[Star])],
    mask: Option<&SkyMask>,
    alignments: &Alignments,
    tracker: &mut MeteorTracker,
) {
    let near: Vec<_> = frames.iter().filter(|f| f.0.abs_diff(index) <= SCAN_REACH).collect();
    let Some(centre) = near.iter().position(|f| f.0 == index) else {
        return;
    };
    let between = |a: usize, b: usize| alignments.get((near[a].0, near[a].2), (near[b].0, near[b].2));
    let around = Around { frames: near.iter().map(|f| f.1).collect(), centre, between: &between };
    tracker.scan_frame(index, name, &around, mask);
}

fn lower_file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("")
}

/// The frames of one stack and what came out of it.
struct StackedFrames<'a> {
    /// The number of each frame in the sequence.
    numbers: &'a [usize],
    images: &'a [&'a LinearImage],
    transforms: &'a [StarTransform],
    /// Position of the reference frame.
    reference: usize,
    plain: &'a LinearImage,
    mask: Option<&'a SkyMask>,
    params: StackParams,
}

impl StackedFrames<'_> {
    /// The light of the meteors in the frames that are `mine`, and how many each of them gave.
    fn meteors(
        &self,
        tracker: &MeteorTracker,
        mine: impl Fn(usize) -> bool,
        scan_mask: Option<&SkyMask>,
    ) -> (MeteorLight, Vec<(usize, usize)>) {
        let (mut light, mut placed) = (MeteorLight::default(), Vec::new());
        let frames = self.numbers.iter().enumerate().filter(|(_, number)| mine(**number));
        let found: Vec<_> = frames.map(|(k, number)| (k, *number, tracker.meteors_of(*number))).collect();
        if found.iter().all(|(.., lines)| lines.is_empty()) {
            return (light, placed);
        }
        let offsets = sky_offsets(self.images, self.reference, self.params.mask_in_use(self.mask), &self.params);
        for (k, number, lines) in found {
            let from = Cut {
                frame: self.images[k],
                from_reference: (k != self.reference).then_some(&self.transforms[k]),
                offset: offsets[k],
                plain_stack: self.plain,
                mask: scan_mask,
            };
            let count = light.cut(&from, &lines);
            if count > 0 {
                placed.push((number, count));
            }
        }
        (light, placed)
    }
}

/// Stacks single ranges of frames, for the preview and for the preparation of an export.
struct RangeStacker<'a> {
    frames: &'a [PathBuf],
    dark: Option<&'a MasterDark>,
    flat: Option<&'a MasterFlat>,
    sky_mask: Option<&'a SkyMask>,
    cfg: &'a StackConfig,
    /// Brightness gain of each input frame.
    gain: &'a (dyn Fn(usize) -> f32 + Sync),
    cancel: Option<&'a AtomicBool>,
    keep: Option<KeepMeteors>,
    /// The size of the first frame, and `sky_mask` made for it. All frames must have that size.
    size_and_mask: OnceLock<((u32, u32), Option<SkyMask>)>,
}

/// The meteors to cut out for a single stack.
struct KeepMeteors {
    scan: MeteorExportConfig,
    mask: Option<Arc<SkyMask>>,
    /// Frames of the stack whose meteors it gets.
    frames: Vec<usize>,
}

struct RangeStack {
    image: LinearImage,
    meteors: MeteorLight,
    compute: ComputeRunInfo,
    reference: LinearImage,
    ref_stars: Vec<Star>,
    /// Too few stars to align anything: the image is what the passthrough setting makes of it.
    passthrough: bool,
    /// Frames aligned to the reference, with the sums of their matched stars and RMS errors.
    aligned: usize,
    matches_sum: usize,
    rms_sum: f32,
    failures: usize,
}

impl RangeStacker<'_> {
    fn mask(&self) -> Option<&SkyMask> {
        self.size_and_mask.get().and_then(|(_, mask)| mask.as_ref())
    }

    fn stop_if_cancelled(&self) -> Result<()> {
        match self.cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(TlError::Cancelled),
            _ => Ok(()),
        }
    }

    /// Stack the frames `start..end` aligned to frame `reference`. `starry_only` gives `None` for
    /// a reference without a night sky, before the other frames are read.
    fn stack(&self, (start, end): (usize, usize), reference: usize, starry_only: bool) -> Result<Option<RangeStack>> {
        let cfg = self.cfg;
        let load = |idx: usize| -> Result<(LinearImage, Vec<Star>)> {
            self.stop_if_cancelled()?;
            let (image, _, _) = load_frame(&self.frames[idx], self.dark, self.flat, cfg, (self.gain)(idx))?;
            let (w, h) = (image.width, image.height);
            let ((expected_w, expected_h), mask) =
                self.size_and_mask.get_or_init(|| ((w, h), prepare_mask(self.sky_mask, w, h, cfg)));
            if (w, h) != (*expected_w, *expected_h) {
                return Err(TlError::DimensionMismatch {
                    expected_w: *expected_w,
                    expected_h: *expected_h,
                    got_w: w,
                    got_h: h,
                });
            }
            let stars = if cfg.window_size > 1 || cfg.star_correction_on() {
                detect_stars(&image, mask.as_ref(), &cfg.star_detect)
            } else {
                Vec::new()
            };
            Ok((image, stars))
        };
        let (ref_image, ref_stars) = load(reference)?;
        let (w, h) = (ref_image.width, ref_image.height);
        if starry_only && !cfg.is_starry(ref_stars.len()) {
            return Ok(None);
        }
        let mut others = Vec::with_capacity(end - start);
        for idx in (start..end).filter(|idx| *idx != reference) {
            let (image, stars) = load(idx)?;
            others.push((idx, image, stars));
        }
        self.stop_if_cancelled()?;

        let passthrough = cfg.passthrough.applies(cfg.window_size, ref_stars.len());
        let mut numbers = Vec::with_capacity(end - start);
        let (mut aligned, mut matches_sum, mut rms_sum, mut failures) = (0, 0, 0.0f32, 0);
        let (images, transforms, ref_rel) = if passthrough {
            let mut images: Vec<&LinearImage> = others.iter().map(|(_, image, _)| image).collect();
            images.insert(reference - start, &ref_image);
            passthrough_inputs(cfg.passthrough.mode, &images, reference - start)
        } else {
            let mut images = Vec::with_capacity(end - start);
            let mut transforms = Vec::with_capacity(end - start);
            let mut ref_rel = None;
            for (idx, image, stars) in &others {
                if *idx > reference && ref_rel.is_none() {
                    ref_rel = Some(images.len());
                    numbers.push(reference);
                    images.push(&ref_image);
                    transforms.push(StarTransform::identity());
                }
                match align_stars(&ref_stars, stars, w, h, &cfg.align) {
                    Ok(tf) => {
                        matches_sum += tf.inlier_count;
                        rms_sum += tf.rms_error_px;
                        aligned += 1;
                        numbers.push(*idx);
                        images.push(image);
                        transforms.push(tf);
                    }
                    Err(e) => {
                        log::warn!("Skipping unaligned frame {idx} (ref {reference}): {e}");
                        failures += 1;
                    }
                }
            }
            let ref_rel = ref_rel.unwrap_or_else(|| {
                numbers.push(reference);
                images.push(&ref_image);
                transforms.push(StarTransform::identity());
                images.len() - 1
            });
            (images, transforms, ref_rel)
        };
        let (image, compute) = stack_window_with_compute(
            &images,
            &transforms,
            ref_rel,
            self.mask().filter(|_| !passthrough),
            &cfg.stack_params(),
            cfg.compute.compute_mode,
        );
        self.stop_if_cancelled()?;
        let meteors = match self.keep.as_ref().filter(|_| !passthrough) {
            Some(keep) => {
                let stack = StackedFrames {
                    numbers: &numbers,
                    images: &images,
                    transforms: &transforms,
                    reference: ref_rel,
                    plain: &image,
                    mask: self.mask(),
                    params: cfg.stack_params(),
                };
                let mut loaded: Vec<_> = others.iter().map(|(idx, image, stars)| (*idx, image, &stars[..])).collect();
                loaded.push((reference, &ref_image, &ref_stars));
                self.meteors(keep, &stack, loaded, load)?
            }
            None => MeteorLight::default(),
        };
        drop(images);
        Ok(Some(RangeStack {
            image,
            meteors,
            compute,
            reference: ref_image,
            ref_stars,
            passthrough,
            aligned,
            matches_sum,
            rms_sum,
            failures,
        }))
    }

    /// Scans as a run does, and cuts the meteors out against the plain stack. `loaded` holds the
    /// frames of the stack; those around them are read with `load`.
    fn meteors(
        &self,
        keep: &KeepMeteors,
        stack: &StackedFrames,
        loaded: Vec<(usize, &LinearImage, &[Star])>,
        load: impl Fn(usize) -> Result<(LinearImage, Vec<Star>)>,
    ) -> Result<MeteorLight> {
        let (w, h) = (stack.plain.width, stack.plain.height);
        let near = |idx: &usize| keep.frames.iter().any(|f| f.abs_diff(*idx) <= SCAN_REACH);
        let missing = (0..self.frames.len()).filter(near).filter(|idx| loaded.iter().all(|f| f.0 != *idx));
        let around = missing.map(|idx| load(idx).map(|(image, stars)| (idx, image, stars))).collect::<Result<Vec<_>>>()?;
        let around = around.iter().map(|(idx, image, stars)| (*idx, image, &stars[..]));
        let mut frames: Vec<_> = loaded.into_iter().chain(around).filter(|f| near(&f.0)).collect();
        frames.sort_by_key(|f| f.0);

        let mask = keep.mask.as_ref().map(|m| fit_mask(m, w, h, self.cfg));
        let sky: Vec<_> = frames.iter().map(|f| sky_stars(f.1, self.mask(), mask.as_ref(), self.cfg)).collect();
        for (frame, sky) in frames.iter_mut().zip(&sky) {
            frame.2 = sky.as_deref().unwrap_or(frame.2);
        }
        let alignments = Alignments::new(self.cfg.align, (w, h));
        let mut tracker =
            MeteorTracker::new(keep.scan.clone(), self.cfg.align, w, h, OutputGamma::Linear, 0.0).without_layers();
        for &frame in &keep.frames {
            self.stop_if_cancelled()?;
            scan_among((frame, ""), &frames, mask.as_ref(), &alignments, &mut tracker);
        }
        Ok(stack.meteors(&tracker, |frame| keep.frames.contains(&frame), mask.as_ref()).0)
    }
}

/// Learn the lens smear from a few stacks spread over the sequence.
fn learn_lens_smear(
    stacker: &RangeStacker<'_>,
    pool: Option<&rayon::ThreadPool>,
    on_step: &mut dyn FnMut(String, &Path),
) -> Result<Vec<PartialMap>> {
    let ranges = learning_ranges(stacker.frames.len(), stacker.cfg.window_size);
    let wanted = ranges.len().min(LEARN_STACKS);
    let mut parts: Vec<PartialMap> = Vec::with_capacity(wanted);
    for (start, end) in ranges {
        let useful = parts.iter().filter(|part| part.enough()).count();
        if useful == wanted || parts.iter().any(PartialMap::too_small) {
            break;
        }
        let reference = start + (end - start) / 2;
        on_step(format!("Learning the lens smear: stack {}/{wanted}", useful + 1), &stacker.frames[reference]);
        let part = install_or_run(pool, || {
            let stack = stacker.stack((start, end), reference, true)?;
            Ok(stack.map(|s| PartialMap::learn(&SkyFrame::new(&s.image, stacker.mask()))))
        });
        match part {
            Ok(part) => parts.extend(part),
            Err(e @ (TlError::Cancelled | TlError::DimensionMismatch { .. })) => return Err(e),
            // The export itself reports a frame that it needs and cannot read.
            Err(e) => log::warn!("Star shape correction: frames {start} to {end} are left out: {e}"),
        }
    }
    Ok(parts)
}

/// Show the tracker the stacks after the first output window, so that the first output frame is
/// corrected as well as the later ones.
fn meet_the_stars(
    run: &mut CorrectionRun,
    stacker: &RangeStacker<'_>,
    first_window_end: usize,
    pool: Option<&rayon::ThreadPool>,
    on_step: &mut dyn FnMut(String, &Path),
) -> Result<()> {
    let ranges = warmup_ranges(first_window_end, stacker.frames.len(), stacker.cfg.window_size);
    for (k, (start, end)) in ranges.iter().copied().enumerate() {
        let reference = start + (end - start) / 2;
        let stage = format!("Preparing the star correction: stack {}/{}", k + 1, ranges.len());
        on_step(stage, &stacker.frames[reference]);
        let stack = install_or_run(pool, || {
            let stack = stacker.stack((start, end), reference, true)?;
            if let Some(stack) = &stack {
                let window = WindowStars { reference: &stack.ref_stars, new_share: 1.0, frames_share: 1.0 };
                run.warm_up(&stack.image, stacker.mask(), window);
            }
            Ok(stack.is_some())
        });
        match stack {
            Ok(true) => {}
            Ok(false) => run.skip(),
            Err(e @ (TlError::Cancelled | TlError::DimensionMismatch { .. })) => return Err(e),
            Err(e) => {
                log::warn!("Star shape correction: frames {start} to {end} are left out: {e}");
                run.skip();
            }
        }
    }
    Ok(())
}

/// Fast single-window preview around `center_idx` (for GUI Before/After split inspection).
pub fn preview_single_window(
    input_frames: &[PathBuf],
    center_idx: usize,
    sky_mask: Option<&SkyMask>,
    dark_paths: &[PathBuf],
    flat_paths: &[PathBuf],
    cfg: &StackConfig,
) -> Result<PreviewResult> {
    if cfg.window_size < 1 {
        return Err(TlError::InvalidConfig("window_size must be >= 1".into()));
    }
    if input_frames.is_empty() {
        return Err(TlError::InvalidConfig("No input frames provided".into()));
    }
    let (master_dark, master_flat) = cfg
        .compute
        .run_in_pool(|| build_calibration_masters(dark_paths, flat_paths, cfg.input_color))?;
    preview_single_window_with_masters(
        input_frames,
        center_idx,
        sky_mask,
        master_dark.as_ref(),
        master_flat.as_ref(),
        cfg,
    )
}

/// Fast single-window preview around `center_idx` using pre-built/cached calibration masters.
/// Runs inside the bounded worker pool described by `cfg.compute`.
pub fn preview_single_window_with_masters(
    input_frames: &[PathBuf],
    center_idx: usize,
    sky_mask: Option<&SkyMask>,
    master_dark: Option<&MasterDark>,
    master_flat: Option<&MasterFlat>,
    cfg: &StackConfig,
) -> Result<PreviewResult> {
    cfg.compute.run_in_pool(|| {
        preview_single_window_in_current_pool(
            input_frames,
            center_idx,
            sky_mask,
            master_dark,
            master_flat,
            cfg,
        )
    })
}

fn preview_single_window_in_current_pool(
    input_frames: &[PathBuf],
    center_idx: usize,
    sky_mask: Option<&SkyMask>,
    master_dark: Option<&MasterDark>,
    master_flat: Option<&MasterFlat>,
    cfg: &StackConfig,
) -> Result<PreviewResult> {
    let t0 = Instant::now();
    if cfg.window_size < 1 {
        return Err(TlError::InvalidConfig("window_size must be >= 1".into()));
    }
    if input_frames.is_empty() {
        return Err(TlError::InvalidConfig("No input frames provided".into()));
    }
    let center = center_idx.min(input_frames.len() - 1);
    let half_l = cfg.window_size / 2;
    let start = center.saturating_sub(half_l);
    let end = (start + cfg.window_size).min(input_frames.len());
    let start = end.saturating_sub(cfg.window_size);
    let rc_astro = cfg.open_rc_astro()?;

    // Same Holy Grail step compensation as the export, so the preview shows export brightness.
    let exif_gains = cfg
        .keyframes
        .exif_compensation
        .then(|| sequence_exif_gains(input_frames));
    let mut found = ScanMask::default();
    let mut keep = None;
    if let Some((scan, true)) = cfg.meteor_scan(true) {
        found = find_scan_mask(input_frames, sky_mask, cfg, None)?;
        // A frame that is the reference of an output shows what that output gets.
        let windows = cfg.windows(input_frames.len()).unwrap_or_default();
        let output = windows.iter().position(|(start, _, reference)| start + reference == center);
        let frames = match output {
            Some(_) => (start..end).filter(|&frame| owner(&windows, frame) == output).collect(),
            None => vec![center],
        };
        keep = Some(KeepMeteors { scan, mask: found.mask.clone(), frames });
    }
    let stacker = RangeStacker {
        keep,
        frames: input_frames,
        dark: master_dark,
        flat: master_flat,
        sky_mask,
        cfg,
        gain: &|idx| exif_gains.as_ref().map_or(1.0, |gains| gains[idx]),
        cancel: None,
        size_and_mask: OnceLock::new(),
    };
    let stack = stacker.stack((start, end), center, false)?.expect("starless stacks are wanted too");
    let prepared_mask = stacker.mask();
    let (mut stacked, passthrough) = (stack.image, stack.passthrough);
    let (w, h) = (stacked.width, stacked.height);
    let star_color_refs = cfg.plate_solve.as_ref().map(|ps| {
        let path = &input_frames[center];
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        solve_window(0, path, name, &stacked, prepared_mask, ps, &mut None, &mut None, None)
            .result
            .map(|sol| Arc::new(StarColorRefs::new(&sol, &ps.catalog, w, h)))
            .map_err(|e| e.reason)
    });
    // At full strength: the viewer mixes both pictures.
    let mut correction = cfg.star_correction_on().then(CorrectionRun::default);
    let mut corrected = None;
    if let Some(run) = correction.as_mut().filter(|_| cfg.is_starry(stack.ref_stars.len())) {
        let mut img = stacked.clone();
        run.correct(&mut img, prepared_mask, 1.0, None);
        corrected = Some(img);
    }
    let star_correction = correction.map(CorrectionRun::report).or_else(|| cfg.star_correction_left_out());
    let mut corrected_image =
        corrected.filter(|_| star_correction.as_ref().is_some_and(|report| report.skipped.is_none()));
    if let Some(rc) = &rc_astro {
        for img in [Some(&mut stacked), corrected_image.as_mut()].into_iter().flatten() {
            rc.apply(img, prepared_mask, passthrough, None)?;
        }
    }

    Ok(PreviewResult {
        reference_image: stack.reference,
        stacked_image: stacked,
        reference_stars: stack.ref_stars,
        avg_inliers: stack.matches_sum.checked_div(stack.aligned).unwrap_or(0),
        avg_rms_px: if stack.aligned > 0 { stack.rms_sum / stack.aligned as f32 } else { 0.0 },
        alignment_failures: stack.failures,
        elapsed_secs: t0.elapsed().as_secs_f64(),
        passthrough,
        compute_backend_used: stack.compute.backend_label,
        gpu_fallback_warning: stack.compute.fallback_warning,
        star_color_refs,
        corrected_image,
        star_correction,
        meteors: (!stack.meteors.is_empty()).then(|| Arc::new(stack.meteors)),
        scan_mask: (cfg.meteor_scan(true).is_some_and(|scan| scan.1) && searches_the_sky(sky_mask, cfg))
            .then(|| Arc::new(found)),
    })
}

/// Resize and proportionally feather a `SkyMask` for target image dimensions `(width, height)`.
/// `cfg.mask_feather_px` is interpreted at `ScaledRadius::DEFAULT_REF_DIM` (1600 px short edge)
/// so Proxy previews and Full-Resolution exports produce identical visual feather widths.
pub fn prepare_mask(
    sky_mask: Option<&SkyMask>,
    width: u32,
    height: u32,
    cfg: &StackConfig,
) -> Option<SkyMask> {
    if cfg.stack.ground_mode == GroundMode::AllSky {
        return None;
    }
    sky_mask.map(|m| fit_mask(m, width, height, cfg))
}

/// `mask` at the size of the frames, with its soft edge.
fn fit_mask(mask: &SkyMask, width: u32, height: u32, cfg: &StackConfig) -> SkyMask {
    let resized = mask.resized(width, height);
    let feather_px = ScaledRadius::from_px_at_ref(cfg.mask_feather_px, ScaledRadius::DEFAULT_REF_DIM)
        .px_for(width, height);
    if feather_px > 0.5 {
        resized.feathered(feather_px)
    } else {
        resized
    }
}

/// Where the meteor scan looks. The stacking does not use it.
/// The sky the meteor scan looks at.
#[derive(Clone, Debug, Default)]
pub struct ScanMask {
    /// `None`: the search failed, and the whole picture is scanned.
    pub mask: Option<Arc<SkyMask>>,
    /// What the user should know about it.
    pub note: Option<String>,
}

/// The mask of the sequence. One that is all sky is what the app starts with: nobody has set it.
fn mask_that_was_set(sky_mask: Option<&SkyMask>) -> Option<&SkyMask> {
    sky_mask.filter(|m| !m.is_all_sky())
}

fn searches_the_sky(sky_mask: Option<&SkyMask>, cfg: &StackConfig) -> bool {
    mask_that_was_set(sky_mask).is_none() && cfg.found_scan_mask.is_none()
}

/// The mask of the sequence, also when stacking ignores it, else what was found earlier, else a
/// search. Only a cancelled search is an error.
fn find_scan_mask(
    input_frames: &[PathBuf],
    sky_mask: Option<&SkyMask>,
    cfg: &StackConfig,
    cancel: Option<&AtomicBool>,
) -> Result<ScanMask> {
    if let Some(mask) = mask_that_was_set(sky_mask) {
        return Ok(ScanMask { mask: Some(Arc::new(mask.clone())), note: None });
    }
    if let Some(found) = &cfg.found_scan_mask {
        return Ok((**found).clone());
    }
    let never = AtomicBool::new(false);
    let open = input_frames.len() / 2;
    let cancel = cancel.unwrap_or(&never);
    match find_sky_mask(input_frames, open, cfg.orientation, cfg.input_color, cancel, |_, _| {}) {
        Ok(found) => Ok(ScanMask {
            mask: Some(Arc::new(found.mask)),
            note: match found.note {
                None | Some(AutoMaskNote::AllSky) => None,
                Some(_) => Some(
                    "The meteor scan is not sure where the sky ends. Set a sky mask for better results.".into(),
                ),
            },
        }),
        Err(TlError::Cancelled) => Err(TlError::Cancelled),
        Err(e) => {
            log::warn!("Sky mask for the meteor scan: {e}");
            let note = "No sky mask was found, so the meteor scan searched the whole picture.";
            Ok(ScanMask { mask: None, note: Some(note.into()) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::exif_datetime_seconds;

    #[test]
    fn cancel_during_the_last_frame_of_a_stack_stops_before_stacking() {
        use super::{RangeStacker, StackConfig, TlError};
        use crate::{save_image, LinearImage, OutputFormat, OutputGamma};
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("tlstack_range_cancel_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.tif");
        let sky = LinearImage { width: 64, height: 48, data: vec![2000; 64 * 48 * 3] };
        save_image(&sky, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        let (frames, cancel) = (vec![path.clone(), path], AtomicBool::new(false));
        // The gain of the second frame is asked for while it is loaded, after the last check there.
        let gain = |idx: usize| {
            cancel.store(idx == 1, Ordering::Relaxed);
            1.0
        };
        let cfg = StackConfig { window_size: 2, ..Default::default() };
        let stacker = RangeStacker {
            keep: None,
            frames: &frames,
            dark: None,
            flat: None,
            sky_mask: None,
            cfg: &cfg,
            gain: &gain,
            cancel: Some(&cancel),
            size_and_mask: Default::default(),
        };
        let result = stacker.stack((0, 2), 0, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(result, Err(TlError::Cancelled)), "{:?}", result.err());
    }

    #[test]
    fn solve_attempts_thin_out_after_slow_failures_only() {
        use super::{Duration, SolveBackoff};
        let mut b = SolveBackoff::default();
        let (slow, fast) = (Duration::from_secs(10), Duration::from_millis(20));
        b.record(false, fast);
        assert!(!b.skip_next());
        let mut attempts = 0;
        for _ in 0..1000 {
            if !b.skip_next() {
                attempts += 1;
                b.record(false, slow);
            }
        }
        assert!((30..=36).contains(&attempts), "{attempts} attempts");
        while b.skip_next() {}
        b.record(true, fast);
        assert!(!b.skip_next());
    }

    #[test]
   fn exif_datetime_seconds_parses_and_rejects_invalid() {
        assert_eq!(exif_datetime_seconds("1970:01:01 00:00:00"), Some(0.0));
        let a = exif_datetime_seconds("2026:12:19 23:59:50").unwrap();
        let b = exif_datetime_seconds("2026:12:20 00:00:20").unwrap();
        assert_eq!(b - a, 30.0);
        assert!(exif_datetime_seconds("2026:02:29 00:00:00").is_none());
        assert!(exif_datetime_seconds("2026:13:01 00:00:00").is_none());
        assert!(exif_datetime_seconds("2026:12:19 24:00:00").is_none());
        assert!(exif_datetime_seconds("not a date").is_none());
    }
}
