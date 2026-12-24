# Star Correction Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the squeeze behind *Star shape correction* with a method that returns smeared light to the star and follows
stars through the sequence.

**Architecture:** A new core module `star_correct` learns a smear map from the sequence, measures every star on each stack, keeps
a running average per star, and redraws smeared stars as round points. The export pipeline owns one `StarCorrector`; the preview
and the single image use the same code without history.

**Tech Stack:** Rust, rayon, nalgebra (small least squares). No new crate, no GPU.

**Spec:** [2026-12-24-star-correction-design.md](../specs/2026-12-24-star-correction-design.md).
Measurements: [star-correction-findings.md](../../star-correction-findings.md).

## Before Task 1

- [ ] The user's uncommitted changes in `CHANGELOG.md`, `ROADMAP_PLAN.md`, `align.rs` and `pipeline.rs` are committed or set
  aside **by the user**. This work edits three of these files, so the commits would mix otherwise.
- [ ] `cargo test --release --workspace --locked` passes before the first change.

## Global Constraints

- With the switch off, output is bit-identical to the current version, and no map is learned.
- Classical and deterministic: the same input gives the same output for any thread count.
- Written from published methods and our own measurements. Nothing from the old squeeze, nothing from RC Astro's software.
- Ground pixels (`mask < 0.70`) never change. Total light of a corrected star stays within 5%.
- A poor map is never used silently: without a usable map the frames stay unchanged and the reason is reported.
- Speed goal: at most 5 s per 24 MP frame. **Above 10 s the work stops and the options go to the user** (Task 3).
- Gates for every task: `cargo test --release --workspace --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`.
- Commits name their files, never `git add -A`.

## Review Focus

- Stars trailed equally over the whole frame (tracking drift): no region is worse than the others, so nothing is corrected, and
  the message says so. The old squeeze did round these (Task 1).
- Stride larger than 1, or a long interval, so stars move 30 px or more between windows: tracks survive (Task 6).
- The night starts or ends in daylight: starless windows are skipped, and tracking restarts cleanly (Tasks 5 and 6).
- Portrait frames, small frames and frames without a mask: they work, or are declined with a reason, without a panic (Task 1).
- Cancel during the preparation before the first frame: it stops as quickly as during stacking (Task 5).

## Reference material

- **Algorithms:** `test_output/star_correction/spike_scripts/corr/`: `lib.py` (`learn`, `clean`, `tmpl`), `merge.py` (`quiet`),
  `fix_v6.py` (`roundshape`, `measure`, `strength`, `apply`), `track.py`. Port the maths, **not the structure** (see Task 2).
- **Data:** `test_output/star_correction/reference/` (git-ignored, so absent from a worktree; tests take
  the folder from `TLSTACK_STAR_REF`):
  - `stacked_00001.fits`, `stacked_00021.fits`, `mask.png`
  - `map1_M/n/SH.npy`: map learned from `stacked_00001` alone. `map_M/SH/score.npy`: the merged map
  - `m01..m30.npy`, one row per star: x, y, flux, snr, smear, near, peak, then core and wing amplitude for R, G, B
  - `trk01..trk30.npy`: x, y, strength, mean snr, clip weight, smear, windows seen, then the same six amplitudes
  - `one21.fits`, `trk21.fits`: corrected frames without and with tracking
- Coordinates count from the top row, as in `LinearImage`. Only the `.npy` arrays count; the `.npz` files there are leftovers.

### Constants (from the tests)

| What | Value |
| :--- | :--- |
| Shape size | 45 x 45 px (radius 22); core is r < 4; light is normalised over r < 12 |
| Regions | `clamp(round(size / 336), 3, 18)` per axis: 18 x 12 on 24 MP |
| Good star for learning | SNR > 45, no pixel above 0.9 within 3 px, no neighbour above 12% within 14 px |
| Good stars per region | 25 wanted, 8 required; reach grows 0.9, 1.3, 2.0, 3.2 regions; at most 80 used |
| Sharp reference | mean of the sharpest 10% of the regions, made round (`roundshape`) for the target |
| Finder passes | SNR 60, 15, 5, brightest first |
| Clipping blend | smoothstep 0.75 to 0.95 of the peak |
| Strength | `smooth(.10, .35 - .17*hot, smear) * smooth(5, 25, effective snr) * smooth(1, 2.5, near)`; `hot = max(smooth(100, 600, mean snr), clip * smooth(30, 60, mean snr))` |
| Brightest stars | redrawn whole, blended in over SNR 400 to 800 |
| Ridge | fade-in from 4 to 24 px above the ground |
| Tracking | match radius 1.2 px, average over 5 stacks' worth of new frames |

---

### Task 1: Smear map

**Files:** Create `crates/tlstack-core/src/star_correct/{mod.rs,map.rs,testsky.rs}`; modify `lib.rs`. `testsky.rs` is `#[cfg(test)]`.

**Interfaces — Produces:**
- `SkyFrame::new(img: &LinearImage, mask: Option<&SkyMask>) -> SkyFrame`: f32 planes, sky mask, 48 px background and noise mesh
- `PartialMap::learn(frame: &SkyFrame) -> PartialMap`
- `SmearMap::merge(parts: &[PartialMap]) -> Result<SmearMap, NoMap>`
- `SmearMap { cols, rows, .. }` with `shape(row, col, channel) -> &[f32]`, `target() -> &[f32]`, `smear_at(x: f32, y: f32) -> f32`
- `enum NoMap { FrameTooSmall, TooFewStars, MapsDisagree, NothingSmeared }` with `Display` (user-facing text)
- `testsky::sky(w, h, seed, smear: impl Fn(f32, f32) -> Shape) -> TestSky { image, stars: Vec<TrueStar> }`: a noisy sky whose
  smear and star list are known; about one star per 2,500 square px with a realistic brightness spread

- [ ] **Step 1: Failing tests** in `map.rs`, on a 1344 x 1008 test sky with coma growing towards the corners:
  - `learned_shapes_match_the_true_smear`: half the summed absolute difference between learned and true shape is `< 0.10` everywhere
  - `smear_is_low_in_the_centre_and_high_in_the_corner`: `smear_at(centre) < 0.10`, `smear_at(corner) > 0.30`
  - `portrait_and_unmasked_frames_learn_too`: 1008 x 1344 with mask `None` gives `Ok` with 3 columns and 4 rows
  - `poor_input_is_declined`: 600 x 400 gives `FrameTooSmall`; 40 stars give `TooFewStars`; two skies with different smear give
    `MapsDisagree`; the same trail everywhere gives `NothingSmeared`
- [ ] **Step 2: Run** `cargo test --release -p tlstack-core star_correct` and see them fail.
- [ ] **Step 3: Implement.** Declined when: a side is under 840 px; fewer than half of the sky regions reach 8 good stars; the
  median difference between single maps and the merged map is above 0.15 (TL02: 0.09); no region has a smear above 0.10. Regions
  without enough stars take the nearest learned one. Texts:
  - `the frame is too small to learn the lens smear`
  - `too few stars to learn the lens smear`
  - `the lens smear changes too much during the sequence`
  - `no part of the frame has clearly worse stars than the rest`
- [ ] **Step 4: Parity test** `tl02_map_matches_the_test_script` (`#[ignore]`, new file `crates/tlstack-core/tests/star_correct_real.rs`):
  the map learned from `stacked_00001.fits` differs from `map1_M.npy` (luminance) by `< 0.05` in the median region and
  `< 0.12` in the worst one. Expose what the test needs as `#[doc(hidden)] pub`.
- [ ] **Step 5: Run both, then the gates. Commit** `feat(core): learn the lens smear from a stack`.

### Task 2: Find and measure stars

**Files:** Create `star_correct/find.rs`, `star_correct/measure.rs`; tests in both and in `star_correct_real.rs`.

**Interfaces**
- Consumes: `SkyFrame`, `SmearMap`
- Produces: `measure_stars(frame: &SkyFrame, map: &SmearMap) -> Vec<StarMeasure>`, sorted by falling flux
- `StarMeasure { x, y, flux, snr, smear, near, clip: f32, amps: [[f32; 2]; 3] }`: `near` is the star's own peak over the light of
  other stars there; `clip` is 0..1; `amps[channel]` is core and wing amplitude

**Speed: do not copy the Python structure.** The matched filter is zero outside r < 9, so filter with 17 x 17. Only the three
detection passes need the whole frame; refinement runs at star positions. Draw stars as one stamp each, not as a full-frame
convolution. Split the work into rows or regions with a fixed order of additions, so the result does not depend on threads.

- [ ] **Step 1: Failing tests** on the Task 1 sky:
  - `finds_faint_smeared_stars`: at least 90% of true stars with SNR above 8 are found within 0.7 px, and at most 2% of finds are false
  - `measures_light_within_five_percent`: true against measured flux for SNR above 40, median error `< 0.05` per colour
  - `clipped_stars_have_no_jump`: one star with its peak raised from 0.70 to 1.30 in steps of 0.02 (cut at 1.0): measured light
    never jumps by more than 3% beyond the step itself
  - `same_result_for_any_thread_count`: pools of 1 and 8 threads give equal vectors
- [ ] **Step 2: Run and see them fail. Step 3: Implement** after `measure` in `fix_v6.py`.
- [ ] **Step 4: Parity** `tl02_measurements_match_the_test_script` (`#[ignore]`): with the merged reference map on `stacked_00021.fits`,
  at least 97% of the rows of `m21.npy` with SNR above 8 have a match within 0.5 px, and their median flux difference is `< 3%`.
- [ ] **Step 5: Time it** in the same test (print seconds; target 3.5 s). Gates. **Commit** `feat(core): find and measure smeared stars`.

### Task 3: Correct one frame, then the speed gate

**Files:** Create `star_correct/apply.rs`; tests there and in `star_correct_real.rs`.

**Interfaces — Produces:**
- `StarFix { x, y, strength, mean_snr, clip: f32, amps: [[f32; 2]; 3] }`
- `strength(smear, near, mean_snr, effective_snr, clip) -> f32`
- `fixes_from_one_frame(stars: &[StarMeasure]) -> Vec<StarFix>`
- `apply_fixes(img: &mut LinearImage, frame: &SkyFrame, map: &SmearMap, fixes: &[StarFix])`
- `blend(plain: &LinearImage, corrected: &LinearImage, amount: f32) -> LinearImage`: 0 and 1 return the exact inputs

- [ ] **Step 1: Failing tests:**
  - `wings_go_back_into_the_star`: in the corner, light at 4 to 12 px falls by at least 70%, total light changes `< 5%`
  - `no_new_stars_and_no_holes`: a second search finds nothing that is not in the true list, and no pixel ends more than 3 sigma
    below the local sky unless it was there before
  - `ground_is_bit_identical` with a slanted ridge through the smeared corner
  - `clipped_star_is_round_and_clean`: no pixel within 20 px is darker than the sky by 3 sigma; ellipticity `< 0.12`
  - `colour_is_kept`: R/G and B/G of the total light change `< 2%`
- [ ] **Step 2: Run and see them fail. Step 3: Implement** after `apply` in `fix_v6.py`, with stamps instead of frame convolutions.
- [ ] **Step 4: Parity** `tl02_corrected_frame_matches` (`#[ignore]`): using `m21.npy` and the merged map, the difference from
  `one21.fits` is below 2 noise units on 99.9% of sky pixels.
- [ ] **Step 5: Speed gate.** Time find, measure and apply on `stacked_00021.fits`: three runs, median, on an idle computer. Write the
  numbers into the findings report. At most 5 s: continue. 5 to 10 s: continue and list what could still be faster.
  **Above 10 s: stop and bring the options to the user.**
- [ ] **Step 6:** Gates. **Commit** `feat(core): put smeared light back into the star`.

### Task 4: Replace the old tool

**Files:** Modify `astro.rs`, `pipeline.rs`, `preset.rs`, `lib.rs`; delete `star_shape.rs`; modify `tests/integration_tests.rs`;
GUI `actions/{preview,runs,tests}.rs`, `app.rs`, `worker.rs`, `panels/sidebar/{astro,model}.rs`; CLI `main.rs`.

**Interfaces — Produces:**
- `StarCorrector::new(map: SmearMap) -> Self` and `correct(&mut self, img: &mut LinearImage, mask: Option<&SkyMask>, amount: f32) -> usize`
  (number of corrected stars). Task 6 adds the history behind it.
- `StackConfig::star_correction_on(&self) -> bool`: switch on, strength above 0, and BlurXTerminator not running
- `StarCorrectionReport { corrected_median: usize, skipped: Option<String> }` in `RunReport` and `PreviewResult`
- `PreviewResult.corrected_image: Option<LinearImage>` next to the unchanged `stacked_image`

**Decisions**
- **Place:** after stacking, meteor scan and plate solving, **before** `rc.apply`. The limits were tested on noise that has not been
  cleaned, NoiseXTerminator dims faint stars, and the preparation needs no RC Astro runs this way.
- The shape step leaves `apply_astro_with_refs`. `star_shape_threshold` goes from `AstroConfig`; the default strength becomes 1.0.
- `--star-shape` stays. `--star-shape-threshold` is still accepted but hidden, and warns that it no longer does anything.
- In this task the export learns from the first stack that is not starless. Task 5 replaces that.
- **Preview:** the correction runs in `preview_single_window` on the full-size stack. If NoiseXTerminator is on, it runs on both images.
  The GUI mixes the reduced pictures by *Strength*, which is part of the preview's cache key.
- Info text: `Learns the lens smear from this sequence first (adds a short step at the start). The preview has only one stack, so it
  corrects fewer faint stars than the export.`
- With BlurXTerminator on: `Star shape correction is skipped: BlurXTerminator already corrects star shapes.`

- [ ] **Step 1: Failing tests.** Core, replacing `test_faz4_star_shape_correction_rounds_elongated_stars_in_the_export`:
  - `star_correction_export`: three 1344 x 1008 frames; wings shrink, star count stays, switch off gives identical files
  - `star_correction_reports_why_it_did_nothing`: a sky with 40 stars exports unchanged and `skipped` holds the text
  - `star_correction_is_skipped_with_bxt`: `star_correction_on()` is false when BXT is on **and** its program is set, true when
    BXT is only ticked in a preset
  - `old_presets_with_a_threshold_still_load`: the saved strength 0.8 is kept

  GUI:
  - `star_shape_strength_mixes_without_a_new_preview`: changing it changes the picture and starts no job
  - `switching_star_shape_on_asks_for_a_new_preview`, in the style of `rc_astro_preview_outdated`
- [ ] **Step 2: Run and see them fail. Step 3: Implement**, removing the old code, its tests and the export of `mean_star_ellipticity`.
- [ ] **Step 4:** `grep -rn "star_shape_threshold\|correct_star_shapes\|mean_star_ellipticity" crates` finds only the hidden CLI
  option and the old-preset test.
- [ ] **Step 5:** Gates. **Commit** `feat: star shape correction uses the learned lens smear`.

### Task 5: Prepare before the first frame

**Files:** Modify `pipeline.rs`; create `star_correct/prepare.rs`.

**Interfaces — Produces:**
- `stack_range(..) -> Result<RangeStack>` in `pipeline.rs`: decode, calibrate, align and stack the frames `[start, end)` around a
  reference. `preview_single_window` uses it too. It takes the same gain function as the export (exposure steps **and**
  anti-flicker) and checks Cancel between frames. A starless reference returns before the other frames are loaded, except in the
  preview, which must still show a picture.
- `enum RangeStack { Starless, Stack { image: LinearImage, ref_stars: Vec<Star> } }`
- `learning_ranges(frames, window) -> Vec<(usize, usize)>`, `warmup_ranges(first_window_end, frames, window) -> Vec<(usize, usize)>`

**Decisions**
- **Learning:** up to 6 stacks spread over the sequence that share no frames. Positions are tried in an order that covers the sequence
  coarsely first, at most 18 tries, until 6 have stars.
- **Warm-up:** the 5 ranges right after the first output window, sharing no frames with it or each other, returned latest first. Short
  sequences return fewer, or none. Task 6 uses them.
- A single image learns from its finished stack and has no warm-up. A meteor-only run does neither.
- Progress: `Learning the lens smear: stack 2/6` and `Preparing the star correction: stack 3/5`. Time goes into
  `StageTimings.star_prepare_secs`; the per-frame time into `star_correct_secs`.

- [ ] **Step 1: Failing tests:**
  - `learning_ranges_do_not_overlap`: for 3, 7, 30 and 649 frames with window 5; 3 frames give one range `(0, 3)`
  - `warmup_ranges_run_backwards`: `(5, 649, 5)` gives `(25,30), (20,25), (15,20), (10,15), (5,10)`; `(5, 12, 5)` gives `(5,10)`
  - `daylight_ends_are_not_learned_from`: 10 starless, 10 starry and 10 starless frames still give a map
  - `cancel_stops_the_preparation`: cancel on the first `Learning` message returns `TlError::Cancelled` and writes no file
  - `preview_is_unchanged_by_the_shared_stacking_code`: hash of the preview, recorded before the change, correction off
- [ ] **Step 2: Run and see them fail. Step 3: Implement. Step 4:** Gates. **Commit** `feat(core): learn the lens smear before the first frame`.

### Task 6: Follow the stars

**Files:** Create `star_correct/track.rs`; modify `star_correct/{mod.rs,map.rs}`, `pipeline.rs`.

**Interfaces — Produces:**
- `Tracker::update(&mut self, stars: &[StarMeasure], ref_stars: &[Star], new_share: f32, frames_share: f32) -> Vec<StarFix>`
- `Tracker::skip(&mut self)` for a starless window
- `StarCorrector::warm_up(..)` and `correct(..)` pass the window's reference stars on. Preview and single image keep using
  `fixes_from_one_frame`.

**Decisions**
- **Movement:** `align_stars(previous_ref_stars, current_ref_stars, ..)` maps previous to current. A degree 4 polynomial then fits only
  what is left over. The test script matched stars within 7 px, which breaks at larger strides. If the alignment fails, all
  tracks start anew. With window size 1 the pipeline must detect stars for this.
- **History in new frames, not windows:** `new_share` is new frames divided by window size, at most 1; warm-up stacks and the first
  window count 1. `support` adds it up to 5. Averaging weight: `new_share / support`. Effective SNR:
  `mean_snr * sqrt(1 + max(0, support - new_share))`.
- **Shorter windows at the ends:** `frames_share = frames / window size`; the measured SNR is divided by its square root before averaging.
- **Clouds and twilight:** a 6 x 4 field of median brightness change, applied to the averages (as in `track.py`).
- **Missing stars:** fade out linearly over `clamp(round(1.2 / new_share), 3, 6)` windows, then drop.
- **New stars:** strength times `clamp((windows seen - 2) / 3, 0, 1)`, so an object in one or two windows is never corrected. Not
  used for tracks from the first window when there was no warm-up.
- **Wing pieces:** a real neighbour has its own place; a wing piece sits at the same offset beside *many* bright stars. While learning,
  stack the surroundings (radius 22) of at least 5 stars with SNR above 400 from the 3 x 3 regions around, scaled to the star's
  light, as a "bright halo" per region. A star fainter than 1/8 of a bright one within 20 px is absorbed if the halo predicts at
  least half of its light. Regions with fewer than 5 such stars use the smear shape, as `fix_v6.py` does.
  **This rule is new and untested.** If it fails its acceptance row in Task 7, such faint neighbours get strength 0 instead: they
  stay as they are, which is harmless.

- [ ] **Step 1: Failing tests** in `track.rs`:
  - `faint_stars_gain_strength_with_history`: SNR 8 rises to an effective SNR of at least 17 after the warm-up
  - `tracks_survive_large_steps`: 30 px per window plus rotation, at least 95% of tracks kept over 10 windows
  - `strength_is_steady`: noise of 1/SNR on each measurement, strength of a star with SNR 15 varies by `< 0.05` between windows
  - `a_cloud_does_not_make_stars_pulse`: brightness of one side falls to 40% and returns over 10 windows; amplitudes follow within
    10%, and strength changes by `< 0.10` per window
  - `a_star_behind_a_tree_fades_out`: at stride 1 no step above 0.20, and gone after 6 windows
  - `a_short_visitor_is_not_corrected`: seen in 2 windows, strength 0
  - `a_real_neighbour_stays_and_a_wing_piece_goes`: a bump beside all bright stars is absorbed, a single neighbour is kept
  - `daylight_gap_restarts_cleanly`: 20 skipped windows, then stars far away: no wrong matches
  - `shorter_edge_windows_do_not_change_strength`: windows of 3, 4 and 5 frames give the same strength within 0.05
- [ ] **Step 2: Run and see them fail. Step 3: Implement.**
- [ ] **Step 4: Parity** `tl02_tracking_matches_the_test_script` (`#[ignore]`): fed with `m01..m30.npy`, their brightest 300 stars as
  reference stars, no warm-up and `new_share` 0.2 from the start: the number of stars with smear above 0.20 and strength above
  0.5 at window 30 is within 5% of `trk30.npy`.
- [ ] **Step 5:** End-to-end test `first_frame_is_as_well_corrected_as_the_last`: 40 synthetic frames; the counts of corrected stars in
  the first and last output differ by `< 10%`. Gates. **Commit** `feat(core): follow stars through the sequence`.

### Task 7: Acceptance on real nights, texts and review

**Files:** Modify `tests/star_correct_real.rs`, `README.md`, `CHANGELOG.md`, `ROADMAP_PLAN.md` (section 12, item 7),
`docs/manual-test-checklist.md`, `docs/star-correction-findings.md`.

- [ ] **Step 1: Export** 35 frames each, window 5, correction off and on, into `test_output/star_correction/acceptance/`. The sources
  are only read: `tests/TL02`, the nights of 7 and 8 Aug 2026, and one other lens or
  aperture from the photo archive.
- [ ] **Step 2: Measure** with the methods of `real6.py` (wing light) and `eval6.py` (flicker, new points, neighbours). The wing
  values of `eval6.py` for faint stars are wrong, do not use them. Every row must hold:

| Check | Limit |
| :--- | :--- |
| Wing light, smear above 30%, SNR 15 and up (three nights) | at most 0.20 |
| Total light | within 5% |
| Added flicker per brightness group | at most 0.3 percentage points |
| Bright smeared stars newly above 5% flicker | none |
| Well corrected stars, window 1 against 20 | within 10% |
| New points not confirmed in independent stacks | under 3% |
| Corrected neighbours of the 50 brightest corner stars | no more than expected from the surroundings (test: 81 against 67) |
| Ground pixels changed | 0 |
| Star colour | R/G and B/G medians within 2% |
| Other lens or aperture | wings clearly reduced, no artefacts at 1:1 |

- [ ] **Step 3: Clouds and trees.** Look for a real passage in the four sequences. If there is none, rely on the synthetic tests of
  Task 6 and say in the report that no real cloud was tested.
- [ ] **Step 4: Look** at 1:1 crops of all corners and a clip per night, and send them to the user. Numbers do not replace this.
- [ ] **Step 5: Speed** per frame and for the preparation, written into the report.
- [ ] **Step 6: Texts.** README (feature list, command example), changelog, roadmap, checklist. State the limits: equally trailed
  stars are not corrected, and only the tested lenses are named.
- [ ] **Step 7: Review.** Gates, then the Neon reviewer of the `agy-team` skill on the whole diff. Fix what is confirmed.
- [ ] **Step 8: Commit** `docs: star correction`. Push, pull request and release only when the user asks.
