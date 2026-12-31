# Astro Timelapse Stacker

Lightweight, multi-threaded **night-sky timelapse sliding-window astro stacker** written in pure Rust (`tlstack-core`, `tlstack` CLI, and `tlstack-gui` native desktop app).

Designed to combine **Sequator-class astronomical stacking** (sub-pixel star alignment, wide-angle local lens distortion mesh, freeze-ground horizon masking, kappa-sigma satellite/airplane trail rejection, and pre-demosaic Dark/Flat/Hot-Pixel calibration) with **LRTimelapse-style Holy Grail / deflicker**, non-destructive tone & layered mask adjustments, **tiled `wgpu` GPU acceleration**, and a **bounded-RAM Ring-Buffer sliding-window pipeline** so every input RAW/TIFF frame is decoded only once.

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
  - **`Window Size (N)`** = how many neighboring photos are stacked for each output frame (e.g., `N = 3` or `5`; higher = cleaner sky). `N = 1` turns stacking off: every photo becomes one output frame, with all other settings still applied but no noise reduction.
  - **`Stride (S)`** = how many frames the window jumps forward each step:
    - `stride = 1` *(Sliding)*: `[1,2,3]`, `[2,3,4]`, `[3,4,5]` — keeps your timelapse smooth and nearly full length.
    - `stride = N` *(Blocks)*: `[1,2,3]`, `[4,5,6]`, `[7,8,9]` — groups frames into non-overlapping blocks for a shorter, faster timelapse.
- **Why it stays fast and light on RAM:** Notice photo `3` is reused across three different windows above. Instead of decoding that huge RAW file three times, the built-in **ring buffer** decodes it once, holds only the small active window in memory, and frees old frames as soon as the window moves past them.

## Key Features

### Core Stacking, Calibration & Alignment
- **Sliding-Window & Block Stacking**: Configurable window size (`N >= 1`) and stride (`S >= 1`), with `FullWindowsOnly` or `KeepFrameCount` edge handling.
- **Ring-Buffer Streaming Engine**: Each frame is decoded, calibrated, demosaiced, and star-detected **exactly once**, keeping peak RAM tightly bounded even on 500+ frame 24–60 MP RAW sequences.
- **RAW + Standard Image Support**: Reads camera RAW (CR2, CR3, NEF, NRW, ARW, SRF, SR2, DNG, RAF, ORF, RW2, PEF, SRW, 3FR, IIQ, RWL), FITS (`.fits`, `.fit`, `.fts`; mono, Bayer, RGB), TIFF, PNG and JPEG (auto-deduplicating RAW+JPEG pairs); outputs 16-bit TIFF, 16-bit PNG, or 8-bit JPEG with selectable `sRGB`, `Rec.709`, or `Linear` transfer curve, or linear 32-bit float FITS with a WCS header when plate solving is on.
- **Pre-Demosaic Calibration**: Streaming Master Dark, channel-normalized Master Flat, and star-preserving Hot/Cold Pixel removal directly on Bayer CFA sensor data before Malvar-He-Cutler demosaicing.
- **EXIF & Sensor Optics Resolver**: Reads camera/lens exposure metadata from RAW and TIFF/JPEG (`tlstack info` reports plate scale, FOV, and per-frame relative EV from the bundled camera sensor table, with manual overrides).
- **Starless / Daytime Passthrough**: Automatically detects twilight, daytime, or cloudy frames below the star threshold and routes them through configurable `reference` or unaligned `blend` passthrough instead of failing.
- **Star Alignment + Wide-Angle Local Distortion Compensation**: Masked sub-pixel star detection, triangle-hash + proximity RANSAC projective Homography (`3×3`), and a regularized `16×12` 2D local displacement mesh for 14–24 mm wide-angle lenses.
- **Freeze Ground + Anti-Ghosting Horizon Warp**: Warps the Sky Mask alongside each neighbor frame so foreground mountain/tree pixels are never pulled into the sky stack (`WindowStack`, `ReferenceOnly`, or `AllSky` modes + proportional Gaussian feathering).
- **Plate Solving (optional star catalog)**: Blind and hinted plate solving of every stacked window against a Gaia/Hipparcos star catalog (`tlstack solve`, `tlstack stack --plate-solve`): centre RA/Dec, roll, field of view, refined focal length, radial distortion `k1` and principal point, with a focal-length sweep for lenses that report none. Made for wide fields; pictures narrower than about 8° are not expected to solve. The catalog (about 13 MB) is downloaded separately under its own CC BY-NC 3.0 IGO data licence; nothing is downloaded unless you ask.
- **Find Sky (GUI)**: One click finds the sky mask of a tripod sequence from up to 12 frames: stars and clouds move, the ground stays still. No AI model and no download. Correct the result with the brush; sky seen through branches counts as ground.
- **Single Image Stack (GUI)**: Switch the `Output` card to *Single image* to combine every included frame into one low-noise still, with the same calibration, sky mask, astro, develop and watermark settings. The frame open in the preview is the reference. Free RAM is checked first (about 6 bytes per pixel and frame: 150 frames of 24 MP need 22 GB). When it is short, the app asks whether to process in parts through a temporary file in the output folder: the same result with about 2-3 GB of RAM for 24 MP frames. An existing file is never overwritten.
- **Airplane / Satellite Trail Removal**: Robust MAD-based **Kappa-Sigma Clipping** (plus optional $N=2$ bright-streak guard & per-window sky brightness normalization for twilight/moonrise transitions). With normalization on, each timelapse frame gets the mean sky brightness of its window, so the flicker of single photos is not carried over.
- **Keep Meteors**: Adds each meteor back to the clean stack, so it appears once and in full brightness instead of in several frames, while satellites and aircraft stay removed (`--keep-meteors`; kappa-sigma or median with 3 or more frames per stack).

### Astro Processing, Develop, Holy Grail & Masks
- **Astro Settings**: Independent ON/OFF toggles for ramp-preserving **Anti-Flicker**, **Star Masking & Saturation**, **Star Shape Correction** (learns from the sequence itself how the lens smears stars towards the corners and puts that light back into them; no AI, no catalog), halo-preserving **Star Reduction**, **Star Color Calibration** (catalog-free, or photometric against Gaia star colours), and star-protected **Chroma Denoise**.
- **RC Astro (optional)**: Runs your own licensed **BlurXTerminator** and **NoiseXTerminator** on every stacked frame. Off by default; see [RC Astro](#rc-astro-optional).
- **Standalone Develop & Tone Curves**: Global adjustments (`Temp`, `Tint`, `Stretch` with one-click Auto for night skies, `Exposure`, `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks`, `Texture`, `Clarity`, `Dehaze`, `Deblur`, `Vibrance`, `Saturation`) plus RGB/channel Tone Curves (monotone cubic Hermite spline + 16-bit LUT).
- **Crop**: One crop per sequence, set on the preview with free or locked aspect ratio (`C`, or `--crop 16:9`), applied last to frames, single images, video, FITS (including the sky coordinates) and meteor layers, and saved in the sidecar. Stacking and adjustments still use the whole frame.
- **Holy Grail Keyframes & Sidecars**: Automatic EXIF exposure-step compensation (`ISO` / shutter / aperture jumps) + cubic keyframe interpolation, persisted in non-destructive `sequence.tlstack.xml` sidecars alongside **read-only** Lightroom/ACR `.xmp` import (`--import-xmp`, never modifies source files).
- **Streamlined Layered Masks**: Non-destructive local adjustments (`Exposure`, `Contrast`, `WB / Tint`, `Saturation`, `Opacity`, proportional `Feather`, `Invert`) across 4 mask types — `Radial Gradient` (interactive canvas handles), `Brush Mask` (with eraser and undo/redo), `Auto Sky`, and `Foreground` — saved in `.tlstack.xml`.

### GPU Acceleration, Video, Watermarks & Meteor Trails
- **Tiled `wgpu` GPU Acceleration**: Headless `wgpu` compute shaders for `Warp + Stack` and fused `Develop + Masks` (`--compute auto|gpu|cpu`, enabled by default via the `gpu` feature; `--no-default-features` on `tlstack-core` preserves a pure-CPU build). Interactive proxies stay on CPU for instant slider response while full-resolution Refresh & Batch Export use the GPU, with automatic CPU fallback and a visible warning toast if no compatible GPU is available.
- **Non-Destructive Orientation & Watermarks**: Output `Rotate 90° CW/CCW` and `Flip H/V` (never mutates source files), plus straight-alpha output-space Watermarking (`.png`/`.jpg`/`.webp`, 9 anchors, scale/offset/opacity, and saved user-config presets).
- **Direct FFmpeg Video Export**: Streams 16-bit `rgb48le` frames directly to `ffmpeg` stdin with proper BT.709 color tags for H.264 MP4, 10-bit HEVC MP4, or Apple ProRes 422 HQ `.mov`, with configurable `--video-resolution`, `--video-aspect`, `--video-fit` (`crop`/`fit`), and `--video-quality` (`balanced`/`high`/`archival`).
- **Bonus Meteor Trails (Photoshop Layered TIFF)**: Automatically scans every frame for bright linear trails and exports **only frames containing trails** into a single Photoshop-compatible 16-bit RGBA Layered TIFF (`Tag 37724` / `Lr16` — compatible with Photoshop, Affinity Photo, GIMP, and Krita) with transparent backgrounds, visible-by-default layers, non-destructive `[Meteor]` / `[Plane?]` / `[Sat?]` layer labels, optional **Align to Reference (Radiant)** star-warping, and a **Meteor-Only** scan mode.
- **TOML Presets & Multi-Folder Batch Queue**: Save/load `.toml` stacking presets in both CLI and GUI, use built-in presets, and queue multiple sequence folders with shared calibration-master caching.

### Lightweight Native Desktop GUI (`egui`)
- **Dark / Light / System themes** (top-right switch, remembered between runs) with Phosphor icons throughout; the preview canvas stays dark in both themes.
- **Menu bar** (`File` / `View` / `Settings` / `Help`) with a preset picker that flags unsaved changes as *modified*, plus a **Program Settings** modal (`Star catalog`, `Video export (FFmpeg)`, `Compute Backend`, `Eco`/`Balanced`/`Max` CPU profiles and thread cap, Proxy resolution and `StageCache` budget, mask overlay, and `RC Astro`).
- **8-card icon accordion** sidebar (`Sequence & Calibration`, `Sliding Window`, `Star Alignment & Stacking`, `Astro Settings`, `Freeze Ground & Sky Mask`, `Photo Adjustments & Masks`, `Output`, `Batch Queue`) with one-line summaries and status dots.
- **Viewport toolbar** (`Original / Split / Stacked`, `Auto Res` toggle: automatic redraw at the resolution the zoom needs / full-res `Refresh`, View EV, and a *Tools* pop-up with `90° CCW / 90° CW / Flip H / Flip V`) and a **contextual mask toolbar** floating over the preview when editing the Sky Mask (`B` / `E` / `H` open it from anywhere).
- **Bottom frame scrubber** showing the active stacking window, keyframe markers, and excluded frames, with progress and Cancel while a batch runs.
- **Toast notifications**, **recent folders** on the start screen and in *File ▸ Open Recent*, **Frames panel** with include/exclude & filter, drag-and-drop folders, and a **Keyboard shortcuts window** (`?`).

<p align="center">
  <img src="docs/screenshots/gui-empty.png" alt="Start screen with recent folders" width="32%">
  <img src="docs/screenshots/gui-dark.png" alt="Dark theme with the Freeze Ground card and mask toolbar" width="32%">
  <img src="docs/screenshots/gui-light.png" alt="Light theme" width="32%">
</p>

## Workspace Layout

- [crates/tlstack-core](crates/tlstack-core) — Pure Rust astro-stacking, develop/mask, and `wgpu` compute pipeline library
- [crates/tlstack-cli](crates/tlstack-cli) — Command-line tool (`tlstack`) for batch/scripted runs, metadata inspection, TOML presets, and synthetic demo generation
- [crates/tlstack-gui](crates/tlstack-gui) — Lightweight native desktop GUI (`tlstack-gui`)

## Download (Windows)

Ready-made programs for 64-bit Windows are on the [latest release page](https://github.com/Batu-98/astro-timelapse-stacker/releases/latest). Download `astro-timelapse-stacker-v…-windows-x64.zip`, unpack it, and start `tlstack-gui.exe` for the desktop app or run `tlstack.exe` in a terminal. No Rust toolchain is needed. `SHA256SUMS.txt` on the same page holds the checksum of the zip.

This README describes the current source code. Features listed under *Unreleased* in the [changelog](CHANGELOG.md) are not in the latest release yet; [build from source](#build-release-binaries) to use them. On Linux and macOS, build from source as well.

## Prerequisites

- **Rust** toolchain (only to build from source; Edition 2021, CI pins `1.100.1`)
- **FFmpeg** (optional — only required for direct `--video` / GUI video export). On Windows the GUI installs it under **Settings ▸ Video export (FFmpeg)**, and the CLI uses that copy too. Otherwise it is found next to the program or on `PATH`, or you choose it in Settings or with `--ffmpeg <PATH>`
- **Vulkan / DX12 / Metal GPU** (optional — falls back to CPU automatically when no compatible hardware adapter is found)

## Quick Start

### Build Release Binaries

```bash
cargo build --release --workspace --locked
```

Produces:
- `target/release/tlstack` (`.exe` on Windows) — CLI
- `target/release/tlstack-gui` (`.exe` on Windows) — Native Desktop GUI

To build the core library without GPU dependencies:

```bash
cargo build --release -p tlstack-core --no-default-features --locked
```

### Run Automated Verification Tests

```bash
cargo test --release --workspace --locked
```

### CLI Usage Examples

Generate a synthetic night-sky timelapse (rotating stars, wide-angle distortion, mountain ridge, noise, hot pixels, and a satellite trail):

```bash
tlstack gen-demo --output ./demo_in --frames 9
```

Inspect camera, lens, optics (plate scale & FOV), and exposure metadata across a sequence:

```bash
tlstack info --input ./demo_in
```

Stack 5 consecutive frames with a sliding window (`stride=1`), Kappa-Sigma trail rejection, Freeze Ground mask, auto GPU compute, and direct 4K 16:9 H.264 MP4 video export:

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
  --compute auto \
  --video ./demo_out/timelapse.mp4 \
  --video-resolution 4k \
  --video-aspect 16:9 \
  --video-quality high \
  --fps 24
```

Run with Holy Grail EXIF compensation, read-only Lightroom `.xmp` import, clarity, star shape correction, anti-flicker, and an output watermark:

```bash
tlstack stack \
  --input ./raw_night \
  --output ./night_out \
  --window 5 \
  --horizon 0.68 \
  --anti-flicker \
  --star-shape 1.0 \
  --holy-grail \
  --import-xmp \
  --dev-clarity 20 \
  --watermark ./logo.png \
  --watermark-scale 10 \
  --watermark-opacity 0.75
```

Open up a faint night sky, thin out the veil of haze and light pollution, and crop every output to 16:9:

```bash
tlstack stack \
  --input ./demo_in \
  --output ./demo_out \
  --window 5 \
  --mask ./demo_in/sky_mask.png \
  --anti-flicker \
  --dev-stretch 40 \
  --dev-dehaze 30 \
  --crop 16:9
```

- `--dev-stretch` is made for night sequences, not for sunset or sunrise. It makes small brightness jumps easier to see, so use it together with `--anti-flicker`.
- `--dev-sky-black` also needs `--dev-sky-level`, or a sidecar saved in the GUI after **Stretch ▸ Auto**, which measures the sky for you.
- `--crop` also takes `X,Y,W,H` in pixels of the rotated / flipped frame, or `none` to ignore the crop of the sidecar.

Save and reuse a TOML preset (any CLI flag overrides the preset):

```bash
tlstack stack --input ./demo_in --output ./demo_out --window 5 --save-preset ./milkyway.toml
tlstack stack --input ./night2 --output ./night2_out --preset ./milkyway.toml --window 3
```

Clean stacks that keep every meteor once:

```bash
tlstack stack --input ./perseids_raw --output ./perseids_out --window 5 --mode sigma --keep-meteors --video perseids.mp4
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

### Star Catalog and Plate Solving

Plate solving needs the star catalog, which is not bundled. It is derived from ESA Gaia DR4 and the Hipparcos new reduction and licensed separately under **CC BY-NC 3.0 IGO** (credit: ESA, Gaia DPAC; commercial use needs permission from ESA). The program shows the licence and asks before downloading; it never downloads on its own. When no catalog is found, the GUI offers the download once at the start.

Install it from the GUI (**Settings ▸ Star catalog ▸ Download**) or the CLI:

```bash
tlstack catalog download            # shows the data licence, asks, installs into the user data folder
tlstack catalog status              # installed version and folder (exit 0), not installed (1), damaged (2)
tlstack catalog verify              # full SHA-256 check of every file
```

The catalog is looked up in this order: `--catalog <dir>` (only that folder), `$TLSTACK_STAR_CATALOG`, a `catalog` folder next to the program, then the user data folder (`%LOCALAPPDATA%\AstroTimelapseStacker\catalog` on Windows, `$XDG_DATA_HOME` or `~/.local/share/AstroTimelapseStacker/catalog` elsewhere). To install by hand, put the release's `manifest.json`, `LICENSE-DATA.txt` and `.npy` files in one of those folders.

Solve one frame, or the middle frame of a folder (`--json` prints the full result):

```bash
tlstack solve --input ./raw_night
tlstack solve --input ./raw_night/IMG_0001.CR2 --focal-length 35   # lenses without EXIF focal length
```

Solve every stacked window during a run; one line per window is printed and `plate_solve.json` is written to the output folder:

```bash
tlstack stack --input ./raw_night --output ./night_out --window 5 --plate-solve
```

Give the stars their Gaia colours, with a sun-like (G2V) star as white. Windows that cannot be solved use the catalog-free estimate; the run summary counts them:

```bash
tlstack stack --input ./raw_night --output ./night_out --window 5 --star-color photometric
```

In the GUI this is **Astro Settings ▸ Star colour calibration ▸ Gaia catalog**. Only star light changes; sky and ground stay as they are. The expected colours are black-body colours, not the spectral response of your camera, so this corrects the overall cast and does not calibrate each star.

### RC Astro (optional)

If you own RC Astro's [BlurXTerminator or NoiseXTerminator](https://www.rc-astro.com/), they can run on every stacked frame. Install RC Astro's command line tool, activate your licence there, then switch on **Settings ▸ RC Astro** and choose the tools in **Astro Settings**. On the command line:

```bash
tlstack stack --input ./raw_night --output ./night_out --window 5 --mask sky.png --bxt 0.25 --nxt 0.6
```

- BlurXTerminator makes stars small and round and changes only the sky, so use a sky mask. Without one it also sharpens the ground and can draw a bright line along the ridge. It can turn some noise into very faint points, mostly in the Milky Way.
- NoiseXTerminator cleans the whole frame.
- Both together took about 25 s per 24 MP frame on an RTX 4070, so 500 frames need about 3.5 hours.

RC Astro is a separate commercial product. Nothing of it is included or downloaded here, and this project is not affiliated with RC Astro.

### GUI Keyboard Shortcuts

Press `?` in the app for the full list. Single-letter keys are ignored while a text field has focus.

| Shortcut | Action |
| --- | --- |
| `←` / `→` | Previous / Next frame |
| `Space` | Run Window Preview / cycle Original → Split → Stacked |
| `V` | Cycle Original → Split → Stacked |
| `F` / `1` | Fit to viewport / 1:1 pixels at full resolution — or double-click in Pan mode |
| `L` / `S` / `M` | Frames panel / alignment stars / sky mask overlay |
| `C` | Open the crop tool / keep the crop |
| `Enter` / `Esc` | Keep / undo the crop while the crop tool is open |
| `P` / `B` / `E` / `H` | Pan / Paint Sky / Erase Ground / Horizon Line (`B`, `E`, `H` open the mask tools) |
| `[` / `]` | Decrease / Increase brush size (sky mask or active mask layer) |
| `Ctrl+Z` | Undo mask edit (the mask layers while the Photo Adjustments & Masks card is open, else the sky mask) |
| `Ctrl+Y` / `Ctrl+Shift+Z` | Redo mask layer edit |
| `Ctrl+N` / `Ctrl+O` / `Ctrl+S` | New session / Open input folder / Save preset as… |
| `?` | Show / close the shortcuts window |
| `Esc` | Close the open window or dialog with the safe answer, one at a time |
| Middle / Right-drag | Pan viewport with any tool active |
| `Shift`+click / Right-click (Frames panel) | Include or exclude a range (on the checkboxes) / exclude before or after, include only this frame |
| Double-click a slider | Reset an adjustment or mask slider |

## Known Issues

- **Windows, more than one screen:** a window that was closed while maximized can open on another screen the next time. The window library (`eframe` 0.31) saves the size of the maximized window as its normal size and then moves the window to a screen by that size. Workaround: drag the window back to the screen you want, or leave the maximized state before you close the program.

## Documentation

- [Documentation Index](docs/README.md) — Overview of project documentation
- [ROADMAP_PLAN.md](ROADMAP_PLAN.md) — Architecture, shipped phases (`v0.3.0`–`v0.7.0`), open questions, and engineering rules
- [docs/hardening-plan.md](docs/hardening-plan.md) — Pre-Phase 6 verification, CI, and licence hygiene tracker
- [docs/manual-test-checklist.md](docs/manual-test-checklist.md) — End-of-phase manual GUI & export QA checklist
- [docs/star-correction-findings.md](docs/star-correction-findings.md) — How star shape correction was tested on real nights, with measurements
- [CHANGELOG.md](CHANGELOG.md) — Release history (`v0.1.0` – `v0.7.1`)
- [CONTRIBUTING.md](CONTRIBUTING.md) — Language policy, CI checks, and PR guidelines
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — Third-party crate licences and data notices

## Support

If you find **Astro Timelapse Stacker** useful for your night-sky timelapses and want to support ongoing development, consider buying me a coffee!

[![Buy Me A Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-ffdd00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/batuhanozmen)

https://buymeacoffee.com/batuhanozmen

## License

Licensed under the [MIT License](LICENSE).
