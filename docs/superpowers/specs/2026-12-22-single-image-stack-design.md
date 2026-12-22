# Single Image Stack and Output Panel Redesign

**Date:** 2026-12-22. **Status:** design approved in chat (GPU approach A); this document writes it down.

## Intent

Astro Timelapse Stacker turns a sequence into another sequence. The user also wants **one still photo** from
the frames they select, made with the settings already in the app, and an Output panel that is easier to read.
Assumed purpose (not stated by the user): a low-noise night-sky still from the same shoot as the timelapse.

## Goals

- Stack all included frames (Frames panel checkboxes) into one image file.
- Reuse calibration, alignment, stacking mode, sky mask, astro, develop, mask layers, orientation, output gamma,
  output EV and watermark unchanged.
- Never exhaust system RAM: compare the need with free RAM before starting and tell the user.
- Handle any frame count: in parts when RAM is short (phase 2), on the GPU above 32 frames (phase 2).
- An Output panel where each output shows its details only when it is on.

**Non-goals:** a CLI flag, star-trail (maximum) stacking, 32-bit output (see the FITS plan), several stills in one
run, a full-resolution preview of the still.

**Anti-goals:** losing an existing setting; overwriting an earlier result; reporting success when only the
reference frame was used; changing any timelapse output.

## Behaviour

### Output panel

```
Output
 [ Timelapse | Single image ]

 Timelapse:                 Single image:
 [x] Image sequence         24 frames · ref #112
 [ ] Video                  ~3.8 GB RAM (48.9 GB free)
 [ ] Meteor layers          Format  TIFF 16 | PNG 16 | JPEG
                            File    stack_single

 Look       Output gamma · Output EV      (both modes)
 > Watermark                              (both modes, collapsible)
```

- The mode is a choice, not a third toggle. Timelapse toggles keep their values while Single image is active.
- Meteor layers leave "Advanced". Input gamma moves to *Sequence & Calibration*. "Advanced" disappears.
- The format selector is shared by both modes (one setting, `output_format`).

### Which frames, which reference

- Frames: every included frame, whatever the Sliding Window settings say.
- Reference: the frame open in the preview; if it is excluded, the nearest included frame. This is the frame that
  already carries the `REF` badge. Folders added to the queue have no open frame: the middle frame is used.
- Frames that cannot be aligned are left out and counted. The result says how many frames were combined.
- Fewer than 2 included frames: refused with a message. A queued folder with one frame is skipped when it is added.
- Without a sky mask the foreground smears, because every frame is moved to follow the stars. When the mask is not
  painted, the panel says so: `Paint a sky mask to keep the foreground sharp.`
- Develop keyframes: the values at the reference frame. Holy Grail exposure compensation applies.
  Anti-flicker is skipped, because it smooths brightness between output frames and there is only one.

### Running

- No new button. The run button reads **Stack Single Image**. The Batch Queue works too.
- Progress counts loaded frames, then shows the stacking step. Cancel works during loading and during stacking;
  nothing is written after it.
- File: `<name>.<ext>` in the output folder; if it exists, `<name>_2`, `_3`, and so on. The free name is chosen when
  the file is written, so two queued jobs cannot pick the same one.
- **Preview Window** keeps stacking only the Sliding Window count, for speed, and says so.

### RAM

- A decoded frame takes 6 bytes per pixel (24 MP: 144 MB). Need = `(frames + 7) × 6 × width × height` (phase 1: `+ 4`, see "Measured with phase 2"); the extra
  frames cover decoding, the result and the final stages. It fits when need ≤ free RAM − 1 GiB.
- Checked in the GUI before starting, and in the core after the first frame is decoded (queued folders have
  unknown dimensions). If free RAM cannot be read, the check is skipped.
- Phase 1: a job that does not fit is refused with the numbers. In a queue it is skipped, reported, and the rest run.
- Phase 2: the dialog offers **Process in parts** / **Reduce frames** / **Cancel**, showing the temporary disk
  space needed. For queue jobs the question comes when the job is added; if RAM is short at run time, the job
  switches to parts by itself. Not enough disk space: the job does not start.

## Approaches

**Engine.** *Picked:* run the existing pipeline with one window that covers all frames. Every stage is reused and
timelapse code paths do not change. *Rejected:* a separate still-image pipeline (duplicates about ten stages);
telling users to set N to the frame count (the slider ends at 15, and the reference would always be the middle).

**GPU above 32 frames.** *Picked by the user:* A, raise the limit so all frames are compared together. *Rejected:*
B, stack groups of 32 and average them (easier, but weaker rejection of planes and satellites). Because A has no
quality trade-off, the app does not ask; it falls back to the CPU with a notice.

**When RAM is short (phase 2).** *Picked:* warp each frame once onto the reference grid, keep the warped frames in a
temporary file, then combine row bands across all frames. *Rejected:* reading row bands of **unwarped** frames.
Field rotation breaks it: at 8° on a 6000 px wide frame, one output row needs about 850 source rows from every
frame, so bands stop saving memory. The current GPU stacker has the same limitation, so raising its constant alone
does not deliver approach A.

## Measured before planning

Existing `tlstack stack` (v0.5.3 plus plate solving) with one window over consecutive frames of `tests/TL02`
(Nikon Z6 II, 24 mm, 8 s, 24.3 MP), middle reference, no sky mask, default Kappa-Sigma, CPU:

| Frames | Skipped | Avg RMS | Peak RAM | Estimate | Time |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 41 | 0 | 0.37 px | 6,013 MB | 6,268 MB | 29 s |
| 101 | 0 | 0.43 px | 14,368 MB | 14,626 MB | 128 s |
| 151 | 0 | 0.49 px | 21,336 MB | 21,590 MB | 183 s |

- The aligner matches frames up to 75 away, so no alignment work is needed for this range. Farther is untested.
- Star width and elongation in both top corners and the centre stay the same from 41 to 151 frames; no doubled stars.
- The 101 and 151 runs ran side by side with 10 of 20 threads each, so their times are higher than a run alone.
- Stacking alone took 84 s of the 151-frame run. Cancel therefore has to work inside that step.
- With no mask, trees and the ridge were clearly smeared at 151 frames.

**Measured after phase 1** (the finished single image mode, same camera and folder, hand-drawn sky mask, CPU):
40 frames, 0 skipped, 0.39 px, 6,056 MB peak against an estimate of 6,139 MB; 150 frames, 0 skipped, 0.50 px,
21.4 GB peak against 21.5 GB, 173 s. All 648 frames were refused after the first one was decoded. Cancel during
stacking took 0.3 s. A mask that calls trees "sky" leaves a noisy, smeared edge there, so it should follow the horizon.

## Phases

1. **Single image, Output panel, RAM check** (plan: `docs/superpowers/plans/2026-12-22-single-image-stack.md`).
   Above 32 frames the CPU stacks, as it does today.
2. **In parts and GPU above 32 frames**, with its own plan. Facts that plan must start from:
   - With a sky mask, both the warped sky and the unwarped ground of each frame are needed, so temporary disk use can
     reach twice the RAM figure.
   - Warped pixels need a validity flag (outside the frame, or source in the ground).
   - Storing warped frames as 16-bit adds rounding of at most half a 16-bit step per sample. "Same result"
     means within that rounding, not bit-identical.
   - The shader sorts by insertion, O(n²). At hundreds of frames this may be slow or hit the Windows GPU timeout.
     Measure first; use the CPU above the count where the GPU stops being faster.
   - The temporary file is deleted on success, error and cancel, and leftovers from a crash at the next start.

## Phase 2 design (settled after measuring)

**Measured** on an RTX 4070 and a 20-thread CPU, 24 MP, random data with 2 % missing samples:

| Frames | CPU combine | GPU, binary search | GPU, insertion sort | Longest GPU dispatch |
| ---: | ---: | ---: | ---: | ---: |
| 40 | 2.8 s | 1.3 s | 2.2 s | 6 ms |
| 150 | 10-17 s | 6.5-8 s | 21-23 s | 39 ms |
| 648 | 90 s | 54 s | not run | 87 ms |

Warping one frame on the CPU takes 0.11-0.16 s, writing to the NVMe disk ran at 0.96 GB/s.

- **One path for every single image.** Each frame is decoded, aligned, warped onto the reference grid and dropped.
  Only the warped frames are kept, in RAM or in a temporary file, then combined row band by row band.
  The phase 1 path (all frames in the ring, then `stack_window`) is removed. Timelapse code does not change.
- **Alignment far from the reference.** Measured on TL02 (648 frames, reference 324): the aligner matches the
  reference directly up to about 230 frames away (174+ stars, up to 1.2 px). Beyond that it sometimes returns a wrong
  transform with 5-7 matched stars and no error. Single images therefore load outward from the reference: the last
  aligned neighbour predicts the transform, which is then refined directly against the reference, so errors do not add
  up. In a prototype this matched 166 or more stars at 1.0-1.2 px over the whole sequence. A result with fewer
  matches than 5 % of the stars counts as failed and the frame is skipped. The minimum is also at least
  half the stars of the richer of the two frames, between 5 and 10, because any four pairs fit exactly: noise in a
  cloudy frame would otherwise pass as a match.
- **Whole numbers.** Warped samples are 16-bit; 0 means "no sample", so a truly black sample is stored as 1. Combining
  uses integers, so RAM and disk give identical files, and the combine step gives identical results on CPU and GPU
  (later GPU steps such as develop still differ by up to 2 steps, as before). Against phase 1 the difference is
  rounding only (at most 1 step of 65,535, except where a sample sits exactly on the rejection limit).
- **GPU.** The shader finds the median by binary search over the value bits instead of sorting. It works up to
  2,048 frames (WGSL guarantees 8 KB of private memory); above that the CPU is used. It stayed far from the Windows GPU timeout. Warping stays on the CPU: it is not the slow part.
- **Disk.** 6 bytes per pixel and frame, plus the same again only for pixels in the soft edge of the mask.
  The file lives in the output folder and is opened so that the system deletes it when it is closed, also after a
  crash. Free space (less 1 GiB) is checked before writing; if it cannot be read, the check is skipped.
- **Consent.** The core uses the disk only when the job allows it. The GUI asks first. Queued jobs always allow it.

### Measured with phase 2

TL02, 24 MP, hand-painted mask, kappa-sigma. The output files of all runs with the same frame count are identical.

| Frames | Where | Combine on | Loading | Total | Peak RAM |
| ---: | :--- | :--- | ---: | ---: | ---: |
| 40 | RAM | CPU / GPU | 45 s | 50 / 51 s (two at once) | 6,317 / 6,571 MB |
| 40 | parts | CPU / GPU | 45 s | 52 / 52 s (two at once) | 1,726 / 1,958 MB |
| 150 | RAM | CPU | 102 s | 119 s | 22,117 MB |
| 150 | RAM | GPU | 98 s | 107 s | 22,361 MB |
| 150 | parts | GPU | 102 s | 118 s | 1,965 MB |
| 330 | parts | GPU | 257 s | 329 s | 3,005 MB |
| 648 | parts | GPU | 661 s | 756 s | 1,984 MB |

- The 330-frame run went into parts by itself with 42.7 GB of RAM free. The other parts runs simulated 4 GB of free RAM;
  with more RAM free the file is read in larger pieces (up to 2 GiB), hence the higher peak.
- No frame was skipped; at 648 frames the average was 240 matched stars and 0.83 px RMS
  (matched stars only, so this says nothing about stars that do not fit).
- Peak RAM was up to 405 MB above the estimate with `+ 4`, so the estimate now adds 7 frames.
- Cancel took 0.2 s while loading and 0.5 s while combining in parts. After killing the process, its 6 GB temporary
  file was gone.
- With 648 frames, stars in the extreme upper corners smear along the sky motion, and bright ones break up; the centre and the edges stay
  sharp. With 150 frames the corners look like those of the phase 1 still. The likely cause is lens distortion that the
  alignment model does not fully describe after so much sky rotation; this was not investigated further.

## Constraints

- Timelapse output stays bit-identical. Old presets and saved GUI state load as Timelapse.
- No new dependency. UI text is English, like the rest of the app.
- `ROADMAP_PLAN.md` §1: one primary run button.

## Left to the builder

Exact spacing and hover texts, internal helper names not fixed by the plan, and test image sizes.
