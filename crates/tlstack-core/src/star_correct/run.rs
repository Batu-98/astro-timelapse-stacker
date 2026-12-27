//! The correction over one run: learn the smear, correct every stack, count what was done.

use super::track::Tracker;
use super::{
    apply_fixes, blend, fixes_from_one_frame, measure_stars, median, NoMap, PartialMap, SkyFrame, SmearMap, StarFix,
};
use crate::image_buf::{LinearImage, SkyMask};
use crate::stars::Star;
use std::fmt;

/// A star with at least this strength counts as corrected.
const COUNTED: f32 = 0.5;

/// What the tracker has to know about a window of the sequence.
#[derive(Clone, Copy)]
pub(crate) struct WindowStars<'a> {
    /// Stars of its reference frame.
    pub(crate) reference: &'a [Star],
    /// Frames that were not in the window before, against a full window.
    pub(crate) new_share: f32,
    /// Its frames against a full window.
    pub(crate) frames_share: f32,
}

/// Corrects the stacks of one sequence.
pub struct StarCorrector {
    map: SmearMap,
    tracker: Option<Tracker>,
}

impl StarCorrector {
    pub fn new(map: SmearMap) -> Self {
        StarCorrector { map, tracker: None }
    }

    /// Put the smeared light back into the stars of `img`. `amount` mixes the plain (0) and the
    /// corrected (1) picture. Returns how many stars were corrected by more than half.
    pub fn correct(&mut self, img: &mut LinearImage, mask: Option<&SkyMask>, amount: f32) -> usize {
        self.correct_in(img, mask, amount, None)
    }

    /// As `correct`. With a window, its stars are followed from the windows before.
    fn correct_in(
        &mut self,
        img: &mut LinearImage,
        mask: Option<&SkyMask>,
        amount: f32,
        window: Option<WindowStars<'_>>,
    ) -> usize {
        let frame = SkyFrame::new(img, mask);
        let fixes = self.fixes(&frame, window);
        if amount >= 1.0 {
            apply_fixes(img, &frame, &self.map, &fixes);
        } else {
            let mut corrected = img.clone();
            apply_fixes(&mut corrected, &frame, &self.map, &fixes);
            *img = blend(img, &corrected, amount);
        }
        fixes.iter().filter(|f| f.strength > COUNTED).count()
    }

    fn fixes(&mut self, frame: &SkyFrame, window: Option<WindowStars<'_>>) -> Vec<StarFix> {
        let stars = measure_stars(frame, &self.map);
        let Some(window) = window else {
            return fixes_from_one_frame(&stars);
        };
        let tracker = self.tracker.get_or_insert_with(|| Tracker::new(frame.w as u32, frame.h as u32));
        tracker.update(&stars, window.reference, window.new_share, window.frames_share)
    }
}

/// What the star shape correction did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarCorrectionReport {
    /// Stars corrected by more than half, median over the output frames.
    pub corrected_median: usize,
    /// Why nothing was done.
    pub skipped: Option<String>,
}

impl StarCorrectionReport {
    /// Not run, because BlurXTerminator does the same work.
    pub(crate) fn left_to_bxt() -> Self {
        StarCorrectionReport {
            corrected_median: 0,
            skipped: Some("BlurXTerminator already corrects star shapes".into()),
        }
    }
}

impl fmt::Display for StarCorrectionReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.skipped {
            Some(why) => write!(f, "Star shape correction is skipped: {why}."),
            None => write!(f, "Star shape correction: about {} stars corrected per frame.", self.corrected_median),
        }
    }
}

/// The correction of one run, from the first stack to the report.
#[derive(Default)]
pub(crate) struct CorrectionRun {
    learned: Option<Result<StarCorrector, NoMap>>,
    counts: Vec<f32>,
}

impl CorrectionRun {
    /// Use the smear seen in these stacks. Without this call the first stack to correct is also
    /// the one to learn from.
    pub(crate) fn learn(&mut self, parts: &[PartialMap]) {
        self.learned = Some(SmearMap::merge(parts).map(StarCorrector::new));
    }

    /// Whether there is a map to correct with.
    pub(crate) fn has_map(&self) -> bool {
        matches!(self.learned, Some(Ok(_)))
    }

    /// Take the stars of a stack into the history without correcting it.
    pub(crate) fn warm_up(&mut self, img: &LinearImage, mask: Option<&SkyMask>, window: WindowStars<'_>) {
        if let Some(Ok(corrector)) = &mut self.learned {
            corrector.fixes(&SkyFrame::new(img, mask), Some(window));
        }
    }

    /// A window that shows no stars.
    pub(crate) fn skip(&mut self) {
        if let Some(Ok(StarCorrector { tracker: Some(tracker), .. })) = &mut self.learned {
            tracker.skip();
        }
    }

    /// Correct one stack that has stars. Without `window` it is a picture of its own.
    pub(crate) fn correct(
        &mut self,
        img: &mut LinearImage,
        mask: Option<&SkyMask>,
        amount: f32,
        window: Option<WindowStars<'_>>,
    ) {
        let learned = self.learned.get_or_insert_with(|| {
            let part = PartialMap::learn(&SkyFrame::new(img, mask));
            SmearMap::merge(&[part]).map(StarCorrector::new)
        });
        if let Ok(corrector) = learned {
            self.counts.push(corrector.correct_in(img, mask, amount, window) as f32);
        }
    }

    pub(crate) fn report(mut self) -> StarCorrectionReport {
        let skipped = match &self.learned {
            Some(Ok(_)) => None,
            Some(Err(why)) => Some(why.to_string()),
            None => Some(NoMap::TooFewStars.to_string()),
        };
        StarCorrectionReport { corrected_median: median(&mut self.counts) as usize, skipped }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testsky::{draw, edge_coma, light, random_stars, TrueStar};
    use super::*;
    use crate::{
        decode_frame, preview_single_window, process_sequence, save_image, DecodedFrame, InputColorSpace, OutputFormat,
        OutputGamma, RcAstroSettings, RunReport, SingleImageConfig, StackConfig,
    };
    use rayon::prelude::*;
    use std::path::PathBuf;

    const W: u32 = 1344;
    const H: u32 = 1008;

    /// Three frames of the same sky with their own noise, in a folder of their own.
    struct Night {
        dir: PathBuf,
        frames: Vec<PathBuf>,
        stars: Vec<TrueStar>,
    }

    impl Night {
        fn new(name: &str, stars: Vec<TrueStar>) -> Self {
            let dir = std::env::temp_dir().join(format!("tlstack_star_correct_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let frames = (0..3)
                .map(|i| {
                    let path = dir.join(format!("in_{i}.tif"));
                    let img = draw(W, H, &stars, 900 + i, edge_coma);
                    save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
                    path
                })
                .collect();
            Night { dir, frames, stars }
        }

        fn export(&self, name: &str, cfg: &StackConfig) -> (RunReport, Vec<LinearImage>) {
            let report =
                process_sequence(&self.frames, &self.dir.join(name), None, &[], &[], cfg, None, |_| {}).unwrap();
            let images = report
                .output_paths
                .iter()
                .map(|p| match decode_frame(p, InputColorSpace::Linear).unwrap() {
                    DecodedFrame::LinearRgb(img) => img,
                    DecodedFrame::Bayer(_) => unreachable!("a TIFF has three colours"),
                })
                .collect();
            (report, images)
        }

        /// Light in the wings of the brighter stars on the smeared side.
        fn wings(&self, img: &LinearImage) -> f32 {
            let smeared = |s: &&TrueStar| {
                s.flux > 0.5 && s.x > 0.75 * W as f32 && s.x < (W - 30) as f32 && s.y > 30.0 && s.y < (H - 30) as f32
            };
            self.stars.iter().filter(smeared).map(|s| light(img, (s.x, s.y), 1, 4.0, 12.0) / s.flux).sum()
        }
    }

    impl Drop for Night {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn config(on: bool) -> StackConfig {
        let mut cfg = StackConfig {
            input_color: InputColorSpace::Linear,
            output_gamma: OutputGamma::Linear,
            hot_pixel_sigma: None,
            window_size: 1,
            ..Default::default()
        };
        cfg.astro.star_shape_enabled = on;
        cfg
    }

    #[test]
    fn first_frame_is_as_well_corrected_as_the_last() {
        let mut night = starry("history");
        night.frames = (0..40u64)
            .into_par_iter()
            .map(|i| {
                let path = night.dir.join(format!("long_{i:02}.tif"));
                let img = draw(W, H, &night.stars, 2000 + i, edge_coma);
                save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
                path
            })
            .collect();
        let export = |on: bool| {
            let mut cfg = config(on);
            (cfg.window_size, cfg.stride) = (5, 5);
            let (mut stages, out) = (Vec::new(), night.dir.join(format!("out_{on}")));
            let note = |p: crate::pipeline::ProgressUpdate| stages.push(p.stage);
            let report = process_sequence(&night.frames, &out, None, &[], &[], &cfg, None, note).unwrap();
            (report, stages)
        };
        let ((plain, _), (fixed, stages)) = (export(false), export(true));
        assert!(stages.iter().any(|s| s == "Preparing the star correction: stack 5/5"), "{stages:?}");
        let read = |p: &PathBuf| match decode_frame(p, InputColorSpace::Linear).unwrap() {
            DecodedFrame::LinearRgb(img) => img,
            DecodedFrame::Bayer(_) => unreachable!("a TIFF has three colours"),
        };
        // Stars whose core got clearly brighter.
        let corrected = |k: usize| {
            let (before, after) = (read(&plain.output_paths[k]), read(&fixed.output_paths[k]));
            let inside = |s: &&TrueStar| s.x > 30.0 && s.y > 30.0 && s.x < (W - 30) as f32 && s.y < (H - 30) as f32;
            let core = |img: &LinearImage, s: &TrueStar| light(img, (s.x, s.y), 1, 0.0, 2.5);
            let brighter = |s: &&TrueStar| core(&after, s) - core(&before, s) > 0.10 * s.flux;
            night.stars.iter().filter(inside).filter(brighter).count() as f32
        };
        let (first, last) = (corrected(0), corrected(plain.output_paths.len() - 1));
        assert!(first > 50.0, "{first}");
        assert!((first / last - 1.0).abs() < 0.10, "{first} stars in the first frame, {last} in the last");
    }

    fn starry(name: &str) -> Night {
        Night::new(name, random_stars(W, H, 541, 91))
    }

    #[test]
    fn star_correction_export() {
        let night = starry("export");
        let (plain_report, plain) = night.export("plain", &config(false));
        assert_eq!(plain_report.star_correction, None);
        // Strength 0 is off too.
        let mut zero = config(true);
        zero.astro.star_shape_strength = 0.0;
        assert!(night.export("zero", &zero).1.iter().zip(&plain).all(|(a, b)| a.data == b.data));

        let (report, fixed) = night.export("fixed", &config(true));
        let done = report.star_correction.unwrap();
        assert!(done.skipped.is_none() && done.corrected_median > 20, "{done:?}");
        assert!(done.to_string().contains(&format!("{} stars", done.corrected_median)));
        for (before, after) in plain.iter().zip(&fixed) {
            let (was, is) = (night.wings(before), night.wings(after));
            assert!(is < 0.5 * was, "wings {was} to {is}");
        }
        // Half the strength moves about half the light.
        let mut half = config(true);
        half.astro.star_shape_strength = 0.5;
        let half = night.wings(&night.export("half", &half).1[0]);
        let middle = 0.5 * (night.wings(&plain[0]) + night.wings(&fixed[0]));
        assert!((half / middle - 1.0).abs() < 0.05, "{half} against {middle}");
    }

    #[test]
    fn star_correction_reports_why_it_did_nothing() {
        let night = Night::new("few", random_stars(W, H, 40, 92));
        let (_, plain) = night.export("plain", &config(false));
        let (report, same) = night.export("on", &config(true));
        assert!(plain.iter().zip(&same).all(|(a, b)| a.data == b.data));
        let done = report.star_correction.unwrap();
        assert_eq!(done.skipped.as_deref(), Some("too few stars to learn the lens smear"));
        assert_eq!(done.to_string(), "Star shape correction is skipped: too few stars to learn the lens smear.");
    }

    #[test]
    fn single_image_is_corrected() {
        let night = starry("single");
        let mut cfg = config(false);
        cfg.single_image = Some(SingleImageConfig { ref_index: None, file_stem: "one".into(), allow_parts: false });
        let (_, plain) = night.export("plain", &cfg);
        cfg.astro.star_shape_enabled = true;
        let (report, fixed) = night.export("fixed", &cfg);
        assert!(report.star_correction.unwrap().skipped.is_none());
        assert!(night.wings(&fixed[0]) < 0.5 * night.wings(&plain[0]));
    }

    #[test]
    fn preview_holds_both_pictures() {
        let night = starry("preview");
        let show = |cfg: &StackConfig| preview_single_window(&night.frames, 1, None, &[], &[], cfg).unwrap();
        let plain = show(&config(false));
        assert!(plain.corrected_image.is_none() && plain.star_correction.is_none());
        let mut cfg = config(true);
        cfg.astro.star_shape_strength = 0.3;
        let both = show(&cfg);
        assert!(both.stacked_image.data == plain.stacked_image.data, "the plain stack stays");
        assert!(both.star_correction.unwrap().skipped.is_none());
        // Always the full correction: the viewer mixes by strength.
        let corrected = both.corrected_image.unwrap();
        assert!(night.wings(&corrected) < 0.5 * night.wings(&plain.stacked_image));
    }

    /// The night's frames between frames of an empty sky.
    fn with_daylight(night: &Night, day: usize, dark: usize) -> Vec<PathBuf> {
        let empty = night.dir.join("day.tif");
        save_image(&draw(W, H, &[], 5, edge_coma), &empty, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        let days = || std::iter::repeat_n(empty.clone(), day);
        days().chain(night.frames.iter().cycle().take(dark).cloned()).chain(days()).collect()
    }

    #[test]
    fn daylight_ends_are_not_learned_from() {
        let mut night = starry("daylight");
        let dark = night.wings(&draw(W, H, &night.stars, 900, edge_coma));
        night.frames = with_daylight(&night, 10, 10);
        let mut cfg = config(true);
        (cfg.window_size, cfg.stride) = (3, 3);
        let mut stages = Vec::new();
        let report = process_sequence(&night.frames, &night.dir.join("out"), None, &[], &[], &cfg, None, |p| {
            stages.push(p.stage)
        })
        .unwrap();
        assert!(stages.iter().any(|s| s == "Learning the lens smear: stack 1/6"), "{stages:?}");
        assert_eq!(report.star_correction.as_ref().unwrap().skipped, None);
        assert!(report.stage_timings.star_prepare_secs > 0.0 && report.stage_timings.star_correct_secs > 0.0);
        let read = |i: usize| match decode_frame(&report.output_paths[i], InputColorSpace::Linear).unwrap() {
            DecodedFrame::LinearRgb(img) => img,
            DecodedFrame::Bayer(_) => unreachable!("a TIFF has three colours"),
        };
        assert!(night.wings(&read(5)) < 0.5 * dark, "frames 15 to 17 are dark");
        // Windows without stars stay as they are.
        cfg.astro.star_shape_enabled = false;
        let (_, plain) = night.export("plain", &cfg);
        assert!(read(0).data == plain[0].data && read(9).data == plain[9].data);
    }

    #[test]
    fn a_window_of_one_frame_leaves_daylight_alone() {
        let mut night = starry("single_day");
        night.frames = with_daylight(&night, 2, 3);
        let (report, on) = night.export("on", &config(true));
        assert_eq!(report.star_correction.unwrap().skipped, None);
        let (_, off) = night.export("off", &config(false));
        assert!(on[0].data == off[0].data && on[6].data == off[6].data && on[3].data != off[3].data);
    }

    #[test]
    fn cancel_stops_the_preparation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let night = starry("cancel");
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let (seen, out) = (flag.clone(), night.dir.join("out"));
        let result = process_sequence(&night.frames, &out, None, &[], &[], &config(true), Some(flag), |p| {
            if p.stage.starts_with("Learning") {
                seen.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(result, Err(crate::TlError::Cancelled)), "{:?}", result.err());
        assert_eq!(std::fs::read_dir(&out).map_or(0, |d| d.count()), 0, "no file is written");
    }

    #[test]
    fn frames_of_two_sizes_stop_with_an_error() {
        let mut night = starry("sizes");
        for i in 0..9u64 {
            // Turned on its side: other regions, and pixels outside the mask of the first frames.
            let path = night.dir.join(format!("turned_{i}.tif"));
            let img = draw(H, W, &random_stars(H, W, 541, 91), 950 + i, edge_coma);
            save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            night.frames.push(path);
        }
        for mask in [None, Some(SkyMask::from_horizon_line(W, H, 900.0, 900.0, 3.0))] {
            let result =
                process_sequence(&night.frames, &night.dir.join("out"), mask.as_ref(), &[], &[], &config(true), None, |_| {});
            assert!(matches!(result, Err(crate::TlError::DimensionMismatch { .. })), "{:?}", result.err());
        }
    }

    #[test]
    fn small_frames_are_declined_after_one_look() {
        let mut night = starry("small");
        let (w, h) = (600, 400);
        night.frames = (0..20u64)
            .map(|i| {
                let path = night.dir.join(format!("small_{i:02}.tif"));
                let img = draw(w, h, &random_stars(w, h, 100, 93), 970 + i, edge_coma);
                save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
                path
            })
            .collect();
        let mut looks = 0;
        let out = night.dir.join("out");
        let report = process_sequence(&night.frames, &out, None, &[], &[], &config(true), None, |p| {
            looks += usize::from(p.stage.starts_with("Learning"));
        })
        .unwrap();
        let why = report.star_correction.unwrap().skipped;
        assert_eq!(why.as_deref(), Some("the frame is too small to learn the lens smear"));
        assert_eq!(looks, 1);
    }

    #[test]
    fn preview_shows_the_stack_of_the_export() {
        let night = starry("same");
        let mut cfg = config(false);
        cfg.window_size = 3;
        cfg.compute.compute_mode = crate::ComputeMode::Cpu;
        let preview = preview_single_window(&night.frames, 1, None, &[], &[], &cfg).unwrap();
        assert!(preview.avg_inliers > 50 && preview.alignment_failures == 0);
        assert!(preview.stacked_image.data == night.export("out", &cfg).1[0].data);
    }

    #[test]
    fn star_correction_is_skipped_with_bxt() {
        let mut cfg = config(true);
        assert!(cfg.star_correction_on());
        cfg.rc_astro = RcAstroSettings { bxt_enabled: true, ..Default::default() };
        assert!(cfg.star_correction_on(), "without its program BlurXTerminator does not run");
        cfg.rc_astro_exe = Some("rc-astro".into());
        assert!(!cfg.star_correction_on());
        cfg.rc_astro = RcAstroSettings { nxt_enabled: true, ..Default::default() };
        assert!(cfg.star_correction_on(), "NoiseXTerminator does not touch shapes");
        cfg.astro.star_shape_strength = 0.0;
        assert!(!cfg.star_correction_on());
        assert_eq!(
            StarCorrectionReport::left_to_bxt().to_string(),
            "Star shape correction is skipped: BlurXTerminator already corrects star shapes."
        );
    }
}
