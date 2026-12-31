# Astro Timelapse Stacker — Long-Term Development Roadmap (v0.3.0 – v0.7.0)

**Source:** [GitHub Issue #2 (`improvements`)](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) + technical evaluation + [Fable review feedback](https://github.com/Batu-98/astro-timelapse-stacker/issues/2#issuecomment-7763170553)  
**Current Base:** `v0.8.0` (Phases 0–7 shipped; open hand checks in §12 item 4)  
**Working Style:** Primary roadmap for local development and rapid iteration. Each release is delivered in small, verifiable, backwards-compatible steps.

## Phase Status Summary

| Phase | Target Version | Focus | Status |
| :---: | :---: | :--- | :--- |
| Phase 0 | — | Baseline verification & PR #1 review closure | **Done** |
| Phase 1 | `v0.3.0` | Staged pipeline, proxy preview, orientation, watermark & resource control | **Done** |
| Phase 2 | `v0.3.5` | EXIF, starless passthrough, anti-flicker & core astro suite | **Done** |
| Phase 3 | `v0.4.0` | Standalone develop engine, RGB curves, Holy Grail keyframes, `.tlstack.xml` & read-only `.XMP` | **Done** |
| Phase 4 | `v0.4.5` | Streamlined layered masks & classical PSF star shape correction | **Done** |
| Phase 5 | `v0.5.0` | Profile-guided `wgpu` GPU acceleration | **Done** |
| Phase 6 | `v0.6.0` | Bundled Gaia catalog, ray-based plate solving & photometric star color | **Done** |
| Phase 7 | `v0.7.0` | Optional RC Astro tools (NoiseXTerminator, BlurXTerminator) | **Done** |
| Extra | `v0.7.0` | Own corner star correction close to BlurXTerminator (section 12, item 7) | **Done** |

---

## 1. Product Identity and Architectural Principles

What sets **Astro Timelapse Stacker** apart:
- **Single, lightweight, zero-install pure Rust binary (~10 MB)** — no heavy C libraries or external runtime required.
- **Bounded RAM (Streaming Ring Buffer)** — decodes each frame at most once across 500–1000 frame 24–60 MP RAW sequences.
- **Night Timelapse Specialist** — Sequator-class astro stacking + LRTimelapse-style Holy Grail / deflicker workflow in a single open-source tool.

### Core Architectural Decisions (Revised)

| Area | Decision | Rationale |
| :--- | :--- | :--- |
| **UI Layout** | `Program Settings` is a **Settings modal opened from the top menu bar**, not a left-sidebar workflow card; `Watermark` lives inside `Output`. The `GPU` option stays hidden until the GPU backend is ready (shipped in Phase 5). | Keeps the left sidebar focused strictly on the frame-processing workflow and avoids clutter or inactive options. |
| **Single Run Button** | Keep the existing `Start Batch Stack` / `Start Meteor Scan` buttons; new features add settings to these flows rather than introducing separate run buttons. | Users run everything from one place; the workflow stays simple and predictable. |
| **Cache vs. RAM** | `StageCache` is used **only for Proxy previews (`<= 1600 px`, ~6–10 MB/frame)**. Batch export runs strictly in **streaming mode** with no full-resolution intermediate copies kept in memory. | A single 24 MP 16-bit RGB frame is ~144 MB; full-resolution stage caching would violate the bounded-RAM guarantee. |
| **Proxy ≡ Export Consistency** | All spatial radii (`Feather`, `Clarity`, `Texture`, `Star Reduction`, `Denoise`) are defined **proportional to image dimensions** (`r_norm` / scaled to reference width) instead of fixed pixels. | Ensures the 1600 px proxy preview and the 6000 px final export match visually. |
| **Star Catalog & Plate Solving** | Instead of six format readers, **one bundled catalog asset**: **Gaia DR4 `G < 10` + Hipparcos bright-star supplement** (~475k stars, ~12.5 MB with quad pattern index), built and validated in AstroMosaic R8. Solved via **unit ray vectors** with camera model + pattern matching + log-odds verification; ASTAP is only an optional fallback for narrow fields. | AstroMosaic R8 solved 7/7 panels on real wide-angle data (ASTAP 0/7), 0.2–0.4 s per panel, zero false positives across 1,000 random fields. `BP−RP` color suffices for photometric calibration, and using ESA's archive as the sole source keeps licensing clean. |
| **XMP Strategy** | First implement **read-only `.XMP` import** (`WB`, `Tint`, `Exposure`, `ToneCurve`) alongside our non-destructive `.tlstack.xml` format. Defer `.XMP` writing to a later stage. | Adobe `crs:*2012` sliders are image-adaptive and `.xmp` sidecars belong to raw files; writing directly over stack outputs causes mismatches. |
| **Local Mask Simplicity** | Each local mask layer exposes only **4–5 core controls** (`Exposure`, `Contrast`, `WB/Tint`, `Saturation`) + `Feather`/`Invert`/`Opacity`. | Keeps both the UI and the develop engine clean, fast, and consistent. |
| **Measurement-Driven GPU** | Validate GPU migration against a real 24 MP NEF profile first; move single-frame **`develop` / preview** to GPU first, and add tiled stacking only if profiling proves it is a bottleneck. GPU → CPU fallback notifies the user via a **warning Toast**. | If RAW decode/disk is the bottleneck, a stack shader helps little; 15 frames of 24 MP `f32` would need ~5–6 GB VRAM without tiling. |
| **AI Modules** | `AI Star Shape` is out of scope (classical deterministic PSF only). `AI Auto Sky` was dropped on 2026-12-23 because *Find sky* does the job without a model. Denoise and star sharpening run through the **RC Astro command line tool that the user installs and licenses**; no own model and no ONNX runtime. | Eliminates the risk of hallucinated stars and keeps the core binary compact. |

---

## 2. Target UI and Pipeline Architecture

### UI Layout (`crates/tlstack-gui`)
- **Top Menu Bar (`panels/top_bar.rs`):** `File` · `View` · **`Settings`** *(Program Settings modal window: Performance profile `Eco/Balanced/Max`, RAM/Thread limits, Proxy resolution; Phase 5+ Compute mode / GPU selection; Phase 7+ RC Astro switch)* · `Help`
- **Viewport Toolbar (`panels/viewport_toolbar.rs`):** `Auto` (debounced proxy toggle) · `Refresh` (full-resolution instant refresh) · `90° CCW` · `90° CW` · `Flip H` · `Flip V`
- **Left Sidebar Accordion Cards (`panels/sidebar/model.rs`):**
  1. `Sequence & Calibration` *(existing)*
  2. `Sliding Window` *(existing)*
  3. `Star Alignment & Stacking` *(existing)*
  4. **`Astro Settings`** *(new — independent ON/OFF toggle per tool)*
  5. `Freeze Ground & Sky Mask` *(existing)*
  6. **`Photo Adjustments & Masks`** *(new — Phase 3 & Phase 4)*
  7. `Output` *(`Timelapse` / `Single image` switch; image sequence, video, Meteor Layered TIFF; shared gamma and EV; **Watermark** block)*. Single images that do not fit in RAM are processed in parts, and up to 2,048 frames are combined on the GPU, see `docs/superpowers/specs/2026-12-22-single-image-stack-design.md`.
  8. `Batch Queue` *(existing)*
- **Single Primary Run Action:** Keep the existing `Start Batch Stack` / `Start Meteor Scan` controls; no extra "Start Process" button is added.

### Proxy-Cached Preview vs. Streaming Export Architecture

```mermaid
flowchart LR
    subgraph Streaming["Batch Export (Full Resolution · Zero Intermediate Copies)"]
        E0["RAW/TIFF Decode + Calibration"] --> E1["Ring Buffer: Star Detect / Align / Stack (or Starless Passthrough)"]
        E1 --> E2["Astro Stage (Anti-Flicker, Star Tools, Color)"]
        E2 --> EM["Keep Meteors (adds the light cut from the frames)"]
        EM --> E3["Develop Stage (Tone, Curves, Masks, Keyframes)"]
        E3 --> E4["Orientation (Rotate/Flip) + Output Gamma + Watermark"]
        E4 --> E5["TIFF / PNG / JPEG / FFmpeg / Meteor Layered TIFF"]
    end

    subgraph Proxy["Interactive Preview (<= 1600px · LRU StageCache)"]
        P1["Proxy Frame / Stacked Proxy"] --> C1[("Proxy StageCache (Param Hash)")]
        C1 --> P2["Astro -> Develop -> Orientation -> Watermark"]
    end
```

---

## 3. Phase 0 — Baseline Verification & PR #1 Review Closure (Done)

**Goal:** Verify the completeness of PR #1 (`gui-revision`) + `v0.2.0` on `main` and close any remaining PR review items directly in the codebase.

### Checklist
1. Verify `v0.2.0` **Meteor Layered TIFF** controls work cleanly across the modular `crates/tlstack-gui/src/panels/sidebar/output.rs`, `state/mod.rs`, `actions/`, and `worker.rs`.
2. Check and resolve every PR #1 review item on `main`:
   - Toast overflow / deduplication and clearing stale run results
   - Center alignment of scrubber knob and excluded-frame markers
   - Ensure `Rescan` does not accidentally reset an existing `SkyMask`
   - Drag-and-drop guard while a batch run is active
   - Preset *modified* indicator after restart
   - Remove dead `preview_stats` branch and add the `frames.rs` filter clear (`×`) button
3. Establish the quality gate: `rustup component add clippy` and green `cargo clippy --workspace --all-targets -- -D warnings` + `cargo test --release --workspace`.

---

## 4. Phase 1 (`v0.3.0`) — Staged Pipeline, Proxy Preview, Orientation, Watermark & Resource Control (Done)

**Focus:** Clean pipeline backbone, responsive interactive preview, and finished image/video delivery.

### Scope
1. **`Settings` Window & Resource Control (`crates/tlstack-core/src/compute.rs`, `crates/tlstack-gui/src/panels/settings_window.rs`):**
   - `PerformanceProfile`: `Eco` (40% cores), `Balanced` (75% cores), `Max` (100% cores) + optional manual thread count and proxy cache memory budget (`cache_budget_mb`).
   - Bounded worker pool via `rayon::ThreadPoolBuilder` (UI thread never freezes).
   - `ComputeMode` abstraction (`Cpu` / `Gpu` / `AutoFastest`) ready under the hood, with the `GPU` UI option hidden until the real GPU backend arrives in Phase 5.
2. **Proxy `StageCache` & `Auto` / `Refresh` (`crates/tlstack-core/src/cache.rs`, `panels/viewport_toolbar.rs`):**
   - Parameter-hash-keyed LRU `StageCache` operating **only on Proxy (`<= 1600 px`)** (e.g., changing Watermark or Rotate does not re-run stack/astro stages).
   - `Auto` toggle (~180 ms debounced proxy updates) + `Refresh` button (instant full-resolution preview with all active settings).
   - Shared proportional radius helper (`ScaledRadius`: scaled to image width/short edge) across all spatial radii so proxy and export stay visually consistent.
3. **Preview & Export Orientation (`crates/tlstack-core/src/transform.rs`):**
   - Four controls: `Rotate 90° CW`, `Rotate 90° CCW`, `Flip Horizontal`, `Flip Vertical`.
   - **Never** mutates source RAW/TIFF files on disk; integrated into preview, mask coordinate mapping, and export.
4. **Watermark (`crates/tlstack-core/src/watermark.rs`, integrated inside `panels/sidebar/output.rs`):**
   - ON/OFF toggle, image picker (`.png`, `.jpg`, `.webp`), `Scale (%)`, `Anchor` (9 positions) + `Offset X/Y (%)`, `Opacity`.
   - **Clean Color Space:** Straight-alpha compositing in output gamma/sRGB space (final export step after `OutputGamma`) so PNG watermark colors and opacity remain accurate.
   - **Preset Storage:** Stored under the **user config directory** (`%APPDATA%\AstroTimelapseStacker\watermarks\` / XDG config) rather than `<exe_dir>`, with `.toml` + image path/copy and dropdown selection.
   - CLI flags: `--watermark <IMG>`, `--watermark-preset <NAME>`, `--watermark-scale`, `--watermark-opacity`, `--watermark-anchor`.

### Acceptance Criteria
- Proxy cache hit test (changing Watermark / Orientation does not re-execute upstream stages).
- 4× `Rotate 90° CW` and 2× `Flip H/V` return bit-identical to the original; source file `mtime`/hash unchanged.
- Same watermark proportions and scaled radii overlap visually on Proxy (1200 px) and Export (6000 px).
- `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --release --workspace` → 0 warnings.

---

## 5. Phase 2 (`v0.3.5`) — EXIF, Starless Passthrough, Anti-Flicker & Core Astro Suite (Done)

**Focus:** Solve the most critical astro and temporal challenges in night timelapses (including Holy Grail preparation).

### Scope
1. **EXIF Reader & Sensor Table (`crates/tlstack-core/src/exif.rs`, `data/camera_sensors.json`):**
   - Reads `FocalLength`, `Make`, `Model`, `ExposureTime`, `ISOSpeedRatings`, `FNumber` via `rawler` metadata for RAW and pure-Rust `kamadak-exif` for TIFF/JPEG.
   - Bundled `camera_sensors.json` (~10 KB) resolves `pixel_pitch_um` → plate scale (`arcsec/px`) and FOV, plus **Manual Override** fields for missing cameras or manual lenses.
   - Computes per-frame relative exposure (`EV_meta`) — directly feeding Phase 3 Holy Grail compensation.
2. **Starless / Daytime Frame Passthrough (`pipeline.rs`):**
   - When sunset/sunrise or heavily clouded frames fall below detected star or alignment inlier thresholds, routes through a configurable **Graceful Passthrough** (`Reference` or unaligned `Blend`) instead of leaving errors or broken output.
3. **Anti-Flicker (`ON/OFF` + `Strength 0.0..1.0` — `crates/tlstack-core/src/flicker.rs`):**
   - **Multi-Frame Architecture:** Uses lightweight scalar/thumbnail luma measurement across the sequence without holding full 24 MP frames in RAM.
   - **Ramp Preservation:** Operates on stacked output frames; preserves sunset/moonrise brightness ramps via Savitzky-Golay / low-pass smoothing while attenuating **high-frequency frame-to-frame flicker** and EXIF step discontinuities.
4. **`Astro Settings` Card (Position 4 — Independent ON/OFF per tool, `crates/tlstack-core/src/astro.rs`):**
   - **Star Masking & Star Saturation (`ON/OFF` + `Saturation` + proportional `Feather`):** Smooth star mask via `detect_stars` + star color boost without affecting background sky.
   - **Star Reduction (`ON/OFF` + `Strength`, proportional radius):** Gently shrinks outer star halos while preserving cores (no dark ringing).
   - **Catalog-Free Star Color Calibration (`ON/OFF`):** Balances atmospheric and light-pollution color cast using star ensemble white point / Planckian locus fitting without waiting for plate solving.
   - **Classical Chroma Denoise (`ON/OFF` + `Strength`, proportional radius):** Star-mask-protected chrominance noise reduction.

### Acceptance Criteria
- Synthetic ±15% flicker + linear sunset ramp test → high-frequency flicker reduced by `> 70%` while preserving overall sunset slope.
- Mixed daytime (0-star) + nighttime (starry) synthetic sequence → daytime frames pass cleanly via passthrough, night frames stack normally.
- Real `tests/TL01` Nikon D5300 `.NEF` files parse EXIF (`Make`, `Model`, `FocalLength`, `ISO`, `ExposureTime`) accurately.
- Star Reduction lowers FWHM while keeping cores intact and introducing no dark halo undershoot.

---

## 6. Phase 3 (`v0.4.0`) — Standalone Develop Engine, RGB Curves, Holy Grail Keyframes, `.tlstack.xml` & Read-Only `.XMP` (Done)

**Focus:** Tone/color development without an external editor, EXIF-assisted Holy Grail transitions, and non-destructive sidecar read/write.

### Scope
1. **Standalone Global Develop Engine (`crates/tlstack-core/src/develop.rs`):**
   - Master **ON/OFF** + one-click Reset.
   - `White Balance` (Temp), `Tint`, `Exposure`, `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks`, `Texture` (proportional), `Clarity` (proportional), `Deblur` (light edge-preserving unsharp), `Vibrance`, `Saturation`.
   - **RGB / Channel Tone Curve (`ui/curve_editor.rs`):** Monotone cubic Hermite spline + 16-bit 65,536-entry LUT (instant evaluation).
2. **Holy Grail Keyframe + EXIF Step Compensation (`crates/tlstack-core/src/keyframes.rs`):**
   - Automatically detects EXIF (`ISO`, `ExposureTime`, `FNumber`) exposure jumps from Phase 2 and compensates steps into a smooth baseline ramp + smooth cubic interpolation across user keyframes (`Exposure`/`WB`/`Tint`/`Curve`).
   - Keyframe markers displayed on the scrubber.
3. **Non-Destructive `.tlstack.xml` & Read-Only `.XMP` Import (`crates/tlstack-core/src/sidecar.rs`, `quick-xml`):**
   - **`.tlstack.xml` (Read + Write):** Stores global settings, curve points, and keyframes alongside the input folder (`sequence.tlstack.xml`) without touching raw files; auto-loaded when a folder opens.
   - **`.XMP` (Read-Only Safe Import):** Imports portable Lightroom / ACR `.xmp` sidecar values (`crs:Temperature`, `crs:Tint`, `crs:Exposure2012`, `crs:ToneCurvePV2012*`) into keyframes/preview. *(Never overwrites source RAW `.xmp` files.)*

### Acceptance Criteria
- `.tlstack.xml` full round-trip test + auto-load on folder open.
- Read-only WB/Exposure/Curve import test from a sample Lightroom `.xmp` + verification that source files stay untouched.
- Synthetic Holy Grail sequence with a 1 EV ISO jump eliminates the step discontinuity across frames.
- Curve + slider drag on Proxy (1600 px) stays `< 40 ms`.

---

## 7. Phase 4 (`v0.4.5`) — Streamlined Layered Masks & Classical PSF Star Shape Correction (Done)

**Focus:** High-impact local adjustments without bloating the UI, plus classical star shape correction.

### Scope
1. **Streamlined Layered Masks (`crates/tlstack-core/src/masks.rs`):**
   - Master **ON/OFF** + layer list (Add, Reorder, Duplicate, Delete, Rename, `Invert`, `ON/OFF`, `Opacity`, proportional `Feather`).
   - **4–5 Core Local Controls per Layer:** `Exposure`, `Contrast`, `WB / Tint`, `Saturation` *(aligned with §1 — avoids 14-slider/curve clutter per layer)*.
   - **4 Mask Types:**
     1. `Radial Gradient` (draggable center/radius/angle canvas handles, proportional feather, invert)
     2. `Brush Mask` (proportional brush, flow, eraser, Undo/Redo, compressed RLE/PNG persistence)
     3. `Auto Sky Mask` (uses sky/horizon mask + proportional feather/invert)
     4. `Foreground Mask` (inverted sky mask + independent proportional feather/invert)
   - All mask layers persist inside `.tlstack.xml`.
2. **Classical Star Shape Correction (`crates/tlstack-core/src/star_shape.rs`):**
   - **ON/OFF** + `Strength` + `Elongation Threshold` directly above `Star Reduction` in `Astro Settings`.
   - Measures 2nd-moment ellipticity on detected star patches and applies directional PSF symmetrization only above the elongation threshold; never hallucinates stars or bleeds outside the star mask.

### Acceptance Criteria
- Proxy vs. Export mask comparison: proportional feathering produces consistent falloff at 1600 px and 6000 px.
- Synthetic elliptical/coma star test shows marked ellipticity reduction with zero spurious point sources.

---

## 8. Phase 5 (`v0.5.0`) — Profile-Guided `wgpu` GPU Acceleration (Done)

**Focus:** Measurement-driven, tiled (low-VRAM) `wgpu` GPU acceleration with safe CPU fallback, backed by real 24 MP profiling rather than guesswork.

### Step 0 — Real 24 MP Nikon D5300 `.NEF` Profiling Findings (`tests/TL01`, 20 frames, `window=5`, 16 outputs, `--profile max`)
| Stage | Time (16 outputs) | Per Frame | Share (Astro ON · 46.0 s) | Share (Astro OFF · 26.0 s) | GPU Decision |
| :--- | :---: | :---: | :---: | :---: | :--- |
| `astro` *(5 tools enabled)* | 20.51 s | 1282 ms | 44.6% | — | Star patches remain CPU; `chroma_denoise` & CPU parallelization evaluated separately |
| `stack` *(N=5 bicubic + LocalMesh + Kappa-Sigma)* | 9.60 – 9.87 s | ~610 ms | 20.9% | **38.0%** | **Tiled GPU (`warp_and_stack.wgsl`)** — largest pure-parallel bottleneck |
| `decode+cal` *(RAW)* | 5.38 – 6.33 s | ~290 ms / input | 12.5% | 20.7% | Stays on CPU (sequential bitstream) |
| `develop` *(Texture+Clarity+Deblur + LUT + Vibrance)* | 4.46 – 4.56 s | ~282 ms | 9.6% | **17.5%** | **Fused GPU (`develop_and_mask.wgsl`)** |
| `align` *(RANSAC + LocalMesh)* | 1.83 – 1.88 s | ~115 ms | 4.0% | 7.2% | Stays on CPU |
| `masks` *(2 layers: Radial + Sky)* | 1.00 s | ~62 ms | 2.1% | **3.8%** | **Fused into the single `develop` GPU pass** (0 ms extra PCIe) |
| `stars` + `write` + `demosaic` | 2.37 s | ~148 ms | 5.0% | 9.1% | Already fast on CPU |

### Architectural Decisions & Scope (`crates/tlstack-core/src/gpu.rs`, default-on `gpu` feature)
1. **Headless `wgpu` Compute (`gpu` feature enabled by default; `--no-default-features` preserves the lightweight CPU build):**
   - Independent headless `wgpu` device decoupled from `eframe`/`glow` rendering (requests `adapter.limits()` to exceed the 128 MB default storage-buffer limit).
   - **Packed `u16` (`array<u32>`) Layout:** `LinearImage.data` (`&[u16]`) transfers zero-copy as 2 pixels = 3 `u32` (144 MB @ 24 MP, avoiding a 384 MB RGBA `f32` expansion); each WGSL thread writes one pixel pair (zero race conditions).
   - **`AutoFastest` Resolution Threshold (`> 2 MP`):** Interactive Proxy (`<= 1600 px`, 10–17 ms on CPU) stays on CPU to avoid PCIe overhead; full-resolution `Refresh` and `Batch Export` use GPU.
   - `Program Settings` exposes `Compute Mode` (`CPU` / `GPU` / `Auto (Fastest)`) + detected GPU name/backend; CLI adds `--compute <cpu|gpu|auto>`.
2. **Fused Tiled `Develop + Masks` Shader (`develop_and_mask.wgsl` + `box_blur.wgsl`):**
   - `STRIP_H = 512` rows (+ `3 × radius` blur halo); `DetailBase` blur planes stay in VRAM, processing `develop` and all active `masks` layers in a **single GPU upload/readback**.
3. **Tiled `Warp + Stack` Shader (`warp_and_stack.wgsl`):**
   - `STRIP_H = 128` rows; uploads only the required source row range (+ 4 px Catmull-Rom margin) per input frame (`< 250 MB` VRAM). Supports `Mean`, `Median`, `KappaSigma`, `LocalMesh`, `SkyMask`, `GroundMode`, `normalize_sky_brightness`, and `N=2` streak guard.
4. **Visible Fallback:** If no GPU adapter is available or a VRAM/shader error occurs, the pipeline cleanly falls back to CPU and informs the user with a **warning Toast** (`"GPU unavailable — running on CPU"`).

### Acceptance Criteria & Benchmarks
- Develop + Masks CPU vs. GPU diff `<= 2 / 65535` (100% on Point+Color+Masks and DetailBase sub-stages; `>= 99.8%` `<= 2/65535` combined, `RMSE = 3e-6`).
- Stack (Kappa-Sigma/Median/Mean) CPU vs. GPU diff: accounting for 1 ULP threshold rounding, **`<= 2 / 65535` across 99.9% of pixels and overall `RMSE < 1e-4`**.
- Forced GPU failure triggers clean CPU fallback + Toast notification under automated tests (`tlstack-core` unit/integration + `tlstack-gui` Toast tests).
- Real 24 MP Nikon D5300 `.NEF` (`tests/TL01`, 20 frames, `window=5`, 16 outputs, `--horizon 0.8`, `--profile max`, Develop + 2 Mask layers, **NVIDIA GeForce RTX 4070 / Vulkan**) CPU vs. GPU comparison:

| Stage (16 × 24 MP `.NEF`) | CPU (`--compute cpu`) | GPU (`--compute gpu`, RTX 4070) | Speedup |
| :--- | :---: | :---: | :---: |
| `stack` *(Kappa-Sigma + LocalMesh + SkyMask)* | 34.95 s | **16.36 s** | **2.14×** (-53.2%) |
| `develop + masks` *(Fused GPU pass)* | 14.43 s *(11.06 + 3.37)* | **5.79 s** *(5.72 + 0.07)* | **2.49×** (-59.9%) |
| **GPU-accelerated subtotal (`stack+dev+masks`)** | **49.38 s** | **22.15 s** | **2.23×** (-55.1%) |
| **End-to-end total (incl. RAW decode + write)** | **82.49 s** *(0.19 fps)* | **57.75 s** *(0.28 fps)* | **1.43×** (-30.0%) |
| **Peak RAM** | 1402 MB | 1692 MB | Bounded VRAM/RAM |

### Resolved Review Items (PR #12)
- CPU fallback always runs on untouched input (`img.data` is only updated after the GPU error scope returns clean).
- Stack strip source row bounds account for homography corners plus `LocalMesh` peak displacements between sample columns (`gpu_stack_mesh_peak_between_sample_columns_matches_cpu_across_strips`).
- **Stack strip buffer limits (`gpu.rs`):** `strip_h` dynamically halves (`>= 1`) to stay within `max_storage_buffer_binding_size` / `max_buffer_size`, or falls back cleanly to CPU if still too large.
- **Non-blocking Settings open (`gpu.rs`, `settings_window.rs`, `worker.rs`):** `gpu_device_info()` queries `adapter.get_info()` without compiling shaders and runs asynchronously on a background thread (`"Detecting GPU…"`).
- **Proxy `DetailBase` cache (`actions/`):** Interactive proxies (`<= 1600 px`) stay on the cached CPU `DetailBase` path even in `ComputeMode::Gpu`; full-resolution `Refresh` and `Batch Export` use the GPU.
- **Partial fallback reporting (`pipeline.rs`):** `RunReport.compute_backend_used` explicitly reports mid-run CPU fallbacks (`"GPU (...) (N stage(s) fell back to CPU)"`).
- **`AutoFastest` migration (`state/mod.rs`, `app.rs`, `actions/`):** `PersistedGuiState.settings_version` (`0 -> 1`) performs a one-time upgrade of pre-`v0.5.0` implicit `Cpu` defaults to `AutoFastest` while preserving explicit `v1+` `Cpu` choices.
- **`FORCE_GPU_FAILURE` test isolation (`gpu.rs`, `integration_tests.rs`, `actions/`):** Shared `lock_gpu_test()` and panic-safe `with_forced_gpu_failure_for_test(...)` synchronize GPU failure tests process-wide.

---

## 9. Phase 6 (`v0.6.0`) — Bundled Gaia Catalog, Ray-Based Plate Solving & Photometric Star Color (Shipped)

**Focus:** Port the wide-field ray-based solver validated on real data in AstroMosaic R8 (ADR-0043) to Rust, enabling single-reference-frame solving + homography WCS propagation and photometric star color calibration.

### Why the R8 Approach Replaces Hipparcos/Tycho-2 + TAN Quad-Hash (Comparison Summary, 2026-12-16)
| Topic | Previous Phase 6 Plan | AstroMosaic R8 (Shipped in v0.3.0) |
| :--- | :--- | :--- |
| Catalog | Hipparcos/Tycho-2 `mag <= 9`, ~100k, ~2–4 MB | Gaia DR4 `G < 10` + 51 Hipparcos stars, 474,790 stars, 12.5 MB (incl. 86k patterns), manifest + SHA-256, reproducible builder |
| Color | `B-V` | Gaia `BP−RP` (0.05 mag steps; missing-value sentinel) |
| Method | Image-plane TAN/TAN-SIP, EXIF scale ±15%, quad-hash | Camera unit rays ("lost-in-space"), scale-invariant pattern code, Kabsch rotation, log-odds `>= ln(1e9)` verification |
| Focal Tolerance | ±15% | Practically ±5% (rotation-only verification; R8 Q-071 item 4) |
| Validation | Synthetic only | Real data 5/5, 23/23, 7/7 panels; P95 1.35–1.57 px; 0 accepts across 1,000 random fields |

Across typical timelapse focal lengths (14–50 mm; narrowest case D5300 + 50 mm ≈ 26° long edge), every frame falls inside R8's `>= 8°` coverage, relegating the ASTAP bridge to an optional fallback.

### Scope
1. **Bundled Catalog Asset (`crates/tlstack-core/src/catalog.rs`):**
   - Asset produced by AstroMosaic's `tools/build_star_catalog.py` builder (`stars` at 20 bytes/star: unit vector, G, BP−RP, proper motion, source flag; 1° cell cone query; quad pattern tables bucketed by A–B arc bands; `manifest.json`, `LICENSE-DATA.txt`).
   - Rust side: `.npy` reader or single-`.bin` builder output with read-only memory mapping; manifest hash verification, clean warning on missing/corrupt asset with fallback to catalogless mode.
   - Search order: configured path → environment variable → `catalog/` next to executable → user data directory. `Astro Settings` displays catalog version, path, and verification status (resolving R8 Q-071 item 2 upfront).
   - **Licence:** Gaia data is CC BY-NC 3.0 IGO ("ESA, Gaia DPAC"; verified on ESA pages 2026-12-17 — any use with financial gain requires prior ESA authorization; see [docs/hardening-plan.md](docs/hardening-plan.md) §2). Code stays MIT; the catalog ships as a separate data component with its own licence text, noted in `THIRD_PARTY_NOTICES.md` and release notes (same model as AstroMosaic Q-070).
2. **Ray-Based Plate Solving (`crates/tlstack-core/src/platesolve.rs`):**
   - Converts stars detected with Phase 2 `resolve_optics` (EXIF focal length + sensor pixel pitch) into camera-frame unit rays (initially `k1 = k2 = 0`).
   - Selects pattern stars inside `SkyMask`, within 60% of the half-diagonal from principal point, and `> ~5°` away from the ground boundary (avoiding refraction and unknown distortion).
   - Pattern code match → candidate rotation (Kabsch, mirror patterns rejected) → full-field catalog projection verification; log-odds `>= ln(1e9)` (pattern quad stars excluded from evidence). After acceptance, refits rotation + focal length (plus `k1` at 40+ matches).
   - Focal tolerance ±5%; **focal sweep** for zoom lenses whose EXIF focal length may drift further (R8 Q-071 item 4).
   - Blind search budget capped at 10 s per frame; falls back to the next suitable reference frame if unsolved.
   - Optional **ASTAP CLI bridge** strictly as fallback for `< 8°` fields or explicit user preference.
   - **Code-porting note:** AstroMosaic is GPL-3.0-only while this project is MIT. Author-written code can be relicensed; any snippet copied directly from SetiAstro (GPL-3) must **not** enter the MIT codebase — inspect file-by-file before porting. `tetra3` (Apache-2.0) methods may be used with attribution.
3. **WCS Propagation & Timelapse-Specific Advantages:**
   - Pose solved on the reference frame propagates immediately to remaining frames via the existing star homography (+ `16×12 LocalMesh`), with clean fallback on unsolved frames.
   - EXIF `DateTimeOriginal` is present per frame: proper motion is propagated to the capture epoch, and the Moon plus bright planets (Venus, Mars, Jupiter, Saturn) are masked before refit (R8 Q-071 item 3).
4. **Photometric Star Color Calibration (`ON/OFF`):**
   - Builds on Phase 2's catalog-free Planckian mode: when WCS is solved, converts matched stars' Gaia `BP−RP` color to effective temperature for RANSAC/median photometric color calibration (skipping stars missing `BP−RP`).

### Acceptance Criteria
- **Real data:** Blind-solve reference frame on `tests/TL01` (24 MP D5300 `.NEF`) and at least one 14–24 mm wide-angle sequence; catalog match P95 `< 2 px`; median blind solve `< 3 s`, max `10 s`.
- **Zero false positives:** 1,000 randomized/shuffled star fields produce zero accepted candidates.
- **Synthetic:** 10-frame scene with known RA/Dec + wide-angle radial distortion achieves `< 1.0 px` RMS across plate solve + homography WCS propagation; solves within ±5% focal error and with focal sweep for larger errors.
- **Catalog:** Manifest hashes verified; corrupt files rejected; pipeline continues smoothly in catalogless mode when catalog is absent.
- **Color:** Artificially color-shifted stars converge toward catalog `BP−RP` temperatures.
- **Notices:** Release package includes the catalog licence text and `"ESA, Gaia DPAC"` credit.

---

## 10. Phase 7 (`v0.7.0`) — Optional RC Astro Tools (Shipped)

**Focus:** NoiseXTerminator and BlurXTerminator on every stacked frame, without a new dependency. Design: `docs/superpowers/specs/2026-12-23-rc-astro-design.md`.

### Scope (`Settings -> RC Astro`, off by default)
- The program calls the user's own `rc-astro` command line tool; nothing of it is bundled or downloaded. A missing program or licence stops the run with a message instead of silently leaving the tools out.
1. ~~**AI Auto Sky & Foreground Segmentation**~~ — **dropped (2026-12-23):** *Find sky* (`v0.6.0`) finds the mask without a model and is good enough.
2. **NoiseXTerminator (`ON/OFF`, denoise, colour denoise):** the whole frame.
3. **BlurXTerminator (`ON/OFF`, sharpen):** the sky only, through the sky mask; skipped on starless frames.
4. Tried and rejected: GraXpert (71-78 s per frame, smears rock texture) and DeepSNR (made for mono or drizzled data).

---

## 11. External Crates and Data Asset Matrix

| Phase | Crate / Asset | Purpose | Notes |
| :---: | :--- | :--- | :--- |
| Phase 1 | `image` (`webp` feature) | `.PNG`/`.JPG`/`.WEBP` watermark reading | In workspace |
| Phase 1 | `directories` (or `eframe` storage dir) | User config folder (watermarks/models/settings) | Avoids `<exe_dir>` write-permission issues |
| Phase 2 | `kamadak-exif` | TIFF/JPEG EXIF parsing (`rawler` for RAW) | Lightweight, pure Rust |
| Phase 2 | `data/camera_sensors.json` | Sensor `pixel_pitch_um` lookup table | Bundled (~10 KB) |
| Phase 3 | `quick-xml` | `.tlstack.xml` read/write + `.XMP` read | Lightweight, pure Rust |
| Phase 5 | `wgpu` + `pollster` + `bytemuck` | Compute shaders (Vulkan/DX12/Metal) | Default-on `gpu` feature |
| Phase 6 | `catalog/` (Gaia DR4 `G < 10` + Hipparcos supplement; AstroMosaic R8 builder) | Bundled wide-field star catalog + quad pattern index | ~12.5 MB separately licensed data component (CC BY-NC 3.0 IGO), manifest + SHA-256 |
| Phase 7 | none | RC Astro runs as an external program | Installed and licensed by the user |

---

## 12. Open Questions (To Be Decided Later)

1. **Sky-Map-Aware Nebulosity, Dust & H-Alpha Boost:**
   - *Trade-off:* Unmodified DSLR/mirrorless cameras block most H-alpha (656 nm) with their IR-cut filter; boosting the red channel purely from sky coordinates could conflict with our **"never fabricate data"** principle.
   - *Options:*
     - (A) Drop from scope and offer only classical contrast/nebulosity tools operating strictly on real image data, or
     - (B) Add after Phase 6 as an **off-by-default, clearly labeled ("Astro-Modded Cameras")** optional mode (with a compact built-in Messier/Sharpless/Barnard region catalog).
2. **Adobe `.XMP` Write Support:**
   - Phase 3 implements safe read-only `.XMP` import. Exporting stack settings as Adobe `.XMP` (e.g., generating fresh `.xmp` sidecars in a separate export folder while never overwriting source RAW `.xmp` files) will be revisited after Phase 4+ based on user demand.
3. **Look of the Previous Folder in a Folder Without a Sidecar (2026-12-23):**
   - Opening a folder that has no `sequence.tlstack.xml` clears keyframes and mask layers but keeps the develop settings (exposure, tone curve) of the folder before it. A test expects this, so it stays for now.
   - *Options:* (A) keep it, so one look can be used on several folders; (B) start every new folder neutral, and use a preset to carry a look over.
4. **Still to Check by Hand (2026-12-23):**
   - `[` / `]` with the physical AltGr key on a Turkish Q keyboard, and star saturation in the GUI preview (both fixed and tested without the GUI).
   - The message and the output when no GPU is available (section 7 of the [manual checklist](docs/manual-test-checklist.md)).
   - The status bar showed the same text for a long time during runs in parts. Not reproduced; the GUI already asks for a repaint every 33 ms during a run.
5. **FITS Files Not Tested Yet (2026-12-23):**
   - Checked with real colour frames: N.I.N.A. (ToupTek ATR585C, `ROWORDER = 'TOP-DOWN'`) and ZWO Seestar S30 Pro (no `ROWORDER`). Both are upright, not mirrored and have the right colours, so frames with `BAYERPAT` and no `ROWORDER` are rightly taken as top row first.
   - Still open: mono camera frames without `ROWORDER` (taken as bottom row first, the standard), and a plate solution on real FITS frames. The files at hand cover 1.8-7.5°, below the 8° the star catalog is made for.
6. **Photometric Star Colour, Left Open (2026-12-23):**
   - Proper motion to the capture date and masking of the Moon and bright planets are not built. Proper motion is far below a pixel for nearly all stars at these scales, and a planet is one outlier among thousands of stars.
   - No camera spectral response is modelled. On real frames `ln(B/G)` rises only 0.45-0.8 times as fast as black-body colours; a colour matrix per camera could correct that.
   - The preview solves its own window, and the export smooths the gains over time, so the two can differ slightly.
7. **Own Corner Star Correction Close to BlurXTerminator (decided 2026-12-23, built 2026-12-24):**
   - *Built:* every sequence learns its own smear map, and each star is followed through the sequence. Design: `docs/superpowers/specs/2026-12-24-star-correction-design.md`. Results and limits: `docs/star-correction-findings.md`.
   - *Why:* `Star shape correction` rounds only the bright core of a star. The faint coma wings, which the eye sees at 1:1, mostly stay. Median of the 25 brightest stars in two corners of a TL02 stack (5 frames, 24 MP), relative to the uncorrected light within 4 px:

     | | Light 3-12 px out (left / right corner) | Light within 3 px (left / right corner) | Extra time per frame |
     | :--- | :---: | :---: | :---: |
     | Uncorrected | 0.50 / 0.64 | 0.82 / 0.78 | - |
     | Star shape correction 0.8 | 0.37 / 0.41 | 0.62 / 0.58 | about 0.3 s |
     | BlurXTerminator, sharpen 0 | 0.07 / 0.09 | 1.02 / 0.89 | about 12 s |

   - *Goal:* put the light of the wings back into the star for users without RC Astro, instead of only squeezing the star.
   - *First idea, not tested:* measure the mean star of each region (its PSF) from bright single stars, then deconvolve towards a round star, limited by the noise and by the sky mask.
   - *Limits that stay:* classical and deterministic (no AI model, see *AI Modules* above), written from published methods and not from RC Astro's software or its output, no invented stars, ground untouched, no visible flicker in a sequence.
   - *Judge it by:* the light in the wings and a 1:1 view, not only by ellipticity. Ellipticity of the core fell from 0.38 to 0.20 while the picture hardly changed.
8. **Stretch: Twilight Transitions (2026-12-29):**
   - The first version of Stretch is for night only: one fixed curve for the whole sequence. Sunset and sunrise support, by adding Amount and Sky black to the develop keyframes, follows if it is needed. Design: `docs/superpowers/specs/2026-12-29-stretch-design.md`.

---

## 13. GitHub Issue Breakdown

[Issue #2](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) can remain the master **Epic / Tracker**, split into these child issues:

1. `[v0.3.0] Settings window (resource/thread limits), Proxy StageCache (Auto/Refresh + proportional radii), Rotate/Flip & Output Watermark`
2. `[v0.3.5] EXIF/Sensor resolver, Starless/Daytime Passthrough, Ramp-Preserving Anti-Flicker & Astro Basics (Star Mask/Saturation/Reduction, Catalogless Color, Chroma Denoise)`
3. `[v0.4.0] Standalone Develop Engine, RGB Curves, EXIF-Aware Holy Grail Keyframes, .tlstack.xml & Read-Only .XMP Import`
4. `[v0.4.5] Streamlined Layered Masks (4–5 local controls, Radial/Brush/Sky/Foreground) & Classical PSF Star Shape Correction`
5. `[v0.5.0] Profile-Guided wgpu GPU Acceleration (Develop/Preview first, tiled stack if bottleneck) with Toast Fallback`
6. `[v0.6.0] Bundled Gaia DR4 Catalog, Ray-Based Wide-Field Plate Solving (port of AstroMosaic R8) + WCS Propagation & Photometric Star Color`
7. `[v0.7.0] Optional RC Astro Tools (NoiseXTerminator & BlurXTerminator)`

---

## 14. Engineering Rules and Quality Gates

- **Zero Source File Mutation:** No preview, orientation, mask, sidecar, or watermark operation ever modifies original RAW/TIFF files on disk.
- **Bounded RAM and VRAM Guarantee:** Batch export always stays in streaming mode; `StageCache` is strictly for proxy previews. GPU paths run tiled; every buffer is sized against the adapter's `max_buffer_size` / `max_storage_buffer_binding_size` limits before allocation, shrinking strips or falling back to CPU up front if exceeded.
- **Backwards Compatibility (Reading and Behavior):** Existing `.toml` presets and saved GUI states (`#[serde(default)]`) must not break. Any change to default behavior (such as a new default compute backend) ships with a state migration and release note. CPU output remains bit-identical across versions; any intentional change documents the delta and reason in release notes.
- **CPU Reference Path and Safe Fallback:** The CPU path is the canonical reference. Every alternative backend (GPU) maintains parity tests against CPU within defined tolerances. Fallback always runs on untouched input: an alternative backend writes its result only after all error checks pass cleanly.
- **Graceful Degradation for Optional Components:** If GPU, star catalog, ASTAP, FFmpeg, or AI models are missing or corrupt, the user sees a clear warning (Toast / CLI message) and the workflow continues without crashing.
- **Never Block the UI Thread:** GPU initialization, catalog loading, folder scanning, and similar work run on background threads; the UI never stalls beyond one frame.
- **Acceptance on Real Data:** Synthetic tests verify correctness rules; real data (e.g., `tests/TL01`) proves acceptance. Matchers and solvers (plate solving, star matching) must also pass false-positive tests on randomized/shuffled inputs.
- **Data and Licence Hygiene:** Code is MIT-licensed. Code incompatible with MIT (such as GPL sources) is never copied; only author-written or MIT/Apache/BSD-compatible code is included, preserving notices. LGPL dependencies (`rawler`, LGPL-2.1) satisfy source availability and relinking requirements. Any bundled data asset (such as the Phase 6 Gaia catalog, CC BY-NC 3.0 IGO) ships separately with its own licence text, credit line, manifest, and SHA-256 checksums, documented in `THIRD_PARTY_NOTICES.md`.
- **Test Isolation:** Test hooks that mutate process-wide state (e.g., `set_force_gpu_failure_for_test`) must be guarded by a shared lock or thread-local scope so parallel tests never interfere.
- **Mandatory Build, Lint, and Performance Gate:** At the end of every phase, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`, `cargo test --release --workspace --locked`, and `cargo build --release --workspace --locked` must pass with 0 errors and 0 warnings; the exact same checks run on every PR in CI (`.github/workflows/ci.yml`). Regenerate `THIRD_PARTY_NOTICES.md` with `python tools/third_party_notices.py` whenever dependencies change. End-to-end `tests/TL01` CPU time must not regress by more than 10% compared to the previous phase.
