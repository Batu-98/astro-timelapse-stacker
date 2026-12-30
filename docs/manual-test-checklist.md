# Manual End-of-Phase QA Checklist

Reusable verification checklist for the end of each development phase and before tagged releases. Run on a real timelapse sequence (e.g., `tests/TL01`) on a machine with a hardware GPU.

---

## 1. Automated Pre-Flight (Local Machine with Real GPU & Real Data)

- [x] `cargo clippy --workspace --all-targets --locked -- -D warnings` passes with 0 warnings
- [x] `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings` passes with 0 warnings
- [x] `cargo test --release --workspace --locked` passes
- [x] `cargo test --release --workspace --locked gpu_adapter_report -- --nocapture` prints a real hardware GPU adapter (confirming GPU parity tests actually ran rather than returning early)
- [x] `cargo test --release --workspace --locked -- --ignored` passes against `tests/TL01`
- [x] `python tools/third_party_notices.py --check` exits 0 (`THIRD_PARTY_NOTICES.md is up to date`)
- [x] End-to-end CPU time on `tests/TL01` has not regressed by more than 10% compared to the previous phase ([ROADMAP_PLAN.md §14](../ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates))

## 2. Sequence Loading, Sky Mask & Core Stacking

- [x] Open a real RAW sequence folder (drag-and-drop or *File ▸ Open Input Folder*); verify EXIF metadata summary, recent-folder entry, and non-blocking frame scan
- [x] Toggle frames in the Frames panel (`L`) and scrub along the bottom timeline; verify active window highlight and excluded-frame markers
- [x] Run **Preview Window** (`Space`): verify `Original` / `Split` (draggable divider) / `Stacked` (`V`), `F` (Fit), and `1` (true 1:1 pixel zoom)
- [ ] Open **Freeze Ground & Sky Mask** (`B` / `E` / `H`): paint sky, erase ground, draw horizon line, adjust brush size (`[` / `]`), and undo (`Ctrl+Z`)
- [x] Verify Dark, Light, and System themes (`View ▸ Theme` and top-right switch) keep the preview canvas dark and readable
- [x] On a 24 MP frame, hold the sky brush and drag fast: one line without gaps or lag, also when the picture is turned; one `Ctrl+Z` removes the whole stroke
- [x] In *Split* view, zoomed in, press on the line between *Original* and *Stacked* and drag at once, slowly and fast: the line moves, never the picture
- [ ] **Keep meteors** on a night with a known meteor: *Run Preview Window* on its frame shows it whole and without a border, in *Fit* and at 1:1; switching it off hides it at once. In the exported video it is in one frame only. With *Mean* or 2 frames per stack the switch is greyed out and says why

## 3. Layered Masks (`Photo Adjustments & Masks`)

- [x] Add and adjust all 4 mask layer types:
  - [x] `Radial Gradient` — drag center, radius, and angle handles directly on the canvas
  - [x] `Brush Mask` — paint, erase, undo (`Ctrl+Z`), and redo (`Ctrl+Y` / `Ctrl+Shift+Z`)
  - [x] `Auto Sky` — follows the sky/horizon mask with proportional feathering and invert
  - [x] `Foreground` — follows the inverted sky mask with independent proportional feathering and invert
- [x] Test layer reorder, duplicate, rename, toggle ON/OFF, opacity, and invert
- [x] Confirm full-resolution export matches the proxy preview falloff and visual look

## 4. Orientation + Mask Alignment

- [x] Apply `Rotate 90° CW`, `Rotate 90° CCW`, `Flip H`, and `Flip V` from the *Tools* pop-up (toolbox) in the viewport toolbar
- [x] Verify both the **Sky Mask** and **Local Mask Layers** (Radial + Brush + Sky + Foreground) track the rotated/mirrored image accurately in preview and in full-resolution export
- [x] Verify source RAW/TIFF files on disk are completely untouched (`mtime` and hashes unchanged)

## 5. Sidecars, `.XMP` Import & Session Hygiene

- [x] Save `.tlstack.xml` (`sequence.tlstack.xml`), start a new session / reopen the folder, and verify global develop settings, tone curves, keyframes, and mask layers auto-load cleanly
- [x] Import Lightroom/ACR `.xmp` sidecars (`--import-xmp` / GUI import); verify WB/Exposure/Curve import and confirm source `.xmp` files stay read-only (`mtime` and contents unchanged)
- [ ] Dehaze: the preview follows the slider smoothly, the export looks like the preview, trees and ridges have no bright or dark edge at 100%, and a clip does not flicker more than without it
- [ ] Stretch: with a sky mask, *Run Preview Window*, then *Auto*. The Milky Way stands out, no corner turns black, and star colours stay. Move Dehaze afterwards: still no black corners. The export looks like the preview and does not flicker
- [ ] Crop: lock 16:9, drag the handles, turn the picture by 90°; the crop stays on the same part. The exported frames, the video and the meteor layers show the same part as the preview, and the watermark sits in its corner
- [ ] Open a different sequence folder and verify previous mask layers and session state are cleared cleanly

## 6. Astro Tools

- [x] *Auto Res* on: zoom in step by step on a large photo; *Res* in the bottom bar rises with the zoom, `1` gives 100% and `F` goes back. Dragging a Develop slider stays smooth, and the resolution returns afterwards. *Auto Res* off: it stays until *Refresh*
- [x] Drag the left edge of the Frames panel both ways. Make the window as narrow as it goes: every toolbar and bottom bar button stays visible
- [ ] In *Single image* mode the number next to *Preview* starts at the included frames (up to 20); change it, press *Preview*, and the same frames are highlighted in the list
- [x] Star Shape Correction (v0.7.0, new method): in a full-resolution export with a sky mask, corner stars are round at 1:1, without second points or dark spots beside bright ones
- [x] Star Shape Correction: in a full-resolution clip, corner stars do not flicker more than without it, also while clouds pass; the first frame looks like the later ones
- [ ] Star Shape Correction: *Run Preview Window* shows the effect; the strength slider then works without a new preview
- [ ] Star Shape Correction: with BlurXTerminator on, the card says that the correction is left out
- [ ] Star Shape Correction: a sequence it cannot learn from (for example 3 frames with few stars) finishes, and a message says why the stars were left alone
- [ ] Test **Anti-Flicker**, **Star Reduction**, **Star Saturation**, **Star Color Calibration**, and **Chroma Denoise** in both proxy preview and full-resolution export
- [ ] Switch **Star colour calibration** to **Gaia catalog**, in both themes: without the catalog a note points to Settings; with it, *Run Preview Window* shows the catalog colours, and the export summary counts the frames. Preview and export look the same
- [x] **Settings ▸ RC Astro** is off after a fresh start, and *Astro Settings* shows nothing of it. Switch it on, in both themes: version and licences appear, and *Astro Settings* gets the RC Astro group. A wrong program under *Browse…* gives a clear message
- [x] With a painted sky mask, turn on both tools and click *Run Preview Window*: small round stars, less noise, ground not sharpened, no bright line along the ridge. Moving a slider shows the note that the preview is outdated
- [ ] After *Run Preview Window*, change an astro setting that needs a new preview (for example BlurXTerminator), or switch RC Astro off in Settings: a note under the picture says that you see the old preview, and *Update preview* makes a new one. With *Auto* off the note also appears for the other astro settings
- [x] Run a short export with both tools, watch the video for flickering stars, and cancel once in the middle: it stops at once, no `tlstack_rc_*` folder stays in the temporary folder, and no `rc-astro` process is left

## 7. Compute Backend & Program Settings

- [x] Open **Settings** (`Program Settings` modal) and confirm the UI does not freeze while GPU adapter info shows `"Detecting GPU…"` and resolves asynchronously
- [x] Switch between `CPU`, `GPU`, and `Auto (Fastest)` and run `Refresh` + batch export
- [ ] Trigger GPU-unavailable / fallback path (or verify on a CPU-only machine) and confirm `"GPU unavailable — running on CPU"` (or partial-fallback report) displays clearly via Toast without corrupting output
- [ ] Without FFmpeg (rename it, or start with a `PATH` that lacks it), in both themes: switching **Video** on shows a note with *Set up FFmpeg…*. With **Image sequence** on, a run writes the images and says that the video is missing; with the video alone it does not start and **Settings** opens. *Install FFmpeg* shows the progress, *Cancel* works, and afterwards a video is written without a console window
- [ ] Start without a star catalog: the download is offered once and, after *Not now*, not again. *Download* opens **Settings** with the data licence; the catalog section is on top and highlighted until it is installed. The scroll bar is always visible, in both themes
- [x] Test CPU performance profiles (`Eco` / `Balanced` / `Max`), manual thread limit, proxy resolution slider, and `Clear Cache`

## 8. Output, Video Export, Watermark & Meteor TIFF

- [x] Export image sequence (`TIFF 16-bit`, `PNG 16-bit`, `JPEG 8-bit`) across `sRGB` / `Rec.709` / `Linear`
- [x] Test **Direct FFmpeg Video Export** options: resolution (`original`, `4k`, `1440p`, `1080p`, custom), aspect ratio (`original`, `16:9`, `9:16`, `4:5`), fit mode (`crop` / `fit`), quality (`balanced` / `high` / `archival`), and codecs (`H.264`, `HEVC 10-bit`, `ProRes 422 HQ`)
- [x] Enable **Watermark** (`.png`/`.jpg`/`.webp`), test anchor/scale/opacity, save and reload a watermark preset
- [x] Run **Meteor Layered TIFF** (`Lr16` / Tag 37724) and open the output `.tif` in Photoshop / Affinity Photo / GIMP / Krita (when available) to confirm layers, transparency, and labels load properly
- [ ] Choose **FITS 32**: *Output gamma* and *Watermark* are greyed out, in both themes, and come back when *Video* is switched on (gamma also with *Meteor layers*)
- [ ] Open a folder of FITS frames from a capture program (mono and colour camera): the picture is upright and not mirrored and colours are right; with a field wider than 8°, plate solving works without a focal length

## 9. Single Image

- [x] Paint a sky mask, choose **Output ▸ Single image**, open a middle frame and run: one file `stack_single.tif` appears, round stars, sharp foreground, and the message shows how many frames were combined
- [x] Run again: the result is `stack_single_2.tif` and the first file is unchanged
- [x] Cancel once while frames load and once while they are stacked (100 or more frames): it stops within a few seconds and writes no file
- [x] Include more frames than fit in RAM: the RAM line turns amber and says "will run in parts"; the run button opens the "Not enough memory" window with the RAM and disk numbers; *Choose fewer frames* opens the Frames panel
- [x] Same with *Process in parts*: the status shows "part 1/n", the message says "processed in parts", and no `tlstack_*.tmp` file is left in the output folder. Repeat and cancel, and once end the program in Task Manager: no file is left either
- [x] Run 100 or more wide-angle frames: the status shows "Measuring the lens: frame n/8" first, and stars in the corners are as sharp as in a single frame. Cancel during that step works
- [x] Output folder on a drive with too little space: *Process in parts* is disabled and says why
- [x] Queue the same folder twice plus a folder with one frame: two files are written and the one-frame folder is not added
- [x] Switch back to **Timelapse**: the earlier sequence, video and meteor settings are still there

## 10. Find Sky

- [x] Load a tripod sequence, open **Freeze Ground & Sky Mask** and click **Find sky**: a progress bar shows the frames, then the tint covers the sky and follows ridge and trees
- [x] Click it again: "Replace the mask?" appears; *Keep my mask* changes nothing, *Replace* can be undone with `Ctrl+Z`
- [x] Cancel while frames are read: the mask stays. Preview, Run and Queue say that the search is still running
- [x] Turn the picture by 90° or 180° first: "ground" is still the bottom of the picture on screen
- [x] Include only one frame: the message asks you to check the mask
