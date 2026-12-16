//! Holy Grail support: EXIF exposure-step compensation and develop keyframes.
//!
//! Two independent pieces:
//!
//! * **Step compensation.** During a day-to-night ramp the camera (or the photographer)
//!   changes ISO / shutter / aperture in discrete steps while the scene darkens smoothly, so
//!   image brightness is a sawtooth: a slow fade, then a jump. The steps are read from the
//!   metadata and each one is spread over the frames leading up to it: those frames are
//!   brightened progressively until they meet the level after the step. The first and last
//!   frame of the sequence keep their brightness. The gain is applied to input frames before
//!   stacking, so a window that straddles a step holds matching frames.
//! * **Keyframes.** Exposure, white balance, tint and the master tone curve can be pinned on
//!   chosen frames; in between they follow a smooth, overshoot-free cubic. Keyframes are tied
//!   to the *file name* of an input frame, so excluding frames or changing the stride does
//!   not move them.

use crate::develop::{hermite, monotone_tangents, CurvePoints, DevelopConfig};
use crate::exif::{read_frame_meta, relative_ev, FrameMeta};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Develop values pinned on one input frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyframe {
    /// File name (not the path) of the input frame this keyframe sits on.
    pub frame: String,
    pub exposure: f32,
    pub temperature: f32,
    pub tint: f32,
    /// Master tone curve at this keyframe; `None` uses the curve of the base settings.
    pub curve: Option<CurvePoints>,
}

impl Default for Keyframe {
    fn default() -> Self {
        Self {
            frame: String::new(),
            exposure: 0.0,
            temperature: 0.0,
            tint: 0.0,
            curve: None,
        }
    }
}

impl Keyframe {
    /// Capture the keyframed values of `develop` for the frame called `frame`.
    pub fn capture(frame: &str, develop: &DevelopConfig) -> Self {
        Self {
            frame: frame.to_string(),
            exposure: develop.exposure,
            temperature: develop.temperature,
            tint: develop.tint,
            curve: Some(develop.curves.rgb.clone()),
        }
    }
}

/// Holy Grail settings of a sequence.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyframeConfig {
    /// Spread ISO / shutter / aperture steps found in the metadata into smooth ramps.
    pub exif_compensation: bool,
    pub keyframes: Vec<Keyframe>,
}

/// File name of a frame path, as used to address keyframes.
pub fn frame_key(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl KeyframeConfig {
    /// Match keyframes to positions in `frames`. Keyframes naming a file that is not in the
    /// list are reported in `unmatched` and otherwise ignored.
    pub fn resolve(&self, frames: &[PathBuf]) -> ResolvedKeyframes {
        let names: Vec<String> = frames.iter().map(|p| frame_key(p)).collect();
        let mut keys: Vec<(usize, Keyframe)> = Vec::new();
        let mut unmatched = Vec::new();
        for kf in &self.keyframes {
            match names.iter().position(|n| n.eq_ignore_ascii_case(&kf.frame)) {
                // A later entry for the same frame replaces an earlier one.
                Some(idx) => match keys.iter_mut().find(|(i, _)| *i == idx) {
                    Some(slot) => slot.1 = kf.clone(),
                    None => keys.push((idx, kf.clone())),
                },
                None => unmatched.push(kf.frame.clone()),
            }
        }
        keys.sort_by_key(|(i, _)| *i);
        ResolvedKeyframes { keys, unmatched }
    }

    /// Insert or replace the keyframe for `kf.frame`.
    pub fn set(&mut self, kf: Keyframe) {
        match self
            .keyframes
            .iter_mut()
            .find(|k| k.frame.eq_ignore_ascii_case(&kf.frame))
        {
            Some(slot) => *slot = kf,
            None => self.keyframes.push(kf),
        }
    }

    /// Remove the keyframe on `frame`; returns whether there was one.
    pub fn remove(&mut self, frame: &str) -> bool {
        let before = self.keyframes.len();
        self.keyframes.retain(|k| !k.frame.eq_ignore_ascii_case(frame));
        self.keyframes.len() != before
    }

    pub fn has(&self, frame: &str) -> bool {
        self.keyframes.iter().any(|k| k.frame.eq_ignore_ascii_case(frame))
    }
}

/// Keyframes placed on frame indices, ready to interpolate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedKeyframes {
    keys: Vec<(usize, Keyframe)>,
    /// Frame names that were not found in the sequence.
    pub unmatched: Vec<String>,
}

/// Samples used to blend tone curves between keyframes (blending sampled values, not control
/// points, works for curves with different numbers of points).
const CURVE_BLEND_SAMPLES: usize = 65;

impl ResolvedKeyframes {
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Frame indices that carry a keyframe, ascending.
    pub fn indices(&self) -> Vec<usize> {
        self.keys.iter().map(|(i, _)| *i).collect()
    }

    /// Develop settings for input frame `frame_idx`: `base` with exposure, white balance, tint
    /// and master curve replaced by the keyframed values. Before the first and after the
    /// last keyframe the nearest one holds. Without keyframes `base` is returned unchanged.
    pub fn develop_for(&self, base: &DevelopConfig, frame_idx: usize) -> DevelopConfig {
        let mut out = base.clone();
        if self.keys.is_empty() {
            return out;
        }
        let xs: Vec<f32> = self.keys.iter().map(|(i, _)| *i as f32).collect();
        let x = frame_idx as f32;
        let seg = xs
            .windows(2)
            .position(|w| x <= w[1])
            .unwrap_or(xs.len().saturating_sub(2));
        let interp = |ys: &[f32]| -> f32 {
            let m = monotone_tangents(&xs, ys);
            hermite(&xs, ys, &m, seg, x)
        };
        let column = |f: fn(&Keyframe) -> f32| -> Vec<f32> { self.keys.iter().map(|(_, k)| f(k)).collect() };
        out.exposure = interp(&column(|k| k.exposure));
        out.temperature = interp(&column(|k| k.temperature));
        out.tint = interp(&column(|k| k.tint));

        let curves: Vec<&CurvePoints> = self
            .keys
            .iter()
            .map(|(_, k)| k.curve.as_ref().unwrap_or(&base.curves.rgb))
            .collect();
        if curves.windows(2).all(|w| w[0] == w[1]) {
            out.curves.rgb = curves[0].clone();
        } else {
            let sampled: Vec<Vec<f32>> = curves.iter().map(|c| c.sample(CURVE_BLEND_SAMPLES)).collect();
            let mut ys = vec![0.0f32; sampled.len()];
            let points = (0..CURVE_BLEND_SAMPLES)
                .map(|s| {
                    for (y, curve) in ys.iter_mut().zip(&sampled) {
                        *y = curve[s];
                    }
                    [s as f32 / (CURVE_BLEND_SAMPLES - 1) as f32, interp(&ys).clamp(0.0, 1.0)]
                })
                .collect();
            out.curves.rgb = CurvePoints(points);
        }
        out
    }
}

/// Smallest metadata exposure change between consecutive frames that counts as a step.
/// Camera settings move in thirds of a stop; anything smaller is gradual metering drift and
/// is left to anti-flicker.
pub const EXIF_STEP_MIN_EV: f32 = 0.2;

/// Largest single step compensated, in stops. Real ramps change by 1/3 to 1 stop at a time;
/// anything beyond this is a damaged metadata value and must not blow a whole segment out.
pub const EXIF_STEP_MAX_EV: f32 = 4.0;

/// Per-frame gains that turn metadata exposure steps into ramps.
///
/// `ev` is the relative exposure of each frame (see [`relative_ev`]); frames without
/// metadata take the value of the last frame that had some. A step of `d` stops between
/// frames `k-1` and `k` is spread linearly over the frames since the previous step (or the
/// start): they are scaled by up to `2^d`, reaching the new level exactly at `k`. Frames
/// after the last step are not changed, and neither is the first frame.
pub fn exif_step_gains(ev: &[Option<f32>]) -> Vec<f32> {
    let n = ev.len();
    let mut gains = vec![1.0f32; n];
    let Some(first) = ev.iter().flatten().next().copied() else {
        return gains;
    };
    let mut filled = Vec::with_capacity(n);
    let mut last = first;
    for v in ev {
        // A value that is not a number is no metadata at all.
        last = v.filter(|x| x.is_finite()).unwrap_or(last);
        filled.push(last);
    }
    let mut segment_start = 0usize;
    for k in 1..n {
        let step = filled[k] - filled[k - 1];
        if step.abs() < EXIF_STEP_MIN_EV {
            continue;
        }
        let step = step.clamp(-EXIF_STEP_MAX_EV, EXIF_STEP_MAX_EV);
        let len = (k - segment_start) as f32;
        for (i, g) in gains.iter_mut().enumerate().take(k).skip(segment_start) {
            *g = 2f32.powf(step * (i - segment_start) as f32 / len);
        }
        segment_start = k;
    }
    gains
}

/// Number of exposure steps [`exif_step_gains`] would compensate.
pub fn count_exif_steps(ev: &[Option<f32>]) -> usize {
    let known: Vec<f32> = {
        let mut last = None;
        ev.iter()
            .filter_map(|v| {
                last = v.or(last);
                last
            })
            .collect()
    };
    known
        .windows(2)
        .filter(|w| (w[1] - w[0]).abs() >= EXIF_STEP_MIN_EV)
        .count()
}

/// Metadata of every frame, read in parallel (headers only). A frame whose metadata cannot be
/// read counts as having none. Uses rayon: call from inside the bounded pool.
pub fn read_sequence_meta(frames: &[PathBuf]) -> Vec<FrameMeta> {
    frames
        .par_iter()
        .map(|p| read_frame_meta(p).unwrap_or_default())
        .collect()
}

type GainCache = Mutex<Option<(u64, Arc<Vec<f32>>)>>;
static EXIF_GAIN_CACHE: GainCache = Mutex::new(None);

/// Step-compensation gains for `frames`, remembered for the most recent frame list so that
/// repeated previews of one sequence read the metadata only once.
pub fn sequence_exif_gains(frames: &[PathBuf]) -> Arc<Vec<f32>> {
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        frames.hash(&mut h);
        h.finish()
    };
    if let Ok(guard) = EXIF_GAIN_CACHE.lock() {
        if let Some((k, gains)) = guard.as_ref() {
            if *k == key && gains.len() == frames.len() {
                return Arc::clone(gains);
            }
        }
    }
    let gains = Arc::new(exif_step_gains(&relative_ev(&read_sequence_meta(frames))));
    if let Ok(mut guard) = EXIF_GAIN_CACHE.lock() {
        *guard = Some((key, Arc::clone(&gains)));
    }
    gains
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(n: usize) -> Vec<PathBuf> {
        (0..n).map(|i| PathBuf::from(format!("seq/IMG_{i:04}.NEF"))).collect()
    }

    fn key(i: usize, exposure: f32) -> Keyframe {
        Keyframe {
            frame: format!("IMG_{i:04}.NEF"),
            exposure,
            ..Default::default()
        }
    }

    #[test]
    fn a_step_becomes_a_ramp_and_the_ends_keep_their_brightness() {
        // 40 frames, ISO doubles (+1 EV) at frame 20.
        let ev: Vec<Option<f32>> = (0..40).map(|i| Some(if i >= 20 { 1.0 } else { 0.0 })).collect();
        assert_eq!(count_exif_steps(&ev), 1);
        let gains = exif_step_gains(&ev);
        assert_eq!(gains[0], 1.0);
        assert_eq!(gains[39], 1.0);
        assert!(gains[20..].iter().all(|g| *g == 1.0));
        // Corrected brightness of a constant scene: no jump left anywhere.
        let brightness: Vec<f32> = (0..40)
            .map(|i| if i >= 20 { 2.0 } else { 1.0 } * gains[i])
            .collect();
        let max_jump = brightness
            .windows(2)
            .map(|w| (w[1] / w[0]).log2().abs())
            .fold(0.0f32, f32::max);
        assert!(max_jump < 0.06, "largest remaining jump {max_jump} EV (was 1 EV)");
        assert!(brightness.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn a_damaged_metadata_value_cannot_blow_a_segment_out() {
        // One frame claims a 20-stop longer exposure, another has no usable number.
        let mut ev = vec![Some(0.0f32); 30];
        ev[15] = Some(20.0);
        ev[20] = Some(f32::NAN);
        let gains = exif_step_gains(&ev);
        let limit = 2f32.powf(EXIF_STEP_MAX_EV);
        assert!(gains.iter().all(|g| g.is_finite() && *g <= limit && *g >= 1.0 / limit), "{gains:?}");
        assert_eq!(gains[0], 1.0);
        assert_eq!(gains[29], 1.0);
        // A real one-stop step is not affected by the limit.
        let mut ev = vec![Some(0.0f32); 10];
        ev[5..].fill(Some(1.0));
        assert!((exif_step_gains(&ev)[4] - 2f32.powf(0.8)).abs() < 1e-4);
    }

    #[test]
    fn several_steps_gaps_in_metadata_and_small_drift() {
        // Steps at 10 (+1/3) and 25 (-2/3); frame 12 has no metadata.
        let mut ev: Vec<Option<f32>> = (0..30)
            .map(|i| Some(if i >= 25 { -1.0 / 3.0 } else if i >= 10 { 1.0 / 3.0 } else { 0.0 }))
            .collect();
        ev[12] = None;
        assert_eq!(count_exif_steps(&ev), 2);
        let gains = exif_step_gains(&ev);
        let level = |i: usize| ev[i].unwrap_or(1.0 / 3.0) + gains[i].log2();
        for i in 1..30 {
            assert!((level(i) - level(i - 1)).abs() < 0.08, "jump at {i}");
        }
        assert_eq!((gains[0], gains[29]), (1.0, 1.0));

        // Gradual metering drift below the threshold is not treated as a step.
        let drift: Vec<Option<f32>> = (0..30).map(|i| Some(i as f32 * 0.05)).collect();
        assert_eq!(count_exif_steps(&drift), 0);
        assert!(exif_step_gains(&drift).iter().all(|g| *g == 1.0));
        // No metadata at all: nothing to do.
        assert!(exif_step_gains(&[None, None, None]).iter().all(|g| *g == 1.0));
        assert!(exif_step_gains(&[]).is_empty());
    }

    #[test]
    fn keyframes_interpolate_smoothly_and_hold_outside() {
        let cfg = KeyframeConfig {
            exif_compensation: false,
            keyframes: vec![key(30, 1.0), key(10, 0.0), key(50, 1.0)],
        };
        let resolved = cfg.resolve(&frames(60));
        assert_eq!(resolved.indices(), vec![10, 30, 50]);
        let base = DevelopConfig {
            enabled: true,
            contrast: 20.0,
            ..Default::default()
        };
        let exposure = |i: usize| resolved.develop_for(&base, i).exposure;
        // Exactly the keyed values on the keyframes, held before the first and after the last.
        assert_eq!((exposure(10), exposure(30), exposure(50)), (0.0, 1.0, 1.0));
        assert_eq!((exposure(0), exposure(59)), (0.0, 1.0));
        // Monotone in between, and no overshoot on the flat stretch.
        for i in 11..=30 {
            assert!(exposure(i) >= exposure(i - 1));
        }
        for i in 30..=50 {
            assert!((exposure(i) - 1.0).abs() < 1e-5, "overshoot at {i}: {}", exposure(i));
        }
        // Smooth: no sudden change of step size.
        let steps: Vec<f32> = (11..=30).map(|i| exposure(i) - exposure(i - 1)).collect();
        assert!(steps.windows(2).all(|w| (w[1] - w[0]).abs() < 0.02));
        // Everything that is not keyframed comes from the base settings.
        assert_eq!(resolved.develop_for(&base, 20).contrast, 20.0);
        assert!(resolved.develop_for(&base, 20).enabled);
    }

    #[test]
    fn keyframes_follow_file_names_not_positions() {
        let cfg = KeyframeConfig {
            exif_compensation: false,
            keyframes: vec![key(5, 0.5), key(999, 2.0), key(5, 0.75)],
        };
        let all = frames(20);
        let resolved = cfg.resolve(&all);
        assert_eq!(resolved.indices(), vec![5]);
        assert_eq!(resolved.unmatched, vec!["IMG_0999.NEF".to_string()]);
        // A single keyframe applies everywhere; the later duplicate wins.
        assert_eq!(resolved.develop_for(&DevelopConfig::default(), 0).exposure, 0.75);
        // Drop the first three frames: the keyframe moves with its file.
        assert_eq!(cfg.resolve(&all[3..]).indices(), vec![2]);
        // No keyframes: the base settings pass through untouched.
        let base = DevelopConfig {
            exposure: 0.3,
            ..Default::default()
        };
        assert_eq!(KeyframeConfig::default().resolve(&all).develop_for(&base, 7), base);
    }

    #[test]
    fn curves_blend_between_keyframes() {
        let lifted = CurvePoints(vec![[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]]);
        let mut a = key(0, 0.0);
        a.curve = Some(CurvePoints::default());
        let mut b = key(10, 0.0);
        b.curve = Some(lifted.clone());
        let cfg = KeyframeConfig {
            exif_compensation: false,
            keyframes: vec![a, b],
        };
        let resolved = cfg.resolve(&frames(11));
        let mid = |i: usize| resolved.develop_for(&DevelopConfig::default(), i).curves.rgb.eval(0.5);
        assert!((mid(0) - 0.5).abs() < 1e-3);
        assert!((mid(10) - 0.8).abs() < 1e-3);
        assert!((mid(5) - 0.65).abs() < 0.01, "halfway curve at {}", mid(5));
        for i in 1..=10 {
            assert!(mid(i) >= mid(i - 1));
        }
        // Keyframes without a curve of their own use the base curve, unblended.
        let plain = KeyframeConfig {
            exif_compensation: false,
            keyframes: vec![key(0, 0.0), key(10, 1.0)],
        };
        let base = DevelopConfig {
            curves: crate::develop::ToneCurves {
                rgb: lifted.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(plain.resolve(&frames(11)).develop_for(&base, 5).curves.rgb, lifted);
    }

    #[test]
    fn set_remove_and_capture() {
        let mut cfg = KeyframeConfig::default();
        let develop = DevelopConfig {
            exposure: 0.4,
            temperature: 12.0,
            tint: -3.0,
            ..Default::default()
        };
        cfg.set(Keyframe::capture("a.nef", &develop));
        cfg.set(Keyframe::capture("b.nef", &develop));
        cfg.set(Keyframe {
            exposure: 0.9,
            ..Keyframe::capture("A.NEF", &develop)
        });
        assert_eq!(cfg.keyframes.len(), 2);
        assert_eq!(cfg.keyframes[0].exposure, 0.9);
        assert_eq!(cfg.keyframes[0].temperature, 12.0);
        assert!(cfg.has("B.nef") && !cfg.has("c.nef"));
        assert!(cfg.remove("b.nef") && !cfg.remove("b.nef"));
        assert_eq!(cfg.keyframes.len(), 1);
    }
}
