# Keep Meteors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each meteor of a sequence appears in exactly one stacked frame, as bright as in the photo, while satellites and
aircraft stay removed.

**Architecture:** Part A (Tasks 1-5) makes the scanner reliable: its own sky mask, a ridge test, whole trails, and labels that
come from looking along the trail in the two frames before and after. Every frame is scanned once, always against those same
four neighbours, so preview and export agree. Part B (Tasks 6-9) cuts the light of a meteor out of its frame, as a signed
difference to the plain stack, and adds it to one output after the astro stage.

**Tech Stack:** Rust, rayon, egui, clap; no new crate.

**Spec:** [2026-12-29-keep-meteors-design.md](../specs/2026-12-29-keep-meteors-design.md)

## Global Constraints

- Order: stack, star correction, RC Astro, astro stage, **meteors**, develop and masks, orientation, crop, watermark, write.
- With the switch off, every output frame is bit-identical to today and no extra frame is read.
- *Keep meteors* needs *Sigma* or *Median*, a window of 3 or more, and not *Single image*. Off by default.
- Only trails labelled *Meteor* are added, and nothing outside the scan mask.
- Look for a continuation in up to two frames before and after.
- The search for a mask changes the scan only, never the stacking.
- Text in the repository is English.
- Work on branch `feat/keep-meteors`, made from `main`. Per task run only the tests named there; the full gates run once, in
  Task 9.
- Tests on photos are `#[ignore]`, print a skip message when `tests/TL01` or `tests/TL02` is missing, and never write there.

## Review Focus

- A bright meteor leaves a glowing train at the same place in the next frame: it stays a meteor (Task 4).
- Two frames, or a sequence whose neighbours cannot be aligned: no panic, no trails invented (Task 4).
- Two meteors in one frame, or in one block: both are kept (Task 7).
- The owner output is a starless frame that is passed through: it is untouched, and the report counts the meteor as not
  placed (Task 7).
- *Keep meteors* is on in a preset while the mode is *Mean* or the window is 2: the run works as without it and says so
  (Task 7).

## Files

| File | Responsibility |
|---|---|
| `crates/tlstack-core/src/meteor.rs` | Settings, detection of candidates, tracker, layers TIFF |
| `crates/tlstack-core/src/meteor/trail.rs` (new) | Work along a line: ridge test, extending the ends |
| `crates/tlstack-core/src/meteor/around.rs` (new) | One frame with its neighbours: clean background, continuation, label |
| `crates/tlstack-core/src/meteor/keep.rs` (new) | Which output owns a frame, cutting the light out, adding it |
| `crates/tlstack-core/src/pipeline.rs` | Scan mask, buffer, one scan path, adding, preview, report |
| `crates/tlstack-core/src/preset.rs`, `crates/tlstack-cli/src/main.rs` | Setting and `--keep-meteors` |
| `crates/tlstack-gui/src/{app,worker}.rs`, `actions/{mod,runs,preview}.rs`, `panels/sidebar/align.rs` | Switch, preview, messages |
| `crates/tlstack-core/tests/meteor_real.rs` (new) | Measurements on photos |
| `docs/meteor-scan-findings.md` (new) | Results before and after |

---

### Task 1: Measure the scanner as it is

**Files:** Modify `meteor.rs`, `lib.rs`. Create `tests/meteor_real.rs`, `docs/meteor-scan-findings.md`.

**Interfaces (produces):**

```rust
/// A found trail, in pixels of its frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoundTrail { pub frame: usize, pub p0: (f32, f32), pub p1: (f32, f32), pub width_px: f32, pub class: TrailClass }

/// Scan decoded frames as a run does. For tests and measurements.
#[doc(hidden)]
pub fn scan_frames(frames: &[LinearImage], sky_mask: Option<&SkyMask>, sensitivity: MeteorSensitivity) -> Vec<FoundTrail>;
```

- [ ] **Step 1:** Add `scan_frames` on top of today's code: default `AlignConfig` and `StarDetectConfig`, background from the
  neighbours up to two frames away (`build_clean_neighbor_bg`), `scan_frame`, then `classify_temporal_persistence`. No change
  in behaviour of a run.
- [ ] **Step 2:** Write the test helper `streak(img, p0, p1, peak, sigma_px)`: adds white light with a Gaussian cross-section;
  along the line it rises linearly to `peak` at 70% of the length and falls linearly to 0 at the end.
- [ ] **Step 3:** Write `recall_of_drawn_streaks` (`#[ignore]`). Middle frame of five: `DSC_0014`-`0018` and
  `SHZ_5280`-`5284`. Draw 24 streaks, one per cell of a 6 x 4 grid over the upper 60% of the frame, angle `30 + 37 * i`
  degrees: lengths 80, 200, 500 px; peaks 4, 8, 16, 32 times the pixel noise; `sigma_px` 0.8 and 1.5. The noise is
  `1.4826 * MAD` of the luminance difference of horizontal neighbours, divided by the square root of 2. A streak is found when
  a trail lies within 10 px and 5 degrees of it and overlaps it. Print per peak: share found, median share of the length
  covered, share labelled *Meteor*; and per frame the *Meteor* trails that match no streak.
- [ ] **Step 4:** Write `known_trails_of_the_photos` (`#[ignore]`): scan the frames from two before to two after each photo
  below and print the trails of the middle one, with the scanner's own `width_px`.

  | Photo | Content |
  |---|---|
  | SHZ_5590, 5591, 5872; SHZ_5604 (two) | meteors at (2738, 971), (4790, 2894), (3128, 3247); (797, 1697), (2893, 2953) |
  | SHZ_5275; 5289 (two); 5604; 5870; 5884 (two) | clouds at (4256, 3422); (3563, 3467), (3262, 3686); (3287, 3521); (3783, 3256); (3922, 3383), (4478, 3395) |
  | DSC_0009, 0011, 0012 | one satellite at (2206, 2155), (1686, 898), (1401, 225) |

  Mask for both tests: `find_sky_mask` over the whole folder, feathered by 12 px as in a run.
- [ ] **Step 5:** Run both tests at the same time, each about a minute at most:
  `cargo test --release -p tlstack-core --test meteor_real -- --ignored --nocapture`.
  Expected: they pass (they only print).
- [ ] **Step 6:** Write the numbers into `docs/meteor-scan-findings.md` as *Before*, including whether trees of TL02 are
  reported with the found mask. Add the file to `docs/README.md`.
- [ ] **Step 7:** Commit: `test(core): measure what the meteor scan finds and misses`.

### Task 2: The scan always knows the sky

**Files:** Modify `pipeline.rs`, `lib.rs`. Test: in `pipeline.rs`.

**Interfaces (produces):**

```rust
// StackConfig: a mask found earlier for the scan only, so that it is not searched again.
#[serde(skip)] pub found_scan_mask: Option<Arc<SkyMask>>,

pub struct ScanMask { pub mask: Option<Arc<SkyMask>>, pub note: Option<String> }
/// The mask of the sequence, else `found_scan_mask`, else a search. Never fails except for `Cancelled`.
fn scan_mask(input_frames: &[PathBuf], sky_mask: Option<&SkyMask>, cfg: &StackConfig, cancel: Option<&AtomicBool>, on_step: impl FnMut(usize, usize)) -> Result<ScanMask>;

// RunReport
pub scan_mask_note: Option<String>,
```

- [ ] **Step 1:** Write failing tests with a small synthetic sequence written to a temporary folder:
  - `all_sky_stacking_still_scans_only_the_sky`: ground mode `AllSky`, a mask, a streak drawn below its horizon: no trails.
  - `without_a_mask_the_scan_looks_for_one`: ground with fine detail and a streak in it: no trails, and the output frames are
    equal to those of a run without the scan.
  - `a_failed_mask_search_does_not_stop_the_run`: two frames only: the run succeeds and `scan_mask_note` is set.
- [ ] **Step 2:** Run `cargo test --release -p tlstack-core --lib pipeline::tests`. Expected: the three fail.
- [ ] **Step 3:** Implement. Split `prepare_mask` so that resizing and feathering can be used without the ground mode check.
  Search with `find_sky_mask`, `open` = middle frame, only when something will be scanned. Report progress as
  `Finding the sky for the meteor scan`. Notes: search failed: `No sky mask was found, so the meteor scan searched the whole
  picture`; `FewFrames`, `CameraMoved` or `Unsure`: `The meteor scan is not sure where the sky ends. Set a sky mask for better
  results`. CLI and GUI show the note with their other warnings.
- [ ] **Step 4:** Run the same command. Expected: PASS.
- [ ] **Step 5:** Commit: `fix(core): the meteor scan searches only the sky, also without a mask or in All Sky`.

### Task 3: Ridges and whole trails

**Files:** Create `meteor/trail.rs`. Modify `meteor.rs`. Tests in `trail.rs`.

**Interfaces (produces):**

```rust
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Line { pub p0: (f32, f32), pub p1: (f32, f32) }
/// Luminance above the clean background at a point; `None` outside the frame or the sky.
pub(crate) type Sample<'a> = dyn Fn(f32, f32) -> Option<f32> + Sync + 'a;

/// Share of the length whose centre is brighter than both sides.
pub(crate) fn ridge_share(light: &Sample, line: Line, width_px: f32) -> f32;
/// The line with both ends moved outward to where the trail disappears, fitted again.
pub(crate) fn extend(light: &Sample, line: Line, width_px: f32) -> Line;
```

Shared method: cut the line into steps of 16 px. Centre = median of the samples within `max(1.5, width_px / 2)` of the line;
each side = median of a strip 3 px wide, `1.5 * width_px + 3` px away. The noise of a step is `1.4826 * MAD` of the same centre
measure on lines 12 to 40 px beside the trail. A step is a ridge when the centre exceeds **both** sides by 2 times that noise.
`extend` goes on while ridge steps come, allows a gap of 2 steps, and stops at `None`. It refits the line to the brightest point
across each ridge step, at most 3 px away, and walks once more with the new line.

- [ ] **Step 1:** Write failing tests on drawn light with noise of a fixed seed:
  - `a_cloud_edge_is_no_ridge`: a step from dark to bright 8 px wide: `ridge_share < 0.2`.
  - `a_wide_fireball_is_a_ridge`: Gaussian of sigma 6 px, peak 60 times the noise: `ridge_share > 0.9`.
  - `faint_ends_are_followed`: a streak of 600 px that fades to 0 at both ends, given only its middle 150 px: at least 480 px,
    and no end more than 32 px beyond the true one.
  - `a_short_gap_does_not_end_a_trail`: 24 px missing: the far part is included.
  - `an_end_stops_at_the_mask`, and `pure_noise_is_not_followed`: at most 32 px longer on each side.
- [ ] **Step 2:** Run `cargo test --release -p tlstack-core --lib meteor::trail`. Expected: FAIL.
- [ ] **Step 3:** Implement both functions, then use them in `scan_frame`: drop a candidate with `ridge_share < 0.6`, or with
  `width_px > 5.0` and a peak below 30 times the noise; extend the rest; join trails that now lie on each other; measure strobe
  and uniformity on the extended line. The patch for the TIFF uses the extended line.
- [ ] **Step 4:** Run `cargo test --release -p tlstack-core --lib meteor`. Expected: PASS, the existing tests included.
- [ ] **Step 5:** Commit: `feat(core): meteor scan ignores cloud edges and follows trails to their faint ends`.

### Task 4: One scan per frame, labels from the frames around it

**Files:** Create `meteor/around.rs`. Modify `meteor.rs`, `pipeline.rs`. Tests in `around.rs` and `pipeline.rs`.

**Interfaces:**
- Consumes: `Line`, `Sample`, `ridge_share`, `extend` (Task 3), the scan mask (Task 2).
- Produces:

```rust
pub(crate) const SCAN_REACH: usize = 2;
/// One frame and those up to `SCAN_REACH` before and after it that exist.
pub(crate) struct Around<'a> {
    pub frames: Vec<&'a LinearImage>,
    /// Position of the scanned frame in `frames`.
    pub centre: usize,
    /// Maps a pixel of frame `a` to frame `b` (positions); `None` when they cannot be aligned.
    pub between: &'a (dyn Fn(usize, usize) -> Option<StarTransform> + Sync),
}
/// Whether the trail goes on along its line in another frame.
pub(crate) fn continues(around: &Around, line: Line, width_px: f32, mask: Option<&SkyMask>) -> bool;

impl MeteorTracker {
    pub(crate) fn scan_frame(&mut self, frame_idx: usize, frame_name: &str, around: &Around, mask: Option<&SkyMask>);
    pub(crate) fn meteors_of(&self, frame_idx: usize) -> impl Iterator<Item = (Line, f32)>; // line, width
}
```

`continues`: a satellite moves along the same line of the sensor. In each other frame, look along the extended line from the
ends of the trail outward to 3 times its length plus 100 px per frame of distance, leaving out the trail itself. The light there
is that frame minus the median of the remaining frames warped to it, sampled only on this strip. The search may shift sideways
by 2% of the distance walked, for the bend of the lens. It is a continuation when at least 4 steps in a row are ridge steps.

Labels: regular blinking, or a continuation with a width above 9 px: *Plane?*; any other continuation: *Sat?*; else *Meteor*.
`classify_temporal_persistence` is removed. Even brightness up to the border no longer decides anything.

- [ ] **Step 1:** Write failing tests in `around.rs`: `a_flashing_satellite_is_no_meteor` (four frames, 100 px of every 600 px
  bright, the rest 3 times the noise), `a_glowing_train_does_not_make_a_satellite` (same place in the next frame, 10%
  brightness), `first_and_last_frame_use_one_side`, `an_even_trail_to_the_border_alone_is_a_meteor`,
  `frames_that_cannot_be_aligned_give_no_trails`.
- [ ] **Step 2:** Write the failing test `the_scan_does_not_depend_on_the_window` in `pipeline.rs`: same trails, ends and
  labels for windows 1, 3 and 5, blocks, both edge settings, *Sigma* and *Mean*, and for a scan alone.
- [ ] **Step 3:** Run `cargo test --release -p tlstack-core --lib meteor` and `... --lib pipeline::tests` at the same time.
  Expected: the new tests fail.
- [ ] **Step 4:** Implement `around.rs`, and point `scan_frames` of Task 1 at it.
- [ ] **Step 5:** In `process_sequence_with_masters`, replace the three scan calls inside the loop, the scan at eviction and
  both loops for left-over frames by one function that scans the next frame in order. While something is scanned, the buffer
  also holds `SCAN_REACH` frames before the next frame to scan and after the last one needed for the current output. Without a
  scan the buffer is as today. Keep the alignments of pairs in `tf_cache` as long as both frames are in the buffer.
- [ ] **Step 6:** Run the commands of Step 3, and `cargo test --release -p tlstack-core --test integration_tests meteor`.
  Expected: PASS.
- [ ] **Step 7:** Commit: `feat(core): tell satellites from meteors by looking along the trail in neighbour frames`.

### Task 5: Measure again and set the thresholds

**Files:** Modify `tests/meteor_real.rs`, `docs/meteor-scan-findings.md`; thresholds in `meteor/trail.rs`, `meteor/around.rs`.

- [ ] **Step 1:** Turn the printed results into assertions:
  - all 5 meteors of the table are found and labelled *Meteor*; none of the 7 clouds is;
  - the satellite is not labelled *Meteor* in any of its three photos;
  - for every peak, the share found is not lower than *Before*;
  - the median share of the length is at least 0.9 for peaks of 16 and 32, and 0.75 for 8;
  - at least 90% of the found streaks are labelled *Meteor*.
- [ ] **Step 2:** Run the command of Task 1. Where an assertion fails, change thresholds, not the assertions. If a goal cannot
  be reached, stop and show the user the numbers.
- [ ] **Step 3:** If trees of TL02 are still reported, raise the least mask value for a trail pixel from 0.55 to 0.9 and
  measure again.
- [ ] **Step 4:** List all trails of `DSC_0006`-`0025` labelled *Sat?* or *Plane?* whose neighbours show no trail on the same
  line, and look at each in the photo: these would be lost meteors.
- [ ] **Step 5:** Write *After* and the time per scanned frame before and after into the findings file.
- [ ] **Step 6:** Review of part A with the agy-team reviewer; fix what is confirmed.
- [ ] **Step 7:** Commit: `test(core): meteor scan checked on real photos`. Show the user the table before part B.

### Task 6: Cut the light of a meteor out and add it

**Files:** Create `meteor/keep.rs`. Modify `lib.rs`. Tests in `keep.rs`.

**Interfaces (produces):**

```rust
/// The output that gets the meteors of `frame`: the nearest reference among the windows that contain it, the earlier one
/// when two are equally near.
pub(crate) fn owner(windows: &[(usize, usize, usize)], frame: usize) -> Option<usize>;

/// What the meteors add to one picture, in linear light, with the size of the unturned frame.
#[derive(Clone, Debug, Default)]
pub struct MeteorLight { /* patches: position, size, signed [f32; 3] per pixel */ }

pub(crate) struct Cut<'a> {
    pub frame: &'a LinearImage,
    /// Reference pixel to pixel of `frame`; `None` when it is the reference.
    pub from_reference: Option<&'a StarTransform>,
    /// Brightness offset that the stack gave this frame.
    pub offset: [f32; 3],
    pub plain_stack: &'a LinearImage,
    pub mask: Option<&'a SkyMask>,
}
impl MeteorLight {
    pub(crate) fn cut(&mut self, from: &Cut, line: Line, width_px: f32);
    pub fn is_empty(&self) -> bool;
    /// Add to a picture of any size and orientation; reduced pictures get the mean of the light in each pixel.
    pub fn add_to(&self, img: &mut LinearImage, orientation: Orientation);
}
```

The weight is 1 up to `patch_core_radius(width_px)` from the line and falls to 0 with `smoothstep` over `max(4, 1.2 * width_px)`,
at the ends as well as beside it. It is multiplied by the mask. Negative differences are kept.

- [ ] **Step 1:** Write failing tests:
  - `owner_of_each_frame`: 7 frames, window 3: sliding, full windows only gives `[0, 0, 1, 2, 3, 4, 4]`; keep frame count gives
    `0..=6`; blocks of 3, full windows only gives `[0, 0, 0, 1, 1, 1, none]`.
  - `the_meteor_is_as_bright_as_in_the_photo`: on the line, stack plus light equals frame plus offset within 1/65535.
  - `a_shifted_frame_lands_on_its_stars`: a frame moved by (7, -4) px: the light is at the place in the reference.
  - `nothing_is_added_outside_the_mask` and `the_mean_of_the_sky_beside_it_stays`: within the noise of the mean.
  - `a_reduced_turned_picture_gets_the_same_light`: `add_to` on a half-size picture turned by 90 degrees equals the
    full-size result, reduced and turned, within 1%.
- [ ] **Step 2:** Run `cargo test --release -p tlstack-core --lib meteor::keep`. Expected: FAIL.
- [ ] **Step 3:** Implement. Sample other frames with `sample_warped_sky`.
- [ ] **Step 4:** Run it again. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(core): cut a meteor out of its frame and add it to a stack`.

### Task 7: Keep meteors in a run, a preset and the command line

**Files:** Modify `pipeline.rs`, `preset.rs`, `tlstack-cli/src/main.rs`; the two `RunReport` in
`tlstack-gui/src/actions/tests.rs`. Tests in `pipeline.rs`, `preset.rs`, `main.rs`.

**Interfaces:**
- Consumes: `owner`, `Cut`, `MeteorLight` (Task 6), `meteors_of` (Task 4), `sky_offsets` of `stack.rs`.
- Produces:

```rust
// StackConfig, serde default None
pub keep_meteors: Option<MeteorSensitivity>,
/// Why meteors cannot be kept with these settings; `None` when they can.
pub fn keep_meteors_problem(&self) -> Option<&'static str>;
// StackPreset, default false; the sensitivity is the existing `meteor_sensitivity`
pub keep_meteors: bool,
// RunReport
pub kept_meteors: Option<KeptMeteors>,
pub struct KeptMeteors { pub count: usize, pub frames: Vec<String>, pub not_placed: usize }
```

Texts of `keep_meteors_problem`: `Mean shows each meteor in several frames. Choose Kappa-Sigma or Median to keep meteors.`;
`Keeping meteors needs at least 3 frames per stack.`; `Meteors are kept in timelapses only.`

- [ ] **Step 1:** Write failing tests with a synthetic sequence of 9 frames and streaks in frames 0, 4 and 7 (frame 8 is in no window for blocks with *Keep frame count*):
  - `each_meteor_is_in_exactly_one_output`, for sliding windows and blocks of 3, both edge settings, *Sigma* and *Median*;
  - `both_meteors_of_a_block_are_kept`;
  - `keep_meteors_off_changes_nothing`: bit-identical to a config without the field, and the same number of decoded frames;
  - `a_passed_through_output_is_untouched`: `not_placed` is 1;
  - `a_problem_leaves_the_run_as_without_the_switch`: *Mean*, and window 2;
  - `cpu_and_gpu_keep_the_same_meteor`: skipped without a GPU, tolerance as in the other GPU tests;
  - preset round trip, and an old preset without the field gives `false`;
  - CLI: `--keep-meteors` with `--mode mean`, with `--window 2` and with a single image preset is refused.
- [ ] **Step 2:** Run the `pipeline::tests`, `preset` and CLI tests at the same time. Expected: the new ones fail.
- [ ] **Step 3:** Implement. For an output, first scan all frames it owns, then cut their meteors against the stack as it
  comes out of stacking, and add the light after the astro block. A frame that was not aligned in the window counts as not
  placed. Tracker and TIFF: the tracker runs when either is on, and writes the TIFF only for `meteor_export`.
- [ ] **Step 4:** Messages in CLI and GUI: `Meteors kept: 5 in 4 frames`, with `, 1 could not be placed` when that is not 0;
  the CLI also lists the frame names. When a preset asks for it but there is a problem, print that text as a warning.
- [ ] **Step 5:** Run Step 2 again. Expected: PASS.
- [ ] **Step 6:** Commit: `feat: keep meteors in stacked frames (--keep-meteors)`.

### Task 8: The switch and the preview

**Files:** Modify `pipeline.rs` (preview), `app.rs`, `worker.rs`, `actions/{mod,runs,preview}.rs`, `panels/sidebar/align.rs`; the
four `PreviewResult` in `actions/tests.rs`. Tests in `actions/tests.rs` and `pipeline.rs`.

**Interfaces (produces):**

```rust
// PreviewResult. Not in `stacked_image`: the app runs the astro stage after the preview, and the light belongs after it.
pub meteors: Option<Arc<MeteorLight>>,
/// The mask that was searched for the scan, to be given back as `found_scan_mask`.
pub scan_mask: Option<Arc<SkyMask>>,
```

- [ ] **Step 1:** Write failing tests:
  - core, `the_preview_shows_the_meteors_of_the_export`: for an interior frame, sliding and blocks, `stacked_image` plus
    `meteors` equals the exported frame. A frame that is no reference shows its own meteors;
  - app: the light is in the picture at reduced size, at full size and turned by 90 degrees, with the astro stage on and off;
    switching *Keep meteors* off removes it at once; opening another folder or changing the frames drops the found mask;
    applying a preset and saving one carry the switch.
- [ ] **Step 2:** Run `cargo test --release -p tlstack-gui meteor` and the core test at the same time. Expected: FAIL.
- [ ] **Step 3:** Core: when meteors are kept, read the frames up to `SCAN_REACH` around the owned ones as well, and scan as
  in the run.
- [ ] **Step 4:** App: add the light at the end of `stacked_proxy_with_astro`, and in the full-size branch of
  `build_stacked_preview_rgb` between the astro stage and `developed`. The cache key passed to `developed` includes whether
  light was added. The caches keep the pictures without it.
- [ ] **Step 5:** Panel: below the sigma controls, a row *Keep meteors* with the hint `Finds the meteors of each frame and adds
  them back to the clean stack, so each one appears once and in full brightness. Satellites and aircraft stay removed.` When on,
  *Sensitivity* `Low | Medium | High`, the same value as for the meteor layers. Greyed out with the text of
  `keep_meteors_problem`; not shown for *Single image*. The card summary adds `meteors`.
- [ ] **Step 6:** Run Step 2 again. Expected: PASS.
- [ ] **Step 7:** Commit: `feat(gui): Keep meteors switch, shown in the preview`.

### Task 9: Real sequence, documents and gates

- [ ] **Step 1:** Export `SHZ_5585`-`5609` of TL02 with `--window 5 --keep-meteors` to a temporary folder, once as frames and
  once as video. Check by eye: 5590, 5591 and both trails of 5604 are there once, without a visible border, and no satellite
  or cloud is added. Compare the run time and peak RAM with a run without the switch.
- [ ] **Step 2:** Update `CHANGELOG.md` (Unreleased: Added, Fixed), `README.md` (features, CLI example), `ROADMAP_PLAN.md`
  (stage order) and `docs/manual-test-checklist.md`.
- [ ] **Step 3:** Run the five commands of `CONTRIBUTING.md`; clippy and the notices check at the same time as each other,
  then the tests, then the build. Then `cargo test --release --workspace --locked -- --ignored` for the meteor and GPU tests.
- [ ] **Step 4:** Review of the branch with the agy-team reviewer; fix what is confirmed and run the covering tests again.
- [ ] **Step 5:** Commit: `docs: keep meteors`. Show the user the video and the numbers, and ask how to merge.
