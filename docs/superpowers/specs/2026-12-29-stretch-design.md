# Stretch

**Date:** 2026-12-29. **Status:** approved in chat and built, together with the stacking fix below.

## Intent

A stack of 3 or 5 frames has less noise than one frame (about 1.7 and 2.2 times less random noise, or 0.8 and 1.2
stops). Stretch turns that into a picture: it opens the faint sky without clipping the stars, in a simple way and
without new flicker in a timelapse.

## Goals

- A small **Stretch** group in Develop: **Amount** (0..100), **Sky black** and an **Auto** button.
- One fixed curve for the whole sequence.
- Star and Milky Way colours survive the stretch.
- The same picture on CPU and GPU, and in the preview and the export.
- Command line options, presets and sidecars, like the other Develop settings.

**Non-goals:** a stretch per mask layer, a choice of curve families, an S-curve inside Stretch (Contrast and the tone
curve do that afterwards).

**Must not happen:** a curve that is measured again on every frame. A cloud, the Moon or an aircraft would then
change the curve and real changes of brightness would disappear.

## Approaches

1. **One fixed curve, filled in once by Auto (chosen).** Simple and predictable; adds no flicker of its own.
2. Automatic stretch per frame, as in PixInsight. It holds the sky at one level, so a calm night does not flicker
   (0.01% in the prototype), but moonrise and clouds are evened out as well. Behaviour under clouds was not tested.
3. Automatic stretch per frame, smoothed over time. Follows a twilight, but needs a second pass over the stacks and
   can still pump when clouds pass.

## Method

1. Subtract the sky black level `b` from all channels.
2. Luminance `L` goes through an arcsinh curve; all three channels are multiplied by the same `new L / L`. A pixel
   whose strongest channel would pass 1 is scaled back as a whole, so it keeps its colour.
3. Order: stack, astro tools, dehaze, **stretch**, the rest of Develop, mask layers.

**Why the black level is limited.** Subtracting `b` from a sky of level `s` multiplies its relative flicker by
`s / (s - b)`. The limit has to follow the *darkest* part of the sky, not its median: in TL02 the vignetted corners
have 0.31 of the median, so half of the median already turned 7% of the sky black, with coloured rims. Sky black goes
up to 0.8 of the darkest sky tile (a grid of 8 x 12); Auto uses 0.5. Three values are stored: `stretch` (0..100),
`sky_black` (0..80, percent) and `sky_level` (linear, the darkest sky that Auto measured).

**Auto** measures the sky (inside the sky mask, if there is one) of the previewed stack once, after dehaze, because
dehaze takes away part of the sky level too. It writes plain numbers into the settings; the export never measures.
When Dehaze changes afterwards, the app measures `sky_level` again, on the stack on screen or on the next one; an old
level would turn dark sky black. `sky_level` belongs to one sequence and is cleared for a new folder without a
sidecar. Without a sky mask the ground counts as sky, the level is near 0 and Sky black does little; Auto says so.

**Anti-flicker** works on the input frames before stacking, so stretch receives corrected frames. When Stretch is on
and Anti-Flicker is off, the program shows a hint.

## Prototype results

`tests/TL02`, 5-frame stacks, sky lifted from 29 to 76 (of 255). Flicker is the RMS of the sky median against a local
parabola over 9 frames; noise is per pixel, in levels of 255.

| | Flicker, stack as it is now | Flicker, stack fixed (20 frames) | Noise | Sky turned black |
| :--- | :---: | :---: | :---: | :---: |
| No stretch | 0.29% | 0.04% | 1.3 | 0% |
| Stretch, black 0 | 0.23% | 0.03% | 2.6 | 0% |
| Stretch, black 0.5 x darkest (Auto) | 0.27% | 0.03% | 3.1 | 0% |
| Stretch, black 0.8 x darkest | 0.30% | 0.04% | 3.5 | 0.2% |
| Stretch, black 0.5 x median | 0.46% | 0.06% | 4.8 | 7% |
| Stretch, black 0.8 x median | 1.2-1.3% | 0.15% | 4.8 | 27% |

A stretched 5-frame stack (3.1) has about the noise of a single frame without stretch (2.9). Flat frames would remove
the vignetting and allow a higher black level.

## Needed first: brightness of a stack

A stack is matched to the sky median of its *reference frame*, so it keeps the flicker of that one frame plus the
error of the median estimate. A window of 5 frames flickers 0.40% (linear sky mean) where the plain average of the
same frames flickers 0.04%. Anti-Flicker lowered it only to 0.32%.

Trial fix in a throwaway copy, CPU and GPU: match every frame, the reference included, to the *mean* of the medians of
the window. The offsets then add up to zero, so the errors cancel: 0.054%. To check when it is built: twilight ramps,
satellite rejection, the meteor scan (it compares frames with the stack) and `Reference` ground mode. Single image
runs stay matched to the reference: one picture has no flicker.

## Results of the finished program

TL02, 20 stacks of 5 frames, sRGB output: sky 29 to 77 (of 255), flicker of the sky median 0.29% before both changes and
0.033% with Stretch (0.035% with Dehaze 55 as well), no sky turned black, about 45 ms more per frame. The satellite
rejection and the meteor layers found did not change. Not tested: a night with passing clouds.

An exposure step inside a window now becomes a short ramp in the sky. With `Reference` ground mode the ground keeps the
level of its own frame, so sky and ground differ for the length of the window there.

## Rules for the code

- Stretch runs once per frame: a GPU failure that falls back to the CPU must not apply it again.
- Amount 0 with Sky black 0 leaves the picture bit-identical.

## Left for later: twilight transitions

Decided with the user on 2026-12-29: the first version is for **night only**. In a sequence with a sunset or sunrise,
values chosen for the night are too strong for the bright frames. If this turns out to be needed, Amount and Sky black
join the existing develop keyframes (which already carry exposure, white balance, tint and the master curve) and move
smoothly between frames. Until then, keep both values as plain numbers in the Develop settings so that this can be
added without a change of format.
