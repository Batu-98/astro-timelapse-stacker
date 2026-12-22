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
  stars within 1 px than today. For a frame: less than 90 % of the stars within 1 px that today's alignment has.
- **Warping** uses the camera model for every pixel. Pixels behind the camera or beyond the fitted field have no sample.

## Tests

Round trip pixel → ray → pixel; recovering a synthetic camera from noisy star lists with corner errors below 1 px;
fallback cases; a rendered long sequence whose corner stars stay sharp. Real data: TL02 (all frames, 150, 40) and TL01.
