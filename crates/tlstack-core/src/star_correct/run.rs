//! The correction over one run: learn the smear, correct every stack, count what was done.

use super::{
    apply_fixes, blend, fixes_from_one_frame, measure_stars, median, NoMap, PartialMap, SkyFrame, SmearMap,
};
use crate::image_buf::{LinearImage, SkyMask};
use std::fmt;

/// A star with at least this strength counts as corrected.
const COUNTED: f32 = 0.5;

/// Corrects the stacks of one sequence.
pub struct StarCorrector {
    map: SmearMap,
}

impl StarCorrector {
    pub fn new(map: SmearMap) -> Self {
        StarCorrector { map }
    }

    /// Put the smeared light back into the stars of `img`. `amount` mixes the plain (0) and the
    /// corrected (1) picture. Returns how many stars were corrected by more than half.
    pub fn correct(&mut self, img: &mut LinearImage, mask: Option<&SkyMask>, amount: f32) -> usize {
        let frame = SkyFrame::new(img, mask);
        let fixes = fixes_from_one_frame(&measure_stars(&frame, &self.map));
        let mut corrected = img.clone();
        apply_fixes(&mut corrected, &frame, &self.map, &fixes);
        *img = if amount >= 1.0 { corrected } else { blend(img, &corrected, amount) };
        fixes.iter().filter(|f| f.strength > COUNTED).count()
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
    /// Correct one stack that has stars. The first one is also the one to learn from.
    pub(crate) fn correct(&mut self, img: &mut LinearImage, mask: Option<&SkyMask>, amount: f32) {
        let learned = self.learned.get_or_insert_with(|| {
            let part = PartialMap::learn(&SkyFrame::new(img, mask));
            SmearMap::merge(&[part]).map(StarCorrector::new)
        });
        if let Ok(corrector) = learned {
            self.counts.push(corrector.correct(img, mask, amount) as f32);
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
