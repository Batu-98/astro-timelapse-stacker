//! What the meteor scan finds and misses on real photos (all `#[ignore]`).
//!
//! Needs the local sequences `tests/TL01` and `tests/TL02`; a test prints a skip message and
//! returns when its photos are not there. The photos are only read.
//!
//! ```text
//! cargo test --release -p tlstack-core --test meteor_real -- --ignored --nocapture
//! ```

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use rayon::prelude::*;
use tlstack_core::auto_mask::find_sky_mask;
use tlstack_core::demosaic::demosaic_bayer;
use tlstack_core::image_buf::{DecodedFrame, LinearImage, SkyMask};
use tlstack_core::io::{decode_frame, InputColorSpace};
use tlstack_core::meteor::{scan_frames, FoundTrail, MeteorSensitivity, TrailClass};
use tlstack_core::transform::Orientation;

type Point = (f32, f32);

struct Sequence {
    dir: PathBuf,
    prefix: &'static str,
}

const TL01: (&str, &str) = ("TL01", "DSC_");
const TL02: (&str, &str) = ("TL02", "SHZ_");

impl Sequence {
    fn open((folder, prefix): (&str, &'static str)) -> Option<Self> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests").join(folder);
        if !dir.is_dir() {
            eprintln!("skipping: no {}", dir.display());
            return None;
        }
        Some(Sequence { dir, prefix })
    }

    fn frames(&self, first: usize, last: usize) -> Vec<LinearImage> {
        (first..=last)
            .into_par_iter()
            .map(|n| {
                let path = self.dir.join(format!("{}{n:04}.NEF", self.prefix));
                match decode_frame(&path, InputColorSpace::Srgb).expect("photo decodes") {
                    DecodedFrame::Bayer(b) => demosaic_bayer(&b),
                    DecodedFrame::LinearRgb(img) => img,
                }
            })
            .collect()
    }

    /// The mask that *Find sky* gives, with the size of `frame` and the soft edge of a run.
    fn mask(&self, frame: &LinearImage) -> SkyMask {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "NEF"))
            .collect();
        paths.sort();
        let cancel = AtomicBool::new(false);
        let found = find_sky_mask(&paths, paths.len() / 2, Orientation::IDENTITY, InputColorSpace::Srgb, &cancel, |_, _| {})
            .expect("sky is found");
        if let Some(note) = found.note {
            println!("{}: mask note {note:?}", self.prefix);
        }
        found.mask.resized(frame.width, frame.height).feathered(12.0)
    }
}

fn luma(img: &LinearImage, x: u32, y: u32) -> f32 {
    let [r, g, b] = img.get_rgb_f32(x, y);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// Noise of one pixel, from the differences of horizontal neighbours in the upper part.
fn pixel_noise(img: &LinearImage) -> f32 {
    let mut diffs = Vec::new();
    for y in (0..img.height * 6 / 10).step_by(37) {
        for x in (0..img.width - 1).step_by(11) {
            diffs.push((luma(img, x + 1, y) - luma(img, x, y)).abs());
        }
    }
    1.4826 * median(&mut diffs) / 2f32.sqrt()
}

/// White light along a line: faint at the start, `peak` at 70% of the length, faint at the end.
fn streak(img: &mut LinearImage, p0: Point, p1: Point, peak: f32, sigma: f32) {
    let len = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    let dir = ((p1.0 - p0.0) / len, (p1.1 - p0.1) / len);
    let pad = 4.0 * sigma;
    for y in (p0.1.min(p1.1) - pad) as u32..=(p0.1.max(p1.1) + pad) as u32 {
        for x in (p0.0.min(p1.0) - pad) as u32..=(p0.0.max(p1.0) + pad) as u32 {
            let v = (x as f32 - p0.0, y as f32 - p0.1);
            let along = (v.0 * dir.0 + v.1 * dir.1) / len;
            let beside = v.0 * dir.1 - v.1 * dir.0;
            if (0.0..=1.0).contains(&along) {
                let height = if along < 0.7 { along / 0.7 } else { (1.0 - along) / 0.3 };
                let light = peak * height * (-0.5 * (beside / sigma).powi(2)).exp();
                let rgb = img.get_rgb_f32(x, y).map(|v| (v + light).min(1.0));
                img.set_rgb_f32(x, y, rgb);
            }
        }
    }
}

/// Part of the streak that a trail covers, as fractions of its length. `None` when it is another trail.
fn covered(trail: &FoundTrail, p0: Point, p1: Point) -> Option<(f32, f32)> {
    let len = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    let dir = ((p1.0 - p0.0) / len, (p1.1 - p0.1) / len);
    let own = (trail.p1.0 - trail.p0.0, trail.p1.1 - trail.p0.1);
    let own_len = own.0.hypot(own.1).max(1e-3);
    if ((own.0 * dir.0 + own.1 * dir.1) / own_len).abs() < 5f32.to_radians().cos() {
        return None;
    }
    let along = |p: Point| (p.0 - p0.0) * dir.0 + (p.1 - p0.1) * dir.1;
    let middle = (0.5 * (trail.p0.0 + trail.p1.0) - p0.0, 0.5 * (trail.p0.1 + trail.p1.1) - p0.1);
    if (middle.0 * dir.1 - middle.1 * dir.0).abs() > 10.0 {
        return None;
    }
    let (a, b) = (along(trail.p0) / len, along(trail.p1) / len);
    let (from, to) = (a.min(b).max(0.0), a.max(b).min(1.0));
    (to > from).then_some((from, to))
}

const PEAKS: [f32; 4] = [4.0, 8.0, 16.0, 32.0];

#[derive(Default)]
struct Recall {
    drawn: usize,
    found: usize,
    meteor: usize,
    length: Vec<f32>,
}

fn recall(folder: (&str, &'static str), first: usize, by_peak: &mut [Recall; 4]) {
    let Some(sequence) = Sequence::open(folder) else { return };
    let mut frames = sequence.frames(first, first + 4);
    let mask = sequence.mask(&frames[0]);
    let img = &mut frames[2];
    let (noise, cell) = (pixel_noise(img), (img.width as f32 / 6.0, img.height as f32 * 0.6 / 4.0));
    let mut drawn = Vec::new();
    for i in 0..24usize {
        let (length, peak, sigma) = ([80.0, 200.0, 500.0][i % 3], (i / 3) % 4, [0.8, 1.5][i / 12]);
        let angle = (30.0 + 37.0 * i as f32).to_radians();
        let half = (0.5 * length * angle.cos(), 0.5 * length * angle.sin());
        let c = (((i % 6) as f32 + 0.5) * cell.0, ((i / 6) as f32 + 0.5) * cell.1);
        let (p0, p1) = ((c.0 - half.0, c.1 - half.1), (c.0 + half.0, c.1 + half.1));
        streak(img, p0, p1, PEAKS[peak] * noise, sigma);
        drawn.push((p0, p1, peak));
    }
    let start = std::time::Instant::now();
    let trails = scan_frames(&frames, Some(&mask), MeteorSensitivity::Medium);
    println!("{}: noise {noise:.5}, {:.2} s per scanned frame", folder.0, start.elapsed().as_secs_f32() / 5.0);

    let middle: Vec<_> = trails.iter().filter(|t| t.frame == 2).collect();
    for &(p0, p1, peak) in &drawn {
        let mut parts: Vec<_> = middle.iter().filter_map(|t| Some((covered(t, p0, p1)?, t.class))).collect();
        let row = &mut by_peak[peak];
        row.drawn += 1;
        parts.sort_by(|a, b| (b.0 .1 - b.0 .0).total_cmp(&(a.0 .1 - a.0 .0)));
        if let Some(&((from, to), class)) = parts.first() {
            row.found += 1;
            row.meteor += usize::from(class == TrailClass::Meteor);
            row.length.push(to - from);
        } else {
            let length = (p1.0 - p0.0).hypot(p1.1 - p0.1);
            println!("{}: missed: peak {}, {length:.0} px at {p0:.0?}", folder.0, PEAKS[peak]);
        }
    }
    let others = middle
        .iter()
        .filter(|t| t.class == TrailClass::Meteor && drawn.iter().all(|&(p0, p1, _)| covered(t, p0, p1).is_none()));
    for t in others {
        println!("{}: another meteor: {t:?}", folder.0);
    }
}

#[test]
#[ignore = "needs the local photos"]
fn recall_of_drawn_streaks() {
    let mut by_peak: [Recall; 4] = Default::default();
    recall(TL01, 14, &mut by_peak);
    recall(TL02, 5280, &mut by_peak);
    println!("peak | found | labelled meteor | median length");
    for (peak, row) in PEAKS.iter().zip(&mut by_peak) {
        println!("{peak:4} | {}/{} | {} | {:.2}", row.found, row.drawn, row.meteor, median(&mut row.length));
    }
    if by_peak.iter().any(|row| row.drawn != 12) {
        return;
    }
    // Not fewer than v0.7.1 found, whole, and with the right label.
    for (row, (found, length)) in by_peak.iter_mut().zip([(0, 0.0), (3, 0.75), (9, 0.9), (11, 0.9)]) {
        assert!(row.found >= found && median(&mut row.length) >= length);
        assert!(10 * row.meteor >= 9 * row.found);
    }
}

/// Photo, middle of the trail in it, and what it shows.
type Known = (usize, Point, &'static str);

/// Scans `first..=last` and prints the trails of the photos in `known`. In those photos every meteor
/// must be found, clouds must not, and nothing else may be called a meteor.
fn show(sequence: &Sequence, mask: &SkyMask, first: usize, last: usize, known: &[Known]) {
    let frames = sequence.frames(first, last);
    let trails = scan_frames(&frames, Some(mask), MeteorSensitivity::Medium);
    let mut photos: Vec<usize> = known.iter().map(|k| k.0).collect();
    photos.dedup();
    for photo in photos {
        for t in trails.iter().filter(|t| first + t.frame == photo) {
            let name = known.iter().filter(|k| k.0 == photo).find(|k| on_trail(t, k.1)).map_or("other", |k| k.2);
            assert!(name == "meteor" || t.class != TrailClass::Meteor, "{photo:04}: {name} called a meteor: {t:?}");
            println!(
                "{}{photo:04} {name:9} {:?} ({:.0}, {:.0})-({:.0}, {:.0}) width {:.1}",
                sequence.prefix, t.class, t.p0.0, t.p0.1, t.p1.0, t.p1.1, t.width_px
            );
        }
        for k in known.iter().filter(|k| k.0 == photo) {
            let found = trails.iter().find(|t| first + t.frame == photo && on_trail(t, k.1)).map(|t| t.class);
            match k.2 {
                "meteor" => assert_eq!(found, Some(TrailClass::Meteor), "{photo:04} at {:?}", k.1),
                "cloud" => assert_eq!(found, None, "{photo:04} at {:?}", k.1),
                _ => {}
            }
        }
    }
}

/// Whether the trail passes within 25 px of the point.
fn on_trail(t: &FoundTrail, p: Point) -> bool {
    let d = (t.p1.0 - t.p0.0, t.p1.1 - t.p0.1);
    let along = (((p.0 - t.p0.0) * d.0 + (p.1 - t.p0.1) * d.1) / (d.0 * d.0 + d.1 * d.1).max(1e-3)).clamp(0.0, 1.0);
    (t.p0.0 + along * d.0 - p.0).hypot(t.p0.1 + along * d.1 - p.1) < 25.0
}

#[test]
#[ignore = "needs the local photos"]
fn known_meteors_of_tl02() {
    let Some(tl02) = Sequence::open(TL02) else { return };
    let mask = tl02.mask(&tl02.frames(5271, 5271)[0]);
    show(&tl02, &mask, 5588, 5593, &[(5590, (2738.0, 971.0), "meteor"), (5591, (4790.0, 2894.0), "meteor")]);
    show(&tl02, &mask, 5602, 5606, &[(5604, (797.0, 1697.0), "meteor"), (5604, (2893.0, 2953.0), "meteor")]);
    show(&tl02, &mask, 5870, 5874, &[(5872, (3128.0, 3247.0), "meteor")]);
}

/// Moving clouds, seen as the first or last frame of a sequence, with neighbours on one side only.
#[test]
#[ignore = "needs the local photos"]
fn known_clouds_of_tl02() {
    let Some(tl02) = Sequence::open(TL02) else { return };
    let mask = tl02.mask(&tl02.frames(5271, 5271)[0]);
    show(&tl02, &mask, 5275, 5277, &[(5275, (4256.0, 3422.0), "cloud")]);
    show(&tl02, &mask, 5287, 5289, &[(5289, (3563.0, 3467.0), "cloud"), (5289, (3262.0, 3686.0), "cloud")]);
    show(&tl02, &mask, 5602, 5604, &[
        (5604, (3287.0, 3521.0), "cloud"),
        (5604, (797.0, 1697.0), "meteor"),
        (5604, (2893.0, 2953.0), "meteor"),
    ]);
    show(&tl02, &mask, 5870, 5872, &[(5870, (3783.0, 3256.0), "cloud")]);
    show(&tl02, &mask, 5882, 5884, &[(5884, (3922.0, 3383.0), "cloud"), (5884, (4478.0, 3395.0), "cloud")]);
}

#[test]
#[ignore = "needs the local photos"]
fn known_satellite_of_tl01() {
    let Some(tl01) = Sequence::open(TL01) else { return };
    let satellite = [
        (9, (2206.0, 2155.0), "satellite"),
        (11, (1686.0, 898.0), "satellite"),
        (12, (1401.0, 225.0), "satellite"),
    ];
    let mask = tl01.mask(&tl01.frames(6, 6)[0]);
    show(&tl01, &mask, 7, 14, &satellite);
}

/// Prints every trail of a range of photos, to look at them: `TLSTACK_SURVEY=TL02:5271-5295`.
#[test]
#[ignore = "needs the local photos"]
fn survey() {
    let Ok(range) = std::env::var("TLSTACK_SURVEY") else { return };
    let (folder, photos) = range.split_once(':').expect("folder:first-last");
    let (first, last) = photos.split_once('-').expect("first-last");
    let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
    let Some(sequence) = Sequence::open(if folder == TL01.0 { TL01 } else { TL02 }) else { return };
    let frames = sequence.frames(first, last);
    let mask = sequence.mask(&frames[0]);
    for t in scan_frames(&frames, Some(&mask), MeteorSensitivity::Medium) {
        println!(
            "SURVEY {}{:04} {:?} {:.0} {:.0} {:.0} {:.0} {:.1}",
            sequence.prefix, first + t.frame, t.class, t.p0.0, t.p0.1, t.p1.0, t.p1.1, t.width_px
        );
    }
}
