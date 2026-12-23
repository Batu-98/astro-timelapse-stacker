# Find the sky mask automatically

## Intent

Painting the sky mask by hand is slow and rough, and a single image is only as clean as its mask. A button finds the mask
from the sequence itself; the brush corrects it. Approved by the user on 2026-12-23.

## Approaches

- *Picked:* a median over frames spread across the sequence. Stars vanish, clouds blur, the ground stays sharp. No model, no download.
- The estimator of AstroMosaic (one frame; stars mark the sky): took lit clouds near the horizon for ground, 85-96 % agreement
  with the hand-painted mask of `tests/TL02`. Its rule "ground is joined to the bottom edge, sky to the top edge" is kept.
- A neural network (roadmap phase 7): tried for AstroMosaic, called starry sky ground, 176 MB.

## Design

- Core module `auto_mask`. Up to 12 included frames, spread evenly plus the open one, reduced to 1,512 px on the long side
  and turned the way the user sees them, so "bottom" means the bottom of the picture on screen.
- Ground = fine detail that stays, plus dark areas joined to it, reaching the bottom edge or the lower third of a side.
  A dark area without detail of its own is a dim corner of the lens. Everything else joined to the top is sky.
- The boundary moves to the strongest edge within 8 px (watershed on the median picture).
- Fewer than 3 frames, or a camera that moved (the ground of a frame does not match the median): the open frame alone.
  The user is told to check the mask, also when two halves of the frames give different masks.
- An upper third full of detail is not sky: an error instead of a silent all-sky mask.
- No ground: all sky, with a notice. No sky: an error, the mask stays.
- GUI: button "Find sky" in the mask card, in the background, with progress and cancel. When the result
  arrives, a mask that was painted or loaded is replaced only after a question. Preview, run and queue wait for the search. Undo brings the old mask back. A result for another folder is dropped.

## Prototype on real frames

Agreement with the hand-painted mask of TL02: 12 frames 99.0 %, 5 frames 99.0 %, 3 frames 98.8 %, one frame 98.9-99.1 %. The rest is
mostly the hand-painted mask, which cuts across the trees. The similarity of the ground between frames is 0.84-0.97 on a tripod, 0.08 when moved.
