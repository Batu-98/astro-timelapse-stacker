# Single Image Stack (Phase 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stack all included frames into one image file from the GUI, with a RAM check and a clearer Output panel.

**Architecture:** `StackConfig` gains an optional `single_image`. At entry the pipeline turns such a config into an effective one (window = all frames, other outputs off, anti-flicker off) and runs its normal loop over one window. The GUI adds a mode switch and passes the reference index.

**Tech Stack:** Rust 2021, egui, existing crates only.

**Spec:** `docs/superpowers/specs/2026-12-22-single-image-stack-design.md`. Phase 2 (in parts, GPU above 32 frames) is not in this plan.

## Global Constraints

- Timelapse output stays bit-identical (`plate_solve_off_is_bit_identical` keeps passing).
- Old presets and saved GUI state load as Timelapse. No new dependency. UI text is English.
- RAM need = `(frames + 4) × 6 × width × height` bytes; fits when need ≤ free RAM − 1 GiB; unknown free RAM skips the check.
- Work on branch `feat/single-image-stack`. Leave the untracked `.unsloth-packages/`, `qa_tmp/` and the FITS plan alone.
- Gates before every commit:
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`
  - `cargo test --release --workspace --locked`
  - `python tools/third_party_notices.py --check`
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. **Reference at the first or last frame:** the still matches that frame's framing; no panic. (Task 2)
2. **Starless or cloudy reference:** passthrough may use the reference alone; the user gets a warning, not plain success. (Tasks 2, 4)
3. **Every neighbour fails alignment:** the file is written, `frames_combined` is 1, and the GUI warns. (Tasks 2, 4)
4. **File name typed as `night.tif`, `a/b`, or blank:** no `night.tif.tif`, no path escape, blank becomes `stack_single`. (Task 2)
5. **Two queued jobs for one folder:** two files, neither overwritten. (Task 2)

## File Structure

| File | Change |
| :--- | :--- |
| `crates/tlstack-core/src/single_image.rs` (new) | Config type, RAM estimate, file naming |
| `crates/tlstack-core/src/{sysinfo,error,stack,pipeline,preset,lib}.rs` | Free RAM, error, scratch buffer, single window, preset fields, exports |
| `crates/tlstack-gui/src/app.rs`, `state/mod.rs`, `actions/{mod,runs}.rs`, `worker.rs` | State, reference, RAM check, queue, messages |
| `crates/tlstack-gui/src/panels/sidebar/{output,sequence,model,window}.rs`, `panels/{bottom_bar,frames,mod}.rs` | Panel, labels |
| `crates/tlstack-gui/src/panels/memory_dialog.rs` (new) | "Not enough RAM" window |

---

### Task 1: Core building blocks

**Files:** Create `single_image.rs`; modify `sysinfo.rs`, `error.rs`, `stack.rs`, `lib.rs`. Tests in each module.

**Produces** (all exported from `lib.rs`):
- `pub struct SingleImageConfig { pub ref_index: Option<usize>, pub file_stem: String }` (Clone, Debug, PartialEq, Serialize, Deserialize; `None` = middle frame)
- `pub const DEFAULT_SINGLE_IMAGE_STEM: &str = "stack_single"`
- `pub fn single_image_required_bytes(frames: usize, width: u32, height: u32) -> u64`
- `pub fn fits_in_memory(required: u64, available: Option<u64>) -> bool`
- `pub fn sanitize_stem(raw: &str) -> String`
- `pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf`
- `pub fn available_memory_bytes() -> Option<u64>` in `sysinfo.rs`
- `TlError::NotEnoughMemory { frames: usize, required_mb: u64, available_mb: u64 }`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn memory_estimate_and_limit() {
    assert_eq!(single_image_required_bytes(20, 6000, 4000), 24 * 6 * 24_000_000);
    const GIB: u64 = 1 << 30;
    assert!(fits_in_memory(3 * GIB, Some(4 * GIB)));
    assert!(!fits_in_memory(3 * GIB + 1, Some(4 * GIB)));
    assert!(!fits_in_memory(1, Some(GIB / 2))); // no underflow
    assert!(fits_in_memory(u64::MAX, None));
}

#[test]
fn stem_is_cleaned() {
    assert_eq!(sanitize_stem("night.tif"), "night");
    assert_eq!(sanitize_stem("night.TIFF"), "night");
    assert_eq!(sanitize_stem("m31.v2"), "m31.v2");
    assert_eq!(sanitize_stem("../a/b"), "b");
    assert_eq!(sanitize_stem("a:b?"), "a_b_");
    assert_eq!(sanitize_stem("  "), "stack_single");
    assert_eq!(sanitize_stem(".."), "stack_single");
}
```

Also: `unique_output_path_never_reuses_a_name` (in a temp folder: `s.tif`, then after creating it `s_2.tif`, then `s_3.tif`), and `available_memory_is_plausible` (on Windows and Linux: `Some`, above 0).

- [ ] **Step 2: Run** `cargo test -p tlstack-core --lib single_image` → fails to compile.
- [ ] **Step 3: Implement.** `sanitize_stem`: last path component (split on `/` and `\`), strip one trailing `.tif/.tiff/.png/.jpg/.jpeg` ignoring case, replace `<>:"|?*` with `_`, trim spaces and dots. `available_memory_bytes`: `GlobalMemoryStatusEx` (`ullAvailPhys`) through the same `extern "system"` style as `process_memory_mb`; `MemAvailable` from `/proc/meminfo` on Linux; `None` elsewhere. Error text: `Not enough memory: stacking {frames} frames needs about {required_mb} MB, {available_mb} MB is free. Include fewer frames.`
- [ ] **Step 4: Remove the per-pixel allocation above 32 frames.** Add test `kappa_sigma_above_32_matches_reference` in `stack.rs`: 40 samples of 0.2 ± 0.001 plus one 0.9 give a result within 0.001 of 0.2, equal to a plain re-implementation in the test. Then give `combine_samples` a `scratch: &mut Vec<f32>` parameter, one per strip, used only for `n > 32`. The `n <= 32` path is untouched.
- [ ] **Step 5: Let stacking be cancelled.** Move the body of `stack_window` to `pub(crate) fn stack_window_cancellable(.., cancel: Option<&AtomicBool>) -> Option<LinearImage>`: each strip returns early once the flag is set, and the result is then `None`. `stack_window` keeps its signature and passes `None`. Test `cancelled_stack_returns_none` (flag already set) and that an unset flag gives the same pixels as `stack_window`.
- [ ] **Step 6: Run the gates; commit** `feat(core): memory estimate, free RAM and file naming for single image stacks`.

### Task 2: One stack from all frames in the pipeline

**Files:** Modify `pipeline.rs`. Test: `crates/tlstack-core/tests/integration_tests.rs`.

**Consumes:** Task 1.
**Produces:**
- `StackConfig::single_image: Option<SingleImageConfig>` with `#[serde(default)]`, default `None`
- `StackConfig::has_output(&self) -> bool` (single image, sequence, video or meteor)
- `RunReport::frames_combined: usize`: frames in the still; 0 for timelapse runs

- [ ] **Step 1: Write the failing tests**, using the setup of `test_ring_buffer_end_to_end_sequence_io` (5 synthetic frames, linear TIFF) through a small helper `single_image_run(tag, ref_index, edit_cfg) -> (Result<RunReport>, PathBuf)`. `tag` makes the temp folder unique, since tests run in parallel. The helper does **not** create the output folder:

| Test | Asserts |
| :--- | :--- |
| `single_image_combines_all_frames` | `output_frames == 1`, `frames_combined == 5`, only `stack_single.tif` exists; sky RMSE against `SyntheticSequence::clean_reference` is lower than for the middle N=3 output |
| `single_image_reference_at_both_ends` | for `Some(0)` and `Some(4)`: 5 combined, and the still equals `preview_single_window` with `window_size = 5` and that centre |
| `single_image_defaults_to_middle` | `None` gives the same pixels as `Some(2)` |
| `single_image_ignores_timelapse_outputs` | with `write_sequence`, video and meteor export set: one file, no video, no meteor report |
| `single_image_does_not_overwrite` | two runs give `stack_single.tif` and `stack_single_2.tif`; the first file's bytes are unchanged |
| `single_image_counts_skipped_frames` | blank neighbours: `frames_combined == 1`, `alignment_failures == 4`, file written |
| `single_image_starless_reference` | blank reference, default passthrough: `passthrough_frames == 1`, `frames_combined == 1` |
| `single_image_rejects_bad_input` | 1 frame, or `ref_index = Some(5)` of 5: `InvalidConfig` |
| `single_image_progress_and_cancel` | progress reports every loaded frame; cancel set on the 2nd update returns `Cancelled` and leaves no output file |

- [ ] **Step 2: Run** `cargo test --release -p tlstack-core --test integration_tests single_image` → fails.
- [ ] **Step 3: Implement.** Add private `fn effective_config(cfg: &StackConfig, frames: usize) -> Result<Cow<StackConfig>>`. For a single image it validates, then returns a clone with `window_size = frames`, `write_sequence = false`, `video_export = None`, `meteor_export = None`, `flicker = FlickerConfig::default()`. Call it first in both `process_sequence` and `process_sequence_with_masters`; the windows are then `vec![(0, frames, ref)]`. Both "No output enabled" checks use `has_output()`.
- [ ] **Step 4: RAM check.** After the first frame is decoded, single image only: if `!fits_in_memory(..)`, return `NotEnoughMemory`. Put the decision in a pure `fn check_memory(frames, w, h, available: Option<u64>) -> Result<()>`, counting the need for the frames still to load, and unit-test it with fake values.
- [ ] **Step 5: Progress, cancel, writing.** While loading, send `stage = "Loading frame {k}/{n}"`, `completed_outputs = k`, `total_outputs = n + 1`; then `"Stacking {n} frames"`; finish at `n + 1`. Single image runs stack on the CPU through `stack_window_cancellable` when `n > 32`, and through `stack_window_with_compute` otherwise; check cancel after either. Create `output_dir` before writing (`effective_config` turns `write_sequence` off, so the existing `create_dir_all` does not run). Write to `unique_output_path(output_dir, &sanitize_stem(stem), ext)` with the same save call as the sequence. `frames_combined` is the number of images given to the stacker.
- [ ] **Step 6: Run the gates; commit** `feat(core): stack all frames into a single image`.

### Task 3: Presets and GUI state

**Files:** Modify `preset.rs`, `lib.rs`, `app.rs`, `actions/mod.rs`. Tests: `preset.rs`, `actions/tests.rs`.

**Produces:**
- `pub enum OutputMode { Timelapse (default), SingleImage }`
- `StackPreset::{output_mode: OutputMode, single_image_filename: String}`, placed before the table-valued fields
- `TlStackApp::{output_mode, single_image_filename}`
- `TlStackApp::reference_enabled_pos(&self) -> Option<usize>`: position among included frames of the included frame nearest the open one

- [ ] **Step 1: Write the failing tests.** `old_preset_loads_as_timelapse` (TOML without the fields); `single_image_preset_round_trip` (TOML round trip; `to_stack_config` gives `Some(SingleImageConfig { ref_index: None, .. })` and keeps `video_export`); `single_image_reference_follows_the_open_frame` (5 frames: open 3 with 1 excluded → `Some(2)`; open frame excluded → nearest included; none included → `None`); extend `new_settings_survive_the_preset_and_persisted_state_round_trip` with both fields.
- [ ] **Step 2: Run** `cargo test --release --workspace preset` → fails to compile.
- [ ] **Step 3: Implement.** Copy both fields in `to_stack_preset` and `apply_stack_preset`, like `enable_video`. `build_effective_config_for_output` sets `ref_index`. `request_preview_stack` uses `reference_enabled_pos` in place of its inline search (same tie rule: the earlier frame wins).
- [ ] **Step 4: Run the gates; commit** `feat(gui): remember the single image output mode`.

### Task 4: Running, RAM dialog, queue and messages

**Files:** Modify `actions/runs.rs`, `worker.rs`, `state/mod.rs`, `panels/mod.rs`; create `panels/memory_dialog.rs`. Test: `actions/tests.rs`.

**Consumes:** Tasks 1–3.
**Produces:**
- `struct MemoryShortfall { frames: usize, required_mb: u64, available_mb: u64 }`, `TlStackApp::memory_dialog: Option<MemoryShortfall>`
- `TlStackApp::single_image_shortfall(&self, available: Option<u64>) -> Option<MemoryShortfall>`: `None` in Timelapse mode or while no image is loaded
- `TlStackApp::any_output_enabled(&self) -> bool`
- `QueueSummary::skipped: Vec<String>`: one line per refused job

- [ ] **Step 1: Write the failing tests.** `memory_shortfall_only_in_single_mode` (fake free RAM); `single_image_needs_two_frames_and_an_output_folder` (nothing starts, a toast explains); `single_image_queues_without_timelapse_outputs` (all toggles off, still queued, for current and folders; folder jobs have `ref_index == None`); `single_image_result_message` (feed `BatchDone`: 24 of 24 → Success containing `24 frames combined`; 20 of 24 → Warning containing `20 of 24 frames combined`; passthrough with 1 combined → Warning containing `reference frame has too few stars`); `single_frame_folder_is_not_queued` (in single mode a folder with 1 frame counts as skipped in the toast, and a 2-frame folder is added); `queue_reports_skipped_jobs` (feed `QueueDone` with one entry → Warning containing its label).
- [ ] **Step 2: Run** `cargo test --release -p tlstack-gui single_image` → fails.
- [ ] **Step 3: Implement.** `start_batch_stack` and `add_current_to_queue` check frames, output folder and RAM first; on a shortfall they set `memory_dialog` and start nothing. `add_folders_to_queue` skips folders with fewer than 2 frames in single mode, because the core error would stop the whole queue. Output checks use `has_output()` / `any_output_enabled()`. The success toast keeps Open Folder.
- [ ] **Step 4: Dialog.** An `egui::Window` like the licence dialog. Title `Not enough memory`. Text: `Stacking {frames} frames needs about {x:.1} GB of RAM; {y:.1} GB is free.` Buttons: `Choose fewer frames` (opens the Frames panel) and `Cancel`.
- [ ] **Step 5: Queue.** Match `TlError::NotEnoughMemory` before it becomes a string: push `"{label}: {error}"` to `skipped` and continue. Every other error stops the queue as today.
- [ ] **Step 6: Run the gates; commit** `feat(gui): run and queue single image stacks with a RAM check`.

### Task 5: Output panel and labels

**Files:** Modify `sidebar/{output,sequence,model,window}.rs`, `bottom_bar.rs`, `frames.rs`. Test: tests in `model.rs`.

- [ ] **Step 1: Write the failing tests.** `output_summary_and_status_follow_the_mode`: Single image gives `"Single · TIFF 16"` and `Status::Ok` with every timelapse toggle off; back in Timelapse the earlier summary returns. `window_summary_in_single_mode` gives `"Preview only"`. The card title is `"Output"`.
- [ ] **Step 2: Run** `cargo test --release -p tlstack-gui model` → fails.
- [ ] **Step 3: Rebuild `section_output`** as in the spec sketch, split into `output_timelapse`, `output_single_image`, `output_look` and `output_watermark`. Video, meteor and watermark controls move unchanged, including hover texts. Labels: `Image sequence`, `Video`, `Meteor layers`. Watermark is a collapsing header, open by default when enabled. The RAM line turns to the warning colour on a shortfall; free RAM is re-read at most once per second. In Single image mode, when `mask_untouched` is true and the ground mode is not All sky, show the info box `Paint a sky mask to keep the foreground sharp.`
- [ ] **Step 4: Move Input gamma** to `section_sequence`, under "Input", with its current label.
- [ ] **Step 5: Labels in single mode.** Run button `Stack Single Image`, hover `Combine all included frames into one image`. Preview hover adds `Uses only {N} frames; the final image uses all {n}`. Frames footer `{n} frames -> 1 image`, or `Need at least 2 frames`. Sliding Window card shows an info box: `Single image uses all included frames. These settings only affect the preview.`
- [ ] **Step 6: Look at it.** Run the app on the demo sequence in light and dark themes at the narrowest sidebar width; check both modes, all outputs open, and that nothing overflows.
- [ ] **Step 7: Run the gates; commit** `feat(gui): clearer Output panel with a single image mode`.

### Task 6: Real data and documentation

**Files:** Modify `README.md`, `CHANGELOG.md`, `docs/manual-test-checklist.md`, `ROADMAP_PLAN.md`.

- [ ] **Step 1: Real run.** From `tests/TL02` (648 NEF, local only), stack 40 and then 150 consecutive night frames into a new temporary output folder; leave its existing `stacked_out` alone. Then include all 648 and confirm the RAM dialog appears if they do not fit. Paint or load a sky mask for these runs. Record frame count, time, peak RAM against the estimate, and skipped frames, and compare with the spec's "Measured before planning" table. Cancel one run during stacking and record how long it takes to stop. If peak RAM exceeds the estimate, raise the `+ 4` and update spec, plan and test.
- [ ] **Step 2: Inspect the still at 100 %:** round stars in centre and corners, clean horizon, no plane trails.
- [ ] **Step 3: Document.** README: the feature and the card name. CHANGELOG `[Unreleased]`: added and changed items with the measured numbers. Checklist: a "Single image" section covering run, cancel, second run, queue and RAM refusal. Roadmap: the Output card description, with phase 2 as open work.
- [ ] **Step 4: Run the gates; commit** `docs: single image stacking`.
