# Astro Timelapse Stacker

Lightweight, multi-threaded **night-sky timelapse sliding-window astro stacker** written in pure Rust (`tlstack-core`, `tlstack` CLI, and `tlstack-gui` native desktop app).

Designed to combine **Sequator-class astronomical stacking** (sub-pixel star alignment, wide-angle local lens distortion mesh, freeze-ground horizon masking, kappa-sigma satellite/airplane trail rejection, and pre-demosaic Dark/Flat/Hot-Pixel calibration) with a **bounded-RAM Ring-Buffer sliding-window pipeline** so every input RAW/TIFF frame is decoded only once.

## How Does Sliding-Window Stacking Work? (The Simple Version)

Shooting a night-sky timelapse usually forces an annoying trade-off:
- **Using single photos as-is** leaves you with grainy, noisy frames — and any passing airplane or satellite leaves an ugly streak.
- **Traditional astro stacking** merges *all* 300 photos into **1** clean still image — great for a single wallpaper, useless for a moving timelapse video.

**Sliding-window stacking** gives you the best of both worlds. Instead of squashing all 300 photos into 1 image, it slides a small "window" across your sequence and blends just a few neighboring photos for **each** output frame:

```text
Your raw photos:   [ 1 ]  [ 2 ]  [ 3 ]  [ 4 ]  [ 5 ]  [ 6 ]  ...

Output frame 1  <-  stack [ 1, 2, 3 ]
Output frame 2  <-     stack [ 2, 3, 4 ]
Output frame 3  <-        stack [ 3, 4, 5 ]
Output frame 4  <-           stack [ 4, 5, 6 ]
```

- **Why the stars stay sharp:** Between frames `1`, `2`, and `3`, the Earth rotates slightly, so the stars shift. For every window, Astro Timelapse Stacker aligns the stars from neighboring frames onto the middle frame before blending — while keeping the landscape/horizon frozen in place.
- **Why noise & airplanes disappear:** Random sensor grain and fast-moving airplane or satellite streaks only show up in a single frame of the window, so blending the window cancels them out automatically.
- **What `Window Size (N)` and `Stride` mean:**
  - **`Window Size (N)`** = how many neighboring photos are stacked for each output frame (e.g., `N = 3` or `5`; higher = cleaner sky).
  - **`Stride (S)`** = how many frames the window jumps forward each step:
    - `stride = 1` *(Sliding)*: `[1,2,3]`, `[2,3,4]`, `[3,4,5]` — keeps your timelapse smooth and nearly full length.
    - `stride = N` *(Blocks)*: `[1,2,3]`, `[4,5,6]`, `[7,8,9]` — groups frames into non-overlapping blocks for a shorter, faster timelapse.
- **Why it stays fast and light on RAM:** Notice photo `3` is reused across three different windows above. Instead of decoding that huge RAW file three times, the built-in **ring buffer** decodes it once, holds only the small active window in memory, and frees old frames as soon as the window moves past them.

## Key Features

- **Sliding-Window & Block Stacking**: Configurable window size (`N >= 2`) and stride (`S >= 1`), with `FullWindowsOnly` or `KeepFrameCount` edge handling.
- **Ring-Buffer Streaming Engine**: Each frame is decoded, calibrated, demosaiced, and star-detected **exactly once**, keeping peak RAM tightly bounded even on 500+ frame 24–60 MP RAW sequences.
- **RAW + Standard Image Support**: Reads CR2, CR3, ARW, NEF, DNG, RAF, ORF, RW2, and 16-bit TIFF/PNG/JPEG (auto-deduplicating RAW+JPEG pairs); outputs 16-bit TIFF, 16-bit PNG, or 8-bit JPEG with selectable `sRGB`, `Rec.709`, or `Linear` transfer curve.
- **Pre-Demosaic Calibration**: Streaming Master Dark, channel-normalized Master Flat, and star-preserving Hot/Cold Pixel removal directly on Bayer CFA sensor data before Malvar-He-Cutler demosaicing.
- **Star Alignment + Wide-Angle Local Distortion Compensation**:
  - Masked sub-pixel star detection (grid-bucketed across center & corners)
  - Geometric triangle-hash + proximity RANSAC projective Homography (`3×3`)
  - Regularized 2D local displacement mesh (`16×12`) to correct corner star curvature on 14mm–24mm wide-angle lenses
- **Freeze Ground + Anti-Ghosting Horizon Warp**: Warps the Sky Mask alongside each neighbor frame so foreground mountain/tree pixels are never pulled into the sky stack (`WindowStack`, `ReferenceOnly`, or `AllSky` modes + configurable Gaussian feathering).
- **Airplane / Satellite Trail Removal**: Robust MAD-based **Kappa-Sigma Clipping** (plus optional $N=2$ bright-streak guard & per-window sky brightness normalization for twilight/moonrise transitions).
- **Direct FFmpeg Video Export**: Streams 16-bit `rgb48le` frames directly to `ffmpeg` stdin with proper BT.709 color tags for H.264 MP4, 10-bit HEVC MP4, or Apple ProRes 422 HQ `.mov` without intermediate temp files.
- **Bonus Meteor Trails (Photoshop Layered TIFF)**: Automatically scans every frame for bright linear trails and exports **only frames containing trails** into a single Photoshop-compatible 16-bit RGBA Layered TIFF (`Tag 37724` / `Lr16` — compatible with Photoshop, Affinity Photo, GIMP, and Krita) with transparent backgrounds, visible-by-default layers, non-destructive `[Meteor]` / `[Plane?]` / `[Sat?]` layer labels, optional **Align to Reference (Radiant)** star-warping, and a **Meteor-Only** scan mode.
- **TOML Presets & Multi-Folder Batch Queue**: Save/load `.toml` stacking presets in both CLI and GUI, use built-in presets, and queue multiple sequence folders with shared calibration-master caching.
- **Lightweight Native Desktop GUI (`egui`)**:
  - **Dark / Light / System themes** (top-right switch, remembered between runs) with Phosphor icons throughout; the preview canvas stays dark in both
  - **Menu bar** (File / View / Help) with a preset picker that flags unsaved changes as *modified*
  - **Icon-card accordion** sidebar: one section open at a time, each closed card shows a one-line summary and a status dot (amber when something needs attention, such as an unpainted sky mask)
  - **Contextual mask toolbar** floating over the preview while the Freeze Ground card is open (Pan / Paint / Erase / Horizon, brush size, Undo); `B` / `E` / `H` open it from anywhere
  - **Frame scrubber** in the bottom bar showing the current stacking window and excluded frames, with progress and Cancel while a batch runs
  - **Toast notifications**: info fades after a few seconds, warnings, errors and run results stay until dismissed and offer *Open folder* / *New session*
  - **Recent folders** on the start screen and in *File ▸ Open Recent*, with frame counts and missing-folder detection
  - **Keyboard shortcuts window** (`?` or the keyboard icon)
  - Frames list with per-frame include/exclude, filter, live window highlight and reference badge; drag-and-drop folders; Original / Split / Stacked preview with a draggable divider and true 1:1 zoom

<p align="center">
  <img src="docs/screenshots/gui-empty.png" alt="Start screen with recent folders" width="32%">
  <img src="docs/screenshots/gui-dark.png" alt="Dark theme with the Freeze Ground card and mask toolbar" width="32%">
  <img src="docs/screenshots/gui-light.png" alt="Light theme" width="32%">
</p>

## Workspace Layout

- `crates/tlstack-core` — Pure Rust astro-stacking & streaming pipeline library
- `crates/tlstack-cli` — Command-line tool (`tlstack`) for batch/scripted runs, TOML presets & synthetic demo generation
- `crates/tlstack-gui` — Lightweight native desktop GUI (`tlstack-gui`)

## Prerequisites

- **Rust** toolchain (`1.80+` recommended)
- **FFmpeg** on `PATH` (optional — only required for direct `--video` / GUI video export)

## Quick Start

### Build Release Binaries

```bash
cargo build --release
```

Produces:
- `target/release/tlstack` (`.exe` on Windows) — CLI
- `target/release/tlstack-gui` (`.exe` on Windows) — Native Desktop GUI

### Run Automated Verification Tests

```bash
cargo test --release --workspace
```

### CLI Usage Examples

Generate a synthetic night-sky timelapse (rotating stars, wide-angle distortion, mountain ridge, noise, hot pixels, and a satellite trail):

```bash
tlstack gen-demo --output ./demo_in --frames 9
```

Stack 5 consecutive frames with a sliding window (`stride=1`), Kappa-Sigma trail rejection, Freeze Ground mask, and direct H.264 MP4 video export:

```bash
tlstack stack \
  --input ./demo_in \
  --output ./demo_out \
  --window 5 \
  --stride 1 \
  --mode sigma \
  --ground window \
  --mask ./demo_in/sky_mask.png \
  --feather 12 \
  --format tiff16 \
  --gamma srgb \
  --video ./demo_out/timelapse.mp4 \
  --fps 24
```

Save and reuse a TOML preset (any CLI flag overrides the preset):

```bash
tlstack stack --input ./demo_in --output ./demo_out --window 5 --save-preset ./milkyway.toml
tlstack stack --input ./night2 --output ./night2_out --preset ./milkyway.toml --window 3
```

Bonus Meteor Trails scan (no stacked frames written, star-aligned to a single reference sky frame):

```bash
tlstack stack \
  --input ./perseids_raw \
  --output ./perseids_out \
  --horizon 0.8 \
  --meteor-only \
  --meteor-align reference
```

### GUI Keyboard Shortcuts

Press `?` in the app for the full list. Single-letter keys are ignored while a text field has focus.

| Shortcut | Action |
| --- | --- |
| `←` / `→` | Previous / Next frame |
| `Space` | Run Window Preview / cycle Original → Split → Stacked |
| `V` | Cycle Original → Split → Stacked |
| `F` / `1` | Fit to viewport / 1:1 pixels — or double-click in Pan mode |
| `L` / `S` / `M` | Frames panel / alignment stars / sky mask overlay |
| `P` / `B` / `E` / `H` | Pan / Paint Sky / Erase Ground / Horizon Line (B, E, H open the mask tools) |
| `[` / `]` | Decrease / Increase brush size |
| `Ctrl+Z` | Undo last Sky Mask edit |
| `Ctrl+N` / `Ctrl+O` / `Ctrl+S` | New session / Open input folder / Save preset |
| `?` / `Esc` | Show / close the shortcuts window |
| Middle / Right-drag | Pan viewport with any tool active |

## Support

If you find **Astro Timelapse Stacker** useful for your night-sky timelapses and want to support ongoing development, consider buying me a coffee!

[![Buy Me A Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-ffdd00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/batuhanozmen)

https://buymeacoffee.com/batuhanozmen

## License

Licensed under the [MIT License](LICENSE).
