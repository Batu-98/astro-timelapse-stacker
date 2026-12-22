# Single Image Stack in Parts and on the GPU (Phase 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Single images of any frame count: in parts through a temporary file when RAM is short, and on the GPU up to 2,048 frames.

**Architecture:** Every frame is warped onto the reference grid as soon as it is loaded and kept as 16-bit samples in a `FrameStore` (RAM or temporary file). The store is then combined band by band by one integer algorithm with a CPU and a GPU version. This replaces the phase 1 stacking step for single images only.

**Tech Stack:** Rust 2021, wgpu 24 (WGSL), egui, existing crates only.

**Spec:** `docs/superpowers/specs/2026-12-22-single-image-stack-design.md`, section "Phase 2 design".

## Global Constraints

- Timelapse output stays bit-identical to `main` before this branch. No new dependency. UI text is English.
- Old presets and saved GUI state keep loading.
- RAM and disk runs give identical files. The combine step gives identical samples on CPU and GPU; no such claim for develop and masks.
- RAM need = `(frames + 7) × 6 × width × height`, plus `6 × frames × soft-edge pixels` in the core; fits when need <= free RAM - 1 GiB; unknown free RAM skips the check.
- Disk need = `6 × frames × (width × height + soft-edge pixels)`; fits when need <= free space - 1 GiB; unknown free space skips the check.
- The temporary file is gone after success, error, cancel and a killed process.
- Work on branch `feat/stack-in-parts`. Leave the untracked `.unsloth-packages/`, `qa_tmp/` and the FITS plan alone.
- Gates before every commit: `bash target/gatelogs/gates.sh` (clippy, clippy without default features, release tests, notices).
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. **The disk fills up during the run** (another program writes): an error that names the disk, no output file, no temporary file left. (Task 2)
2. **RAM shrinks between the GUI check and the run:** the dialog opens again instead of a bare error. (Task 5)
3. **Pixels no other frame covers** (corners after rotation, just above the horizon): the reference pixel is used, no black holes. (Task 2)
4. **Starless reference with either passthrough mode:** same result as phase 1, also in parts. (Task 4)
5. **Frames hundreds of positions from the reference** align correctly or are skipped, never stacked with a wrong transform. (Task 1)
6. **GPU lost or out of memory halfway:** the CPU redoes the combine from the store, with a notice. (Task 3)

## File Structure

| File | Change |
| :--- | :--- |
| `crates/tlstack-core/src/align.rs` | Guided alignment from a predicted transform |
| `crates/tlstack-core/src/frame_store.rs` (new) | Warping into the store, RAM and file storage, CPU combine, blending |
| `crates/tlstack-core/src/shaders/combine_u16.wgsl` (new), `gpu.rs` | GPU combine |
| `crates/tlstack-core/src/{pipeline,single_image,stack,sysinfo,error,lib}.rs` | Use the store, consent flag, disk space, errors; drop `stack_window_cancellable` |
| `crates/tlstack-gui/src/panels/memory_dialog.rs`, `actions/runs.rs`, `worker.rs`, `state/mod.rs`, `panels/sidebar/output.rs` | Ask, start or queue in parts, messages |

---

### Task 1: Guided alignment

**Files:** Modify `align.rs`. Tests in `align.rs`.

**Interfaces — Produces:** `pub(crate) struct GuidedAligner<'a>`; `new(ref_stars: &'a [Star], width, height, cfg: AlignConfig)`; `restart(&mut self)` (back to the reference, for the other direction); `align(&mut self, stars: Vec<Star>) -> Result<StarTransform>` (predict through the last aligned frame, refine against the reference, remember on success). `align_stars` keeps its signature and exact results; its refine, mesh and RMS steps move into a shared function.

- [ ] **Step 1: Write the failing tests** with a synthetic star field larger than the frame, rotating about a point outside it (seeded, 300 stars visible):
  - `guided_aligner_follows_a_long_sequence`: 60 steps up to a total shift of a third of the width: every transform maps known star positions within 1 px.
  - `guided_aligner_rejects_a_wrong_match`: an unrelated random star field gives `Err`, and the next good frame still aligns.
  - `guided_aligner_survives_a_gap`: 5 frames without stars, then a good one: aligned.
- [ ] **Step 2: Run** → fail. **Step 3: Implement.** Prediction: `H(last→this) · H(ref→last)`. If the step from the last frame fails, fall back to `align_stars` against the reference. Accept only with at least `max(4, min(ref, src) / 20)` matches, also for the fallback.
- [ ] **Step 4: Run** → pass; the existing alignment tests stay green. **Step 5: Gates; commit** `feat(core): align frames far from the reference through their neighbours`.

### Task 2: Frame store and CPU combine

**Files:** Create `frame_store.rs`; modify `sysinfo.rs`, `error.rs`, `lib.rs`. Tests in `frame_store.rs`.

**Interfaces — Produces (all `pub(crate)` unless noted):**
- `combine_u16(vals: &mut [u16], params: &StackParams, scratch: &mut Vec<u32>) -> u16`: `vals` holds valid samples only and is not empty.
- `struct StoreLayout`: `new(width, height, mask: Option<&SkyMask>, ground: GroundMode) -> Self`, `bytes(&self, frames: usize) -> u64`. Mask alpha <= 0.001 is ground, >= 0.999 is sky, between is soft edge; `ReferenceOnly` and `AllSky` store no ground samples.
- `enum StorePlace<'a> { Ram, File { dir: &'a Path } }`
- `FrameStore::new(layout, capacity: usize, place) -> Result<Self>`; `push(&mut self, img: &LinearImage, tf: &StarTransform, is_ref: bool, sky_offset: [f32; 3]) -> Result<()>`; `frames(&self) -> usize`
- `FrameStore::combine(&self, reference: &LinearImage, params: &StackParams, read_bytes: usize, combiner: &mut dyn BandCombiner, cancel: Option<&AtomicBool>, on_band: &mut dyn FnMut(usize, usize)) -> Result<LinearImage>`; a cancel gives `TlError::Cancelled`. `read_bytes` is the disk read size (file mode only). Combine blocks are at most `COMBINE_BLOCK_BYTES` = 64 MB in both modes, gathered straight from the stored frames in RAM mode. The flag is checked between combine blocks and between per-frame disk reads.
- `trait BandCombiner { fn combine(&mut self, samples: &[u16], frames: usize, params: &StackParams, out: &mut [u16]) -> Result<(), String>; }`: `samples` is frame after frame, `out.len() == samples.len() / frames`, 0 in `out` means no valid sample. `struct CpuCombiner`.
- `pub fn free_disk_bytes(dir: &Path) -> Option<u64>` in `sysinfo.rs` (`GetDiskFreeSpaceExW`; `None` elsewhere, and for a folder that does not exist yet use its nearest existing parent).
- `TlError::NotEnoughDisk { required_mb: u64, available_mb: u64 }`, `TlError::TempFile(std::io::Error)` with the text `Temporary file: {0}. Check the free space of the output drive.`

- [ ] **Step 1: Write the failing tests:**
  - `combine_u16_matches_float_combine`: for Mean, Median and KappaSigma 2.5, N in 1, 2, 3, 4, 33, 150 of seeded values 6000 ± 300 plus one 60000: Mean and Median within 1 of `combine_samples`; for Kappa-Sigma at least 99 % of 1,000 seeded sets within 1 (a sample on the rejection limit may fall either way). For N = 2 with the bright guard, `[1000, 60000]` gives 1000.
  - `store_matches_stack_window`: 9 synthetic frames with shifts and a rotation, soft mask, for every `GroundMode`: Mean and Median within 2 of `stack_window` everywhere; Kappa-Sigma: at least 99 % of samples within 2 (measure first, tighten if the real share is higher), no maximum.
  - `file_and_ram_stores_are_identical`: same input, `read_bytes` of one row and of the whole image: equal images.
  - `uncovered_pixels_use_the_reference`: a second frame shifted by half the width: the uncovered half equals the reference exactly.
  - `black_samples_count_as_samples`: `[0, 0, 900]` with Median gives at most 1.
  - `temp_file_disappears`: after `drop`, and after an error from a failing `BandCombiner`, the folder is empty.
  - `store_reports_a_full_disk`: a `Write` stub that fails with `StorageFull` gives `TlError::TempFile`.
  - `cancel_stops_combining`: a set flag gives `Cancelled`.
- [ ] **Step 2: Run** `cargo test -p tlstack-core --lib frame_store` → compile errors.
- [ ] **Step 3: Implement.** Warp with `sample_warped_sky`, add the sky offset, clamp, round, store `max(v, 1)`; write rows in parallel into one frame buffer. Ground samples of soft-edge pixels go to a second, compact plane in raster order. The file is one preallocated file, frame after frame, named `tlstack_<pid>_<counter>.tmp`; Windows: `share_mode(0)` and `FILE_FLAG_DELETE_ON_CLOSE | FILE_ATTRIBUTE_TEMPORARY`; other systems: remove the name right after opening. Kappa-Sigma: median and MAD in half steps, limit `max(kappa, 1) × max(1.4826 × MAD, 0.002 × 65535)` in fixed point: the factor `round(kappa × 1.4826 / 2 × 1024)` and the floor are computed once in `f64` and shared with the shader; the product saturates. Mean with integer rounding.
- [ ] **Step 4: Run the tests** → pass. **Step 5: Gates; commit** `feat(core): frame store that combines warped frames in bands`.

### Task 3: GPU combine

**Files:** Create `shaders/combine_u16.wgsl`; modify `gpu.rs`.

**Interfaces — Consumes:** `BandCombiner`, `CpuCombiner`. **Produces:** `pub(crate) struct AutoCombiner { .. }`, `AutoCombiner::new(mode: ComputeMode, pixels: usize) -> Self` (attempts the GPU when `should_attempt_gpu`), `run_info(&self) -> ComputeRunInfo`; it implements `BandCombiner`.

- [ ] **Step 1: Write the failing tests** (skipped without an adapter, guarded by `lock_gpu_test`, like the existing GPU tests):
  - `gpu_combine_is_identical_to_cpu`: N in 1, 2, 3, 32, 33, 150, 700, 2049 (falls back); all three modes; 5 % zeros and one all-zero pixel: equal output.
  - `gpu_combine_failure_falls_back_to_cpu`: with `with_forced_gpu_failure_for_test`, output equals the CPU output and `run_info().fallback_warning` is set.
- [ ] **Step 2: Run** → fail. **Step 3: Implement.** Order statistics by binary search over 16 bits (values) and 17 bits (deviations); integer sums and the fixed-point limit of Task 2. The array size is written into the shader source, rounded up to a power of two, one cached pipeline per size, at most 2,048; above that the CPU is used. After one failure the combiner stays on the CPU.
- [ ] **Step 4: Run** → pass. **Step 5: Gates (the no-GPU clippy matters here); commit** `feat(core): combine any number of frames on the GPU`.

### Task 4: Pipeline

**Files:** Modify `pipeline.rs`, `single_image.rs`, `stack.rs`. Tests: `integration_tests.rs`, `pipeline.rs`.

**Interfaces — Produces:** `SingleImageConfig.allow_parts: bool` (`#[serde(default)]`); `RunReport.in_parts: bool`; `pub fn single_image_disk_bytes(frames, width, height) -> u64` (without soft edge); `fn choose_place(ram_need, free_ram, disk_need, free_disk, allow_parts) -> Result<bool>` (true = parts).

- [ ] **Step 1: Write the failing tests:**
  - `choose_place_table`: fits → RAM; short and not allowed → `NotEnoughMemory`; short, allowed, disk fits → parts; disk short → `NotEnoughDisk`; unknown disk → parts; unknown RAM → RAM.
  - `single_image_in_parts_is_identical`: an override of free RAM (`with_free_memory_for_test`, `#[doc(hidden)] pub`, thread-local, read on the calling thread) forces parts: file bytes equal to the RAM run, `in_parts` true, the output folder holds only the image. Repeat with a soft mask, a starless reference in both passthrough modes, and one frame that cannot be aligned.
  - `single_image_parts_cancel_leaves_nothing`: cancel while loading and while combining: `Cancelled`, folder empty.
  - The phase 1 single image tests stay; `single_image_reference_at_both_ends` compares with the preview: at least 99 % of samples within 2 instead of exactly.
  - `single_image_rejects_wrong_alignment`: one frame with an unrelated star field is skipped and counted, not stacked.
- [ ] **Step 2: Run** → fail. **Step 3: Implement.** In single mode load the reference first and keep only it in the ring, then go outward: backward to the first frame, `restart`, forward to the last. Choose the layout after star detection on the reference, because passthrough ignores the mask. Every other frame is decoded, gets its EXIF gain, is detected, aligned with `GuidedAligner`, pushed and dropped. Drop the store, and with it the temporary file, right after combining. Alignment, passthrough and counting rules as today. The combined image replaces the `stack_window` result; all later stages stay. Progress: `Loading frame k/N`, `Stacking N frames`, then `Stacking N frames: part k/m` when m > 1. Disk read size: a quarter of the free RAM, between 64 MB and 2 GB. Remove `stack_window_cancellable` and the `long_stack` branch.
- [ ] **Step 4: Compare timelapse output with `main`:** the four CLI runs of phase 1 (N=5 plain, masked, all options, and N=35) give identical hashes.
- [ ] **Step 5: Gates; commit** `feat(core): stack single images in parts when RAM is short`.

### Task 5: GUI

**Files:** Modify `state/mod.rs`, `actions/runs.rs`, `worker.rs`, `panels/memory_dialog.rs`, `panels/sidebar/output.rs`. Tests: `actions/tests.rs`.

**Interfaces — Produces:** `MemoryShortfall` gains `disk_mb: u64`, `free_disk_mb: Option<u64>`, `then: AfterMemoryDialog` (`Run` or `Queue`); `process_in_parts(&mut self)` starts or queues with `allow_parts = true`.

- [ ] **Step 1: Write the failing tests:**
  - `parts_choice_starts_or_queues`: accepting with `Queue` adds one job with `allow_parts`; with `Run` starts the batch.
  - `parts_need_disk_space`: 1 MB free disk: `can_process_in_parts()` is false.
  - `folder_jobs_allow_parts`: jobs from `add_folders_to_queue` in single mode have `allow_parts`.
  - `queued_single_image_allows_parts`: `add_current_to_queue` sets `allow_parts` also when the job fits now.
  - `memory_error_reopens_the_dialog`: `WorkerMsg::MemoryShort(MemoryShortfall)` ends the run and opens the dialog, with no error message. The batch worker sends it instead of `BatchDone` (whose error is only text) when the core returns `NotEnoughMemory`.
  - `result_mentions_parts`: `in_parts` gives a result line with `processed in parts`.
- [ ] **Step 2: Run** → fail. **Step 3: Implement.** Dialog: the RAM line as today, then `Processing in parts gives the same result. It needs about {x} GB of temporary space in the output folder ({y} GB free) and takes longer.` Buttons `Process in parts`, `Choose fewer frames`, `Cancel`; the first is disabled with a hover text when the disk is too small. The amber RAM line adds `, will run in parts`.
- [ ] **Step 4: Run** → pass. **Step 5: Draw the dialog and panel off screen in both themes; gates; commit** `feat(gui): offer to process a single image in parts`.

### Task 6: Real data and documentation

- [ ] **Step 1: Real runs** from `tests/TL02` with a mask: 150 frames in RAM on the CPU, on the GPU, and forced into parts: all three files identical; record time and peak RAM and compare with phase 1 (173 s, 21.4 GB). Then all 648 frames in parts (about 95 GB on G:, delete afterwards): frames skipped, time, peak RAM. Kill one run in parts from outside and confirm that no temporary file stays.
- [ ] **Step 2: Inspect** the 648-frame still at 100 %. Compare stars at the frame edges with the 150-frame still. If peak RAM is above the estimate, raise the `+ 4` in code, spec and test. Measure how long Cancel takes in parts.
- [ ] **Step 3: Document:** README, CHANGELOG, checklist section 9, roadmap (phase 2 done), spec table.
- [ ] **Step 4: Gates; commit** `docs: single images in parts`.
