# Dehaze

**Date:** 2026-12-28. **Status:** approach approved in chat after a 100-frame prototype on `tests/TL02`.

## Intent

Remove the grey-brown veil that haze and light pollution put over a night sky, so the Milky Way and clouds stand
out, without halos at the horizon and without new flicker in a timelapse.

## Goals

- One **Dehaze** slider (0..100) in *Presence*, `--dev-dehaze` on the command line, saved in presets and sidecars.
- 55 looks like the prototype video the user approved; 100 stays usable (no cyan or black sky).
- The same picture on CPU and GPU, and in the preview and the export.

**Non-goals:** negative values, keyframes, a dehaze per mask layer, import of `crs:Dehaze`, removing light
pollution gradients completely.

## Approaches

1. **CPU step before the rest of develop (chosen).** One implementation for both backends; the haze map is small, so
   it is cheap.
2. A pass in `develop_and_mask.wgsl`. Two implementations to keep equal, and little time to win.
3. A slider that combines Clarity, Blacks and Contrast. No estimate of the haze, so ground and sky change alike.

## Method

Haze model: `image = scene * (1 - v) + A * v`, solved for the scene.

1. Average the frame to a grid with a short edge of 252 cells, whatever the resolution; a 5x5 median removes stars.
2. Haze colour `A`: mean colour of the brightest 1% of the blurred grid.
3. Haze amount: smallest channel of `grid / A`, its local minimum, then an edge-preserving (guided) filter.
4. `v = strength * amount`, interpolated to full size and removed from every pixel. A second grid (short edge 1008)
   holds the light in the weakest channel and limits the amount; without it the haze of the sky reached over ridges
   and left a black rim on them at 100%. Up to 55 the
   strength equals the slider; from there it rises to 0.85 at 100, because removing all of the estimate leaves the
   weakest channel without light. Over the same range up to half of the original colour is mixed back in, which
   keeps the sky from turning cyan. (Moving `A` towards grey was tried first and turned `tests/TL01` green.)

`A` is measured per frame. Smoothing it over time raised the flicker in the prototype (green 0.73% against 0.64%
RMS; 0.50% without dehaze), because a change of brightness then no longer cancels in `grid / A`.

## Rules for the code

- Dehaze runs once per frame: a GPU failure that falls back to the CPU must not apply it again.
- The blurred planes of Texture, Clarity and Deblur are built from the dehazed picture.
- 0 leaves the picture bit-identical.
