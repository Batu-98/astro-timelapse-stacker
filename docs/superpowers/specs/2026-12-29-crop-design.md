# Crop

**Date:** 2026-12-29. **Status:** approved in chat (fixed crop, applied last).

## Intent

Frame the picture in the program and see the result, instead of cropping the frames or the video in another program.
Today only the video can be cropped, always around its centre, and only to change its aspect ratio.

## Goals

- One crop for the whole sequence, set on the preview, with an optional locked aspect ratio.
- The same crop in every output: image sequence, single image, FITS, video and meteor layers.
- Moving the crop never changes colours, stacking or alignment.

**Non-goals:** a crop that moves over time, straightening (free rotation), import of the Lightroom crop, faster
processing of cropped frames.

## Approaches

1. **Crop last, before the watermark (chosen).** One implementation for all outputs. Dehaze, Texture, Clarity and the
   mask layers see the whole frame, so they do not depend on the crop. The pixels cut away are still processed.
2. Crop after stacking, before develop. Faster for small crops, but colour and contrast change with the crop, because
   Dehaze measures the frame and Texture and Clarity scale with its size.
3. Crop frames in the program and the video in FFmpeg. Two implementations, and the watermark of the video is cut.

## What the user sees

In the Develop card, between *Enable adjustments* / *Reset all* and *White balance*:

```
Crop
[ Crop ]  [ Reset ]            4000 x 2250 px
Aspect   Free | Original | 16:9 | 9:16 | 4:5 | 1:1    [ swap ]
```

- **Crop** (or `C`) opens the tool. The preview shows the whole frame, dark outside the crop, with thirds lines, four
  corner handles and four edge handles. Dragging inside moves the crop. It cannot leave the frame.
- The aspect row shows while the tool is open. Choosing a ratio fits the largest crop of that ratio around the
  current centre. *Swap* turns the ratio between landscape and portrait.
- **Done**, `Enter` or `C` closes the tool and keeps the crop. `Esc` goes back to the crop from before it was opened.
- With the tool closed the preview shows only the cropped picture, with the watermark in its place. Fit, 1:1 and the
  zoom percentage refer to the cropped picture.
- **Reset** removes the crop. *Enable adjustments* and *Reset all* do not touch it.
- The video output shows a note when its aspect ratio differs from that of the crop: the video will be cut again
  (*Crop*) or get bars (*Fit*). The output size shown there is the one after the crop.

## Data

- A rectangle in fractions of the sensor frame (before rotate and flip), like the mask layers, so the crop stays on
  the same part of the picture when it is turned. Next to it, the chosen aspect ratio. No crop is the default.
- Saved in the sidecar as a new element. Older versions skip elements they do not know, so the sidecar version stays 1.
  Not saved in presets, because it belongs to one sequence.
- A newly opened folder without a sidecar starts without a crop.
- Damaged values in a sidecar (not finite, outside the frame, empty) are brought into the frame or ignored.

## Command line

- `--crop 16:9` takes the largest centred crop of that ratio; `--crop X,Y,W,H` is in pixels of the turned frame;
  `--crop none` ignores the crop in the sidecar.
- `--save-sidecar` saves it too.

## Rules for the code

- Order: stack, astro, develop and masks, orientation, **crop**, watermark, write.
- One function turns the fractions into pixels, and preview, export, video and meteor layers all use it. Width and
  height are even, so that the video is not rescaled by one pixel. The smallest crop is 64 x 64 px.
- Without a crop every output is bit-identical to today, and no frame is copied for it.
- The video writer is opened with the cropped size.
- FITS: the reference pixel of the plate solution moves with the crop.
- Meteor detection still searches the whole frame. Layers are cut to the crop and those outside are left out; the
  canvas has the cropped size.
- Dragging the crop does not recompute the picture; only the overlay is redrawn.
- Mask painting, layer handles, the star overlay and the split view keep working on a cropped preview, at the right
  place in the frame. While the crop tool is open they do not react to the pointer.

## Tests

- Fractions to pixels: all eight orientations, odd frame sizes, edges, smallest crop.
- Export with a crop equals the same part of the export without one, before the watermark; no crop is bit-identical.
- Watermark position, video size, meteor layer offsets and the sky position of a FITS pixel after a crop.
- Sidecar round trip, a sidecar without a crop, damaged values, and that a preset does not carry a crop.
- Handles with locked and free ratio, at the edges of the frame; `Esc` restores; a mask stroke on a cropped preview
  lands at the right place.
- By eye: a cropped sequence and video of `tests/TL02`.

## Left to the builder

Look of the handles and the shade, icons, texts, and names in the code.
