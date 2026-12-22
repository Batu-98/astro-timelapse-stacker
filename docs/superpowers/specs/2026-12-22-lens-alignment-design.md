# Lens-aware alignment for single images

## Intent

Stars in the corners of a single image must stay round when the sky turned a lot during the sequence. With 648 wide-angle
frames of `tests/TL02` they smeared (user report, 2026-12-22). The user approved the fix described here.

## Cause (measured on TL02, 24 mm, reference 324)

A homography cannot describe lens distortion: a star far from its reference position is distorted by a different amount.
The local mesh should absorb that, but in the corners it has about 3 stars per frame, of which only 1 lies within its 8 px
match radius. Even with all matches of 4,000 stars the mesh leaves about 3 px.

Median position error 160-330 frames from the reference:

| Region | Homography + mesh | Camera model |
| :--- | ---: | ---: |
| Centre | 0.6 px | 0.2 px |
| Left and right edge | 2.1 px | 0.2 px |
| Top left corner | 7.6 px | 0.3 px |
| Top right corner | 8.9 px | 0.4 px |

## Approaches

- *Picked:* find the lens (focal length, principal point, three radial terms) once from the stars of the sequence; per frame
  only the rotation of the camera is unknown. Needs no lens profile and no setting.
- Wider match radius or more stars for the mesh: leaves about 3 px, see above.
- The lens model of the plate solver: one radial term, and it needs the star catalog. TL02 needs three terms.

## Design

- **Scope.** Single images only. Timelapse output and the GPU shaders do not change.
- **Lens.** `ru = rd (1 + k1 ρ² + k2 ρ⁴ + k3 ρ⁶)`, `ρ` = distance from the principal point / half the image diagonal.
  Weak priors keep the principal point near the centre and the terms small where the stars do not say otherwise.
- **Calibration.** Before stacking, 8 frames near the reference are read (4 on each side, at most 32 frames apart), their
  stars aligned as today, and the lens is fitted to all matches. Nearby frames are enough: a lens found from the 20 frames
  on each side placed corner stars 160-324 frames away within 0.4 px. If a frame does not align, the spacing is halved.
  The focal length needs no start value: a grid from 0.35 to 12 image widths is tried.
- **Per frame.** The alignment of today gives the first matches. The rotation is refitted with matches from the whole
  frame, then the mesh absorbs the small rest (refraction near the horizon), from matches within 3 px.
- **Fallback to the alignment of today.** For the run: fewer than 9 frames, the mesh is switched off, the sky moves less
  than 1 % of the image diagonal between the calibration frames, too few matches, a lens that folds the image, or no more
  stars within 1 px than today. For a frame: less than 90 % of the stars within 1 px that today's alignment has, or
  fewer than 6. Measuring stops after the first frame if it shows that the sky turns too little.
- **Warping** uses the camera model for every pixel. Pixels behind the camera or beyond the fitted field have no sample.

## Measured

TL02 (Z6 II, 24 mm), old and new code on the same frames, median of the same stars. Peak is brightness, width in pixels.

| Frames | Region | Peak | Width |
| :--- | :--- | ---: | ---: |
| 648 | Centre | 54,432 -> 54,602 | 3.1 -> 3.0 |
| 648 | Top left corner | 903 -> 13,508 | 8.1 -> 3.8 |
| 648 | Top right corner | 4,153 -> 12,332 | 7.1 -> 4.5 |
| 150 | Top left corner | 7,752 -> 10,388 | 4.3 -> 4.4 |
| 150 | Top right corner | 10,783 -> 11,275 | 4.7 -> 4.8 |

- The program found a focal length of 4,167-4,169 px in every run; the investigation had found 4,166 px. No frame was skipped.
- Time: 81 frames 64 -> 73 s, 150 frames 150 -> 143 s (measuring the lens takes about 5 s, the rest is noise). The 648 frames took
  1,044 s while tests of a code review ran at the same time, so that number does not compare with the 756 s of phase 2.
- TL01 (D5300, 24 mm, 20 frames) turns too little, so the old alignment is used. With the limit lowered for a trial, the lens
  came out at 6,278 px, close to the 6,130 px expected from 24 mm and the pixel size, and the still was as good as before.
- Corner stars of 648 frames are as sharp as those of 3 frames around the same reference (width 3.8 against 4.9 px top
  left, 4.5 against 5.2 px top right). The wings of bright corner stars are in the 3-frame still too, so they do not come
  from the alignment.
- Not tested: a long sequence with another lens. TL01 and TL02 are both 24 mm f/1.4 and may be the same lens.

## Known limit

The motion check sees only the calibration frames: at most 128 frames on each side of the reference, 256 if all are on
one side. A long run with intervals of 1-2 s can stay below the limit there although the sky turns a lot over the whole
run. It then gets the old alignment, and its corners can smear as before.

## Tests

Round trip pixel → ray → pixel; recovering a synthetic camera from noisy star lists with corner errors below 1 px;
fallback cases; a rendered long sequence whose corner stars stay sharp. Real data: TL02 (all frames, 150, 40) and TL01.
