# Changelog

All notable changes to **Astro Timelapse Stacker** are documented in this file.

## [Unreleased]

### Fixed
- **The desktop app can be built on Linux.** The support for its window systems, X11 and Wayland, was left out of the build.

## [0.8.0] — 2026-12-31

### Added
- **Crop** in *Photo Adjustments & Masks* (`C`): choose the part of the picture to keep on the preview, freely or with a locked aspect ratio. It applies to the image sequence, single images, FITS, the video and the meteor layers, and is saved in the sidecar. Stacking and adjustments still use the whole frame, so moving the crop does not change the colours. CLI: `--crop 16:9`, `--crop X,Y,W,H` or `--crop none`.
- **Dehaze** in *Presence* (`--dev-dehaze 0..100`): removes the veil of haze and light pollution, so the Milky Way and clouds stand out. The haze is measured on each frame. The sky gets darker, and high values also bring out noise. It does not remove the glow at the horizon itself.
- **Stretch** in *Photo Adjustments & Masks* (`--dev-stretch`, `--dev-sky-black`, `--dev-sky-level`): opens the faint night sky and holds bright stars back, without changing colours. **Auto** measures the sky of the stack on screen once and sets both sliders; the values then stay the same for every frame, so they add no flicker. Set a sky mask first. Made for night sequences: sunset and sunrise are not supported yet.
- **Frames per stack can be 1:** every frame becomes one output frame without stacking, with all other settings still applied. Noise is not reduced.

- **Keep meteors** in *Star Alignment & Stacking* (`--keep-meteors`): *Mean* shows a meteor in several frames of the sequence, *Kappa-Sigma* and *Median* remove it. With this switch the clean stack gets each meteor back, once and in full brightness; satellites and aircraft stay removed. *Run Preview Window* shows it too. It needs *Kappa-Sigma* or *Median* and at least 3 frames per stack. A run takes about twice as long, because every frame is searched. A satellite or aircraft that is in one frame only can be taken for a meteor. Where only two frames are stacked, for example in the first and last frame with 3 frames per stack, a faint meteor can also show weakly in the frame next to it.

### Changed
- **The meteor scan looks at the sky only.** Without a sky mask it now finds one itself. This mask is used for the scan and does not change the stacking.

### Fixed
- **The command line no longer writes over the source photos.** With the same folder for input and output and a matching `--prefix`, TIFF, PNG, JPEG and FITS photos were replaced without a word. Such a run now stops before it writes anything, as in the app; dark and flat frames are protected too. Both programs also warn when the stacked frames go into the folder of the photos, because the next run would take them for photos.
- **One failing job no longer stops the rest of the queue.** In the batch queue, a job that fails (for example because of an unreadable frame or calibration file) is reported and skipped so the jobs after it still run. Cancelling still stops the queue.
- **Stalled star catalog and FFmpeg downloads now time out and can be cancelled.** Time limits now cover DNS lookup, sending the request, waiting for response headers and each read, instead of only connecting.
- **Cancelled or failed video exports no longer leave a short video under its final name.** Video is written to a temporary file next to the target and renamed only after FFmpeg exits cleanly.
- **The meteor scan finds the real meteors and far fewer false ones.** It took clouds, tree tops and lamps for meteors, cut trails short and missed faint ones. It now follows each trail to its ends and compares it with the two frames before and after. On 95 real photos the number of trails marked *Meteor* fell from 31 to 7, and all 5 known meteors are among them.
- **Image sequences and videos flicker less.** Each stack took over the sky brightness of its middle frame, so it repeated the flicker of that one frame. It now has the mean brightness of all its frames. On a real night sequence with 5 frames per stack, the sky flicker fell from 0.40% to 0.05%. Single images are unchanged.

## [0.7.1] — 2026-12-27

### Added
- **FFmpeg in Settings:** **Settings ▸ Video export (FFmpeg)** shows which FFmpeg is used, lets you choose another one and, on Windows, installs it with one click (FFmpeg 9.1, about 114 MB, from gyan.dev on GitHub, checked against a fixed checksum). Nothing is downloaded before you press the button. CLI: `--ffmpeg <PATH>`.

### Changed
- **A missing FFmpeg is noticed before the work starts.** A note appears under the *Video* switch. A run that also writes images or meteor layers goes on without the video and says so; a run that would write only a video does not start. In the queue only that job is left out. The command line stops at once.
- **Star shape correction is about 30% faster per output frame.** The pictures are the same to the last bit.

### Fixed
- The video export no longer opens an empty console window.
- **Star shape correction no longer starts over when one window cannot be aligned.** Faint corner stars lost part of their correction at once and got it back only over about 15 frames. Now the brightest stars of the stack are tried as well, and if they do not fit either, the history of the stars is kept for the next frame.

## [0.7.0] — 2026-12-25

### Added
- **RC Astro (optional):** BlurXTerminator and NoiseXTerminator can run on every stacked frame, right after stacking, for image sequence, video, single image, queue and *Run Preview Window*. The program calls the `rc-astro` command line tool that you installed and licensed yourself; nothing of RC Astro is included or downloaded. Off by default: switch it on in **Settings ▸ RC Astro**, then choose the tools in **Astro Settings**. BlurXTerminator changes the sky only when there is a sky mask, and skips starless frames. A missing licence stops a run before it starts, and a failure stops it with the name of the frame, so processed and unprocessed frames are never mixed.
- CLI: `--bxt [SHARPEN]`, `--nxt [DENOISE]`, `--nxt-color` and `--rc-astro <PATH>`. A preset alone does not start the tools.

### Changed
- **Auto Res:** the resolution of the preview follows the zoom, in steps up to 100%, a moment after you stop zooming or changing a setting, so a zoomed picture is sharp. While you drag a slider it uses the fast reduced preview. The bottom bar shows on the left how much of the full resolution you see. The *Auto* button is now called *Auto Res*; switched off, only *Refresh* loads the full resolution.
- The rotate and flip buttons are now in a pop-up under the *Tools* button (toolbox) of the viewport toolbar. The button is highlighted while the picture is turned.
- **Number of preview frames:** a field next to *Preview* sets how many frames the preview stacks. For a single image it starts with all included frames, up to 20, instead of the size of the timelapse window. Double-click it for the default. The output is not affected.
- The Settings window scrolls when it is taller than the screen, and its scroll bar is always visible.
- **Frames panel:** show all, active or excluded frames; `Shift`+click on a checkbox includes or excludes a range; a right-click on a frame has *Exclude before / after*, *Include only* and more. The filter also finds frame numbers (`#314`), a button jumps to the current frame, and keyframes have a mark. *Include all* and *Invert* now change only the frames that are shown.
- **Undo after *Reset all* and *Clear all*:** an *Undo* button brings the adjustments or keyframes back, until you change something.
- **Double-click a slider** in Photo Adjustments & Masks to set it back to its default.
- **Esc closes the open window or dialog**, one at a time and always with the safe answer (*Cancel*, *Keep my mask*, *Not now*). In a text field it only leaves the field.
- Easier to read and use: more contrast for small grey text, a warning icon instead of an amber dot on closed cards, a dark edge around the brush circle, a background behind *ORIGINAL* / *STACKED*, a red *Replace* button, and a hand cursor on clickable items.
- **Star catalog:** when no catalog is found, the program offers the download once at the start. In Settings the catalog is now the first section, and it is highlighted until it is installed. Nothing is downloaded before you accept the data licence.
- **Old previews say so:** when an astro setting needs a new preview (or *Auto* is off), a note with *Update preview* appears over the picture.
- **Star shape correction is a new tool.** The old one only squeezed the bright core of a star. The new one learns from your own sequence how the lens smears stars in each part of the frame, takes that smear out and puts its light back into the star as a round point. It uses no AI, no catalog and no plate solving. On four nights (24 mm f/1.4 on a Nikon Z6 II, three nights; 14 mm f/4 on a Nikon D5300) the light in the wings of clearly smeared stars fell from 0.44-0.61 to 0.08-0.30 of the star's light, with the same total light and colour, no more flicker than before and no change to the ground. Each star is followed through the sequence, so faint stars are corrected too and do not pulse.
  - It takes about 3 s more per 24 MP frame and up to a minute before the first frame, for learning (measured on a Core i5-14600K).
  - Trails that are the same over the whole frame, as from a tracking error or a long exposure, are **no longer** taken out. Where a region is a little worse than the sharpest one, its brighter stars can become round while faint ones keep their trail.
  - Without enough stars, or when no part of the frame is worse than the rest, the frames stay as they are and a message says why. With BlurXTerminator on, the tool is left out.
  - The *Elongation threshold* setting is gone. Old presets still load, and `--star-shape-threshold` is accepted without effect.
  - The preview has only one stack, so it corrects fewer faint stars than the export.

### Fixed
- **Sky mask brush:** a fast stroke is one line instead of separate dots, and painting on large photos no longer lags.
- **Bottom bar outside the screen:** after a start with a maximized window, leaving the maximized state gave a window as large as the screen, with the bottom bar behind the taskbar or off the screen. It now goes back to a normal size.
- The frames panel can be made narrower and wider again; its filter row used to hold it at the widest size.
- In a narrow window the viewport toolbar gets a second row and the bottom bar shortens its texts, so no buttons disappear.
- Captions can no longer be selected like text. Paths, messages and versions still can.
- Double-clicking the *View EV* slider resets it, as its tooltip says.
- The shortcuts window scrolls on a small screen, and long queue and layer names no longer push the buttons out.
- The line between *Original* and *Stacked* can be grabbed reliably, also with a fast drag.
- **Frames of other stars are no longer stacked.** Any four star pairs used to count as an alignment, so a frame with unrelated stars (gaps in clouds, or far apart in time) could be warped to the wrong place and stacked without a word. A frame now needs more matches than chance gives; otherwise it is skipped and counted. This also applies to the preview and the meteor layers.
- **A satellite or aircraft trail in the reference frame** no longer spoils the alignment of its window. The false stars along the trail could move the neighbour frames by up to 100 px.
- **Lightroom `.xmp` import** no longer takes the settings stored inside a profile (`crs:Look`) for the photo's own exposure, white balance and tone curve.
- **A slow ramp imported from `.xmp` files** is no longer lost. Keyframes were dropped when each step was small, so a ramp from 0 to +2 EV and back could end up flat. Now every frame gets the values of its own `.xmp`, within 0.01 EV.
- **A timelapse or queue run no longer replaces files without asking.** The program shows which frames, video and meteor file would be replaced, also when two queued jobs write the same files, and waits for *Replace* or *Cancel*. It refuses to write over the photos being stacked. The command line still replaces files, as before.
- **Stars at the horizon, with a sky mask:** star reduction and star saturation no longer change ground next to a star, and star reduction no longer pulls dark ground into the sky. Faint stars just above the ground are found again: ground without any sky counted as black and lowered the sky background beside it.
- **Command line options that contradict each other are refused** instead of one being ignored: `--meteor-only` with `--video`, `--mask` with `--horizon`, `--sidecar` with `--no-sidecar`, and timelapse options such as `--window` or `--video` with a single image preset. `--meteor-only` also leaves out a video that the preset asks for.
- **`--flip-h` and `--flip-v` always switch the flip on.** With a preset that already flips, they switched it off. `--exposure -1.5` is accepted without the equals sign.
- **A lost graphics card no longer stops the work.** After a driver crash, stacking, adjustments and masks go on with the CPU, as single images already did, and a message says so. A card or driver that cannot run the program's shaders is left out in the same way.
- **The preview follows two more settings.** A new *Ground handling* mode redraws it, and a new *Input gamma*, also from a preset or Reset, reads the frame again; both left the old picture on screen.
- **`Ctrl+Z` and `Ctrl+Y` always belong to the mask layers while the Photo Adjustments & Masks card is open.** With a sky or foreground layer selected, undo changed the sky mask instead and redo did nothing.
- **A preview that ends after you went to another frame** no longer replaces that frame on screen. Back on its own frame it is shown as usual.
- ***Find sky* finds large black ground.** A black silhouette without detail that filled about 40 % of the picture or more was taken for sky, and the whole picture became sky.
- **Meteor layers: trails close to each other are no longer lost.** Two parallel trails, such as two aircraft lights 15-40 px apart, could be taken for one line that is too wide, and both were left out without a word. A faint trail beside a much brighter one could be lost too.
- **A full disk is reported for every picture.** When the disk filled up at the very end of a TIFF, PNG or JPEG frame or a saved sky mask, the incomplete file counted as finished. Now the run stops with an error.
- **Missing dark or flat frames are no longer ignored.** `--darks` or `--flats` with an empty or wrong folder now stops with an error instead of giving an uncalibrated result. The program says at the start when the dark or flat folder of the last run is gone or empty.

### Notes
- With RC Astro and star shape correction off, image output is bit-identical to v0.6.0, except in windows where the two alignment fixes above apply, and with a sky mask, where the stars found near the ground can shift the alignment by a fraction of a pixel.

## [0.6.0] — 2026-12-23

### Added
- **Plate solving** against an optional star catalog derived from ESA Gaia DR4 and the Hipparcos new reduction: blind solving with four-star patterns (method of astrometry.net and tetra3, written for this project), a focal-length sweep for lenses without EXIF focal length, hinted solving from the previous window, and a refit of focal length, radial distortion `k1` and the principal point. On three real timelapses (Nikon D5300 24 mm, two Nikon Z6 II 24 mm) every 5-frame window solved with a median catalog-match P95 of 0.6-1.2 px, as did a Canon 6D 35 mm window (1.3 px, also without a focal length) and two Z6 II 50 mm frames (1.0 px); the median blind solve took 28 ms, and none of 1,000 random star fields was accepted. Untracked 60-90 s frames at 50 mm (35-55 px trails) do not always solve.
- CLI: `tlstack catalog status|verify|download`, `tlstack solve` (text or `--json`), and `tlstack stack --plate-solve [--catalog] [--focal-length] [--pixel-pitch]`, which prints one line per window and writes `plate_solve.json`.
- GUI: **Settings ▸ Star catalog** shows whether the catalog is installed (checked in the background), lets you pick its folder, and downloads it after a one-time data-licence dialog, with progress and Cancel.
- In-app catalog download over HTTPS with pinned SHA-256 hashes; an interrupted or failed download leaves the previous install untouched. Nothing is downloaded unless you start it.
- GUI: **Single image** mode in the Output card stacks all included frames into one still (TIFF 16, PNG 16 or JPEG). The open frame is the reference; frames that cannot be aligned are left out and counted. On Nikon Z6 II frames (24 MP) 150 frames took 107 s and 22 GB of RAM, with 0 frames skipped. Up to 2,048 frames are combined on the GPU, more on the CPU, with the same result. Frames far from the reference are aligned with the help of their neighbours. When the sky turns enough, the distortion of the lens is found from the stars of the sequence itself (9 or more frames, *Wide-angle lens mesh correction* on), so corner stars stay sharp in long runs too, checked with 648 frames at 24 mm; this reads 8 frames beforehand, about 5 s for 24 MP.
- GUI: **Find sky** in the Freeze Ground & Sky Mask card finds the sky mask from up to 12 frames of the sequence, without an AI model or a download: the ground stays still while stars and clouds move. It takes a few seconds; the brush corrects the result, a painted mask is replaced only after a question, and a warning says when the mask needs a check (one or two frames, camera moved, frames that disagree).
- Single images that do not fit in RAM can be **processed in parts** through a temporary file in the output folder, with the same result: 330 frames of 24 MP took 329 s with a peak of 3.0 GB of RAM instead of the estimated 46 GB, and all 648 frames of that sequence took 756 s and 91 GB of temporary disk space. The app asks before it does this and shows the RAM and disk space needed; jobs in the Batch Queue do it without asking. The temporary file is deleted after success, an error, Cancel, or when the program is killed. A queued job that fits neither in RAM nor on the disk is skipped and reported while the others run. Presets remember the output mode and the file name.
- **FITS input** (`.fits`, `.fit`, `.fts`): mono, Bayer and RGB frames of astro cameras, 8/16/32-bit integer and 32/64-bit float. `ROWORDER`, `BAYERPAT`, `XBAYROFF`/`YBAYROFF` and `PEDESTAL` are honoured; date, exposure, focal length and pixel size come from the header, so plate solving needs no `--focal-length`. All frames of a sequence share one fixed white level, so brightness does not jump. Exposure keyframes use `EXPTIME` only. Compressed FITS and extensions are not read. Checked with colour frames from N.I.N.A. (ToupTek ATR585C) and a ZWO Seestar S30 Pro; mono camera files are not tested yet.
- **FITS output** (`--format fits32`, **FITS 32** in the Output card): linear 32-bit float without gamma and watermark, with a WCS header when plate solving is on. The pipeline works in 16 bits, so the values carry 16-bit precision; lens distortion is not part of the WCS.
- **Photometric star colour** (`--star-color photometric`, **Star colour calibration ▸ Gaia catalog** in the GUI): every stacked window is plate-solved and its stars are compared with their Gaia `BP-RP` colours, with a sun-like (G2V) star as white, instead of assuming that the median star is white. A frame without a plate solution uses the catalog-free estimate, and the gains move smoothly between frames. Needs the star catalog and a field of about 8° or wider. On Nikon D5300, Nikon Z6 II and Canon 6D frames 2,900-4,400 stars were used per frame, and a tint added to the frames was found again within 3 %. The spectral response of the camera is not modelled. The default stays catalog-free, with bit-identical output.

### Changed
- The **Output & Video** card is now **Output**: a Timelapse / Single image switch, then image sequence, video and meteor layers, each showing its settings only when it is on. Watermark is collapsible, meteor layers left the "Advanced" group, and input gamma moved to *Sequence & Calibration*.
- The frame name no longer covers the bottom bar buttons in a narrow window, and the frame count under the Frames list is no longer cut off.

### Fixed
- **Meteor layered TIFF in Photoshop:** Photoshop 2026 reported "There was a problem reading the layer data" for every file, because the global layer mask block was empty. A 42-layer export from `tests/TL01` now opens with all its layers. Files written by earlier versions must be exported again.
- **Star saturation** no longer paints coloured discs on the sky along a ridge, or coloured blobs on bright Milky Way clouds. The sky background of a star was measured on the ground or outside the cloud; such stars are now left out by all star tools. In very crowded areas a few real stars are left out too.
- `[` and `]` change the brush size when the keyboard reports AltGr as Ctrl+Alt (for example Turkish Q).
- A fast drag on a radial mask handle grabs the handle that was pressed.

### Notes
- The star catalog is a separate data component under CC BY-NC 3.0 IGO (credit: ESA, Gaia DPAC), not under the MIT licence of the code. See `THIRD_PARTY_NOTICES.md`.
- With plate solving and the star tools off (the default), image output is bit-identical to v0.5.3.

## [0.5.3] — 2026-12-17

### Fixed
- **Hollow, out-of-focus-looking stars:** the default Bayer hot-pixel filter (`--hot-pixel`, 5 σ) replaced the cores of small stars with the local median, because a Bayer pixel's same-colour neighbours are two pixels away and a sharp star core looked like an isolated hot pixel. A pixel is now kept when at least two of its four direct neighbours are lifted above their own background; real stuck pixels are still removed. On a 12-frame Z6 sequence the average matched stars went from 309 to 337 and the alignment RMS from 0.62 px to 0.39 px. Outputs made with earlier versions have hollow star cores; run them again.
- The `REF` frame in the Frames panel is left-aligned like the other rows, with the badge after the name.
- The floating mask toolbar no longer draws over the Settings, Shortcuts and About windows.

## [0.5.2] — 2026-12-17

### Added
- Program Settings ▸ **Sky / Ground Mask Overlay**: tint opacity, tint colour, and *Paint ground instead of sky* (the brush then adds ground and the eraser removes it; the mask itself and its saved PNG are unchanged).
- Blue star window and taskbar icon (replaces the default `e`).

### Changed
- The sky mask tint is much fainter by default (14 % instead of 33 %), so the photo stays readable while painting.
- Astro stage on the CPU: star colour calibration and star shape correction now run in parallel. Output is bit-identical to `v0.5.1`; per-frame time of all five astro tools on a 24 MP frame went from about 1.25 s to 0.52 s.

### Fixed
- Sidebar card titles looked smeared in the light theme (faux-bold drew the title twice, 0.35 px apart); they are now drawn once in the light theme.

### Documentation
- `docs/hardening-plan.md`: real-data results (TL01 NEF tests, Lightroom `.xmp` import on a Nikon Z6_2 sequence) and the astro profiling; ticked items in `docs/manual-test-checklist.md`.

## [0.5.1] — 2026-12-17

### Fixed
- Star colour calibration now adjusts only star discs above local sky background, leaving sky and foreground untouched.
- Fixed Watermark panel controls overflowing the left sidebar and shifting layout when enabled.

### Changed
- Added Windows CI workflow (`.github/workflows/ci.yml`) running clippy (with and without `gpu`), release tests, release build, and `THIRD_PARTY_NOTICES.md` check.
- Added `tools/third_party_notices.py` and generated `THIRD_PARTY_NOTICES.md` (with `rawler` LGPL-2.1 and Gaia CC BY-NC 3.0 IGO notes).
- Split `crates/tlstack-gui/src/actions.rs` into `actions/{mod,runs,preview,sidecar,tests}.rs`.
- Reorganized documentation in English: updated `README.md`, `ROADMAP_PLAN.md`, `CONTRIBUTING.md`, `docs/hardening-plan.md`; added `docs/README.md`, `docs/manual-test-checklist.md`, `CHANGELOG.md`; archived completed PR #1 GUI revision docs under `docs/archive/`.

## [0.5.0] — Phase 5

### Added
- Profile-guided `wgpu` GPU acceleration (`tlstack-core` default `gpu` feature; `--no-default-features` keeps pure-CPU builds):
  - Fused tiled `develop_and_mask.wgsl` + `box_blur.wgsl` shader.
  - Tiled `warp_and_stack.wgsl` shader (`Mean`, `Median`, `KappaSigma`, `LocalMesh`, `SkyMask`, `GroundMode`, sky brightness normalization, `N=2` streak guard).
  - `--compute <cpu|gpu|auto>` CLI flag and `Program Settings` Compute Backend selector with asynchronous GPU detection and visible CPU fallback Toast.
- Video export sizing and quality options (`--video-resolution`, `--video-aspect`, `--video-fit`, `--video-quality`).
- One-time `PersistedGuiState` settings migration (`0 -> 1`) promoting pre-`v0.5.0` defaults to `AutoFastest`.

## [0.4.5] — Phase 4

### Added
- Streamlined layered local adjustment masks (`Radial Gradient`, `Brush`, `Auto Sky`, `Foreground`) with proportional feathering, opacity, invert, canvas handles, brush undo/redo, and `.tlstack.xml` persistence.
- Classical PSF **Star Shape Correction** (`--star-shape`, `--star-shape-threshold`) in `Astro Settings`, CLI, and export pipeline.

## [0.4.0] — Phase 3

### Added
- Standalone global **Develop** engine (White Balance, Tone, Texture, Clarity, Deblur, Vibrance, Saturation) and RGB/channel **Tone Curves** (monotone cubic Hermite spline + 16-bit LUT).
- **Holy Grail** keyframe interpolation and automatic EXIF exposure-step compensation (`--holy-grail`).
- Non-destructive `sequence.tlstack.xml` sidecar read/write (with auto-load on folder open) and read-only Lightroom/ACR `.xmp` import (`--import-xmp`).

## [0.3.5] — Phase 2

### Added
- EXIF metadata reader (`rawler` + `kamadak-exif`), bundled `camera_sensors.json` optics resolver (`tlstack info`), and manual focal-length / pixel-pitch overrides.
- Configurable **Starless / Daytime Passthrough** (`reference` / `blend`).
- Ramp-preserving **Anti-Flicker** (`--anti-flicker`, `--flicker-strength`, `--flicker-radius`).
- **Astro Settings** suite: Star Masking & Saturation, halo-preserving Star Reduction, catalog-free Star Color Calibration, and star-protected Chroma Denoise.

## [0.3.0] — Phase 1

### Added
- **Program Settings** modal with `Eco` / `Balanced` / `Max` CPU performance profiles, manual thread caps, and Proxy `StageCache` memory budget.
- Proxy LRU `StageCache` (`<= 1600 px`) with `Auto` (~180 ms debounced) / full-res `Refresh` controls and proportional spatial radii (`ScaledRadius`).
- Non-destructive `Rotate 90° CW/CCW` and `Flip H/V` orientation in preview, mask mapping, and export.
- Output-space straight-alpha **Watermark** compositing with saved user-config presets.
- Completed Phase 0 baseline verification and PR #1 (`gui-revision`) modular `egui` interface overhaul (Dark/Light/System themes, Phosphor icons, accordion sidebar, menu bar, contextual mask toolbar, frame scrubber, toasts, recent folders, shortcuts window).

## [0.2.0]

### Added
- Bonus **Meteor Trails** scanner and Photoshop-compatible 16-bit RGBA Layered TIFF (`Tag 37724` / `Lr16`) exporter with `[Meteor]` / `[Plane?]` / `[Sat?]` classification, optional Radiant star-alignment (`--meteor-align reference`), and `--meteor-only` mode.
- TOML presets and multi-folder Batch Queue.

## [0.1.0]

### Added
- Initial pure-Rust sliding-window astro stacker (`tlstack-core`, `tlstack` CLI, `tlstack-gui`): bounded-RAM ring-buffer pipeline, pre-demosaic Master Dark/Flat/Hot-Pixel calibration, sub-pixel star alignment + `16×12` wide-angle local displacement mesh, Freeze Ground horizon masking, MAD-based Kappa-Sigma trail rejection, and direct FFmpeg video export.
