# Keep meteors in stacked frames

**Date:** 2026-12-29. **Status:** approved in chat.

## Intent

A timelapse of a meteor shower should have less noise and still show every meteor once, in full brightness. Today
*Mean* shows one meteor faintly in as many output frames as the window is long, and *Sigma* and *Median* remove it.

## Goals

- Each meteor appears in exactly one output frame, as bright as in the photo. Satellites and aircraft stay removed.
- The scanner searches only the sky, does not take clouds for meteors, and finds a trail up to its faint ends.
- The meteor layers TIFF gets the same better scanner.

**Non-goals:** meteors that fade out over several frames, all meteors of a night in one picture (*Single image*),
choosing meteors by hand, ghost-free *Mean*.

**It has failed if** satellites come back into the picture as meteors, or if the program is slower or its output
different with the switch off.

## What was measured

Scans of 20 frames of `tests/TL01` and three samples of 15 frames of `tests/TL02`, window 5, medium sensitivity, with
hand-drawn sky masks. Every trail labelled *Meteor* was then looked at in the photo.

| Finding | Evidence |
| :--- | :--- |
| Without a mask, trees and ridges give many false meteors | 25 frames of TL02 (5580-5604): 32 trails labelled *Meteor*; the last 15 of them with a mask: 5 |
| Cloud edges are taken for meteors | TL02: 7 of 12 are clouds. Width on the layer pixels: real trails up to 2.9 px, clouds from 5.0 px |
| Faint ends are cut off | Visible in SHZ_5604 (first trail), DSC_0009, 0011, 0012 and 0025: the line goes on well beyond the part that is kept |
| One satellite is called a meteor three times | DSC_0009, 0011 and 0012: same line and direction (66.7-67.9 degrees). The allowed gap grows with the length of the piece, and the cut pieces are short |

Not known yet: how many meteors the scanner misses. All of the above looks only at what it found. The masks were drawn
by hand with a margin, so the result with the mask of *Find sky* is not known either.

## Approaches

1. **Clean stack, then add the meteor of the frame (chosen).** Full brightness, and the noise reduction stays. A meteor
   that the scanner misses is lost, as today.
2. Leave the trails of neighbour frames out of the mean. Works with *Mean*, but the meteor keeps only 1/N of its
   brightness, so it needs approach 1 as well, and a missed trail still shows up several times.
3. Combine the *Sigma* frames and the meteor layers by hand in Photoshop. Possible today, but slow for a long sequence,
   and the layers do not have the colours of the developed frames.

## What the user sees

- **Keep meteors** in the stacking settings, off by default, with the sensitivity (*Low / Medium / High*) that the
  meteor layers use. Saved in presets. Command line: `--keep-meteors`.
- It needs *Sigma* or *Median* and a window of 3 or more. Otherwise it is greyed out and says why.
- It is not shown for *Single image*.
- The preview shows the meteor as the export does.
- At the end the report says how many meteors were kept, and in which frames.

## Part A: scanner

1. **Sky only.** The scanner has its own sky mask:
   - the mask of the sequence, also when the ground setting is *All Sky* (today the scan then has no mask);
   - without one, the result of *Find sky*, searched once at the start of the run and used for the scan only. The
     stacking does not change. When the search fails or is unsure, the run goes on and the report says so.
2. **No clouds.** A trail must be a ridge: along most of its length its centre is brighter than both sides. A cloud edge
   is brighter on one side only. No plain limit on the width, because a fireball is wide too.
3. **Whole trails.** From both ends of a found line, walk outward in the residual (frame minus clean background) in short
   steps, averaging along each step. The noise comes from parallel lines beside the trail, not from the line itself. A
   short gap is allowed; the walk ends at the mask and at the border. Then fit the line again.
4. **Labels after the ends are known.** For each trail, look along its extended line in up to two frames before and after
   for a trail that continues it. The allowed distance must not depend on the length of the piece.
   - A trail with a continuation is a satellite or an aircraft.
   - A trail without one is a meteor, unless it blinks regularly like an aircraft. Even brightness up to the border alone
     no longer makes it a satellite.
   - The first and last frames use the side that exists.

## Part B: adding the meteor back

- **One meteor, one output.** The meteor of an input frame goes to the output whose reference is nearest, if the frame was
  aligned in that window. If it is not the reference itself, it is warped with the transform the stack already has. So
  *Blocks* keeps the meteors of all its frames.
- **What is added:** the signed difference between the frame, with the brightness offset of the stack, and the plain
  stack, with a soft edge beside and at the ends of the extended line. Not the patch of the layers TIFF: that one cuts
  off negative values and faint parts.
- **Where:** after star correction, RC Astro and the astro stage, before develop and masks. Those tools never see the
  meteor as a star or as noise, and it gets the same colours as the rest of the picture.
- Only trails labelled *Meteor* are added. Nothing is added outside the sky mask.
- Frames that are passed through without stacking are not touched.
- The labels need up to two later frames. The frame buffer keeps them when the window is too short for that, about
  150 MB for each frame of 24 megapixels.
- With the switch off, every output frame is bit-identical to today.

## Tests

- **Recall, before and after part A:** draw tapered streaks of known length and brightness into real frames of TL01 and
  TL02. Report the share found, the share of the length recovered, and false trails per frame. This also sets the final
  thresholds.
- **The measured samples again:** the 5 trails of TL02 are found and the 7 clouds are not; the satellite of DSC_0009 to
  0012 is not a meteor. Once with the mask of *Find sky*, to see whether the trees of TL02 stay out.
- Trails labelled satellite or aircraft without a continuation are listed: these are the meteors that would be lost.
- Unit tests: cloud edge and wide fireball; trail with faint ends and a gap; flashing satellite over four frames; first
  and last frame; *All Sky* with a mask.
- Adding back: brightness of the meteor equals the photo; it is in one output only, for sliding windows, blocks and both
  edge settings; switch off is bit-identical; preview equals export; CPU and GPU stacking give the same meteor.
- By eye: a video of TL02 around SHZ_5590 and SHZ_5604.

## Order of work

Part A first, because every wrong label would become visible in the picture with part B. The recall test comes before
any change to the scanner.

## Left to the builder

Thresholds (from the recall test), step length of the walk, width of the soft edge, texts, and names in the code.
