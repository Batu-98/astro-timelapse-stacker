# Star correction: put smeared light back into the star

Status: approved by the user on 2026-12-24. Test results: `docs/star-correction-findings.md`.

## Intent

Wide lenses smear stars towards the edges and corners. The current *Star shape correction* only squeezes the core; the
faint wings stay, and the star loses light. The new method returns the wing light to the star, for users without
BlurXTerminator (roadmap section 12, item 7).

**Asked for by the user:** a new method that takes nothing from the current one; no plate solving in the workflow; no
user data collection; every sequence learns its own map; stars are followed through the sequence.

**Goals**
- Bad stars, faint ones included, become round points with the same total light.
- No visible flicker added to a video, and no change at the start of it.
- Works without a catalog, a licence or a GPU.

**Not goals**
- Sharpening good stars, nebulae or the ground. Matching BlurXTerminator exactly.
- Saving maps between sequences, sharing maps, AI models.

**It has failed if** it invents stars, leaves dark holes, touches the ground, or makes stars pulse.

## Approaches

- *Picked:* **follow each star through the sequence** and use its averaged light. In the test it corrected 7,097 smeared
  stars by more than half, against 2,770 from single frames, and added almost no flicker. Cost: more code, and extra
  stacks at the start.
- Each frame alone: simpler, but most faint stars stay smeared, and flicker in the corners rises (1.9% to 3.4%).
- A fixed filter per region for the faint sky: no decision per star, but more sky noise. Not tested.
- Two full passes over the sequence: every frame processed twice. Kept as a fallback.

## Design

### What the user sees

```
Star shape correction   [ on ]
  Strength       ────────●─  1.00
i  Learns the lens smear from this sequence first (adds a short step at the start).
```

- Same switch and *Strength* slider. The *Elongation threshold* slider goes away; old presets that contain it still load.
- *Strength* mixes the original and the corrected frame. Default 1.0; presets keep their saved value.
- The current squeeze code is removed.
- The log says how many stars were corrected, or why nothing was done.
- With BlurXTerminator on, this tool is skipped with a message, because BlurXTerminator already corrects star shapes.

### Before the first frame

1. **Learn the map** from up to 6 stacks spread over the sequence. 18 x 12 regions, brightness plus R, G and B. A region
   with too few good stars uses the nearest one that has enough.
2. **Prepare the tracks** from 5 stacks at the start that share no frames, so the first frame already has a full history.
   Short sequences use what they have.

Starless (daytime) windows are not used for either. If there are too few stars for a map, the tool switches itself off and
says so. It never uses a poor map silently.

### For every frame

It runs on the linear stack, straight after stacking and before the other star tools. The map is learned at the same point.

1. **Find** stars with each region's own smeared shape, brightest first, subtracting what was found.
2. **Measure** core and wing light per colour. The light of a very bright or clipped star is counted instead, as it is seen; the round star is made as bright as needed to look the same after clipping (changed 2026-12-24: the first version estimated it from the wings, which changed the colour). Areas larger than a star, such as the Moon, are left alone.
3. **Follow:** match stars to the tracks and update a running average over about 25 frames' worth of windows. A local
   brightness factor follows clouds and twilight. A star missing for a few windows fades out instead of switching off.
4. **Correct:** subtract the smeared shape, add the round target with the same light. Strength depends on the smear, the
   averaged signal-to-noise and nearby stars.
5. **Protect:** ground untouched, fade-out near the ridge, never clearly darker than the local sky.

Every limit is a smooth transition. An object seen in only one or two windows (plane, satellite) is not corrected.

**Pieces of a bright star's wings** must not become stars. A faint track that keeps a fixed place on the wing of a much
brighter star is given to that star.

### Single image

Learns from the finished image and corrects it without tracking. A long stack is already clean, so faint stars are
measured well there.

### Preview

- The fast preview is a reduced picture, and smears cannot be corrected on it. The correction therefore runs once on the
  full-size preview stack, and the reduced picture is made from the result.
- *Strength* then only mixes two ready pictures, so the slider stays quick.
- The preview learns from its own stack and has no history. It shows fewer corrected faint stars than the export, and the
  info text says so.

## Acceptance

Measured on real frames, against the uncorrected stack:

| Check | Limit |
| :--- | :--- |
| Wing light, smear above 30%, SNR 15 and up (TL02, 7 and 8 Aug) | at most 0.20 |
| Total light of corrected stars | within 5% |
| Added flicker, per brightness group | at most 0.3 percentage points |
| Bright smeared stars flickering above 5% | none that did not before |
| Number of well corrected stars, first window against 20th | within 10% |
| New points not confirmed in independent stacks | under 3% |
| Corrected neighbours of the brightest corner stars | no more than expected from the surroundings |
| Ground pixels changed | 0 |
| Passing cloud, and stars going behind a tree | no pulsing, no leftover points |
| Star colour before and after | no visible shift |
| One other lens or aperture (frames from the user's archive) | wings clearly reduced, no artefacts |

**Speed goal:** at most 5 s per 24 MP frame on the CPU. The Python test needed about 20-30 s; the Rust speed is not known.
It is measured early in the work. If it stays above 10 s, the work stops and the options come back to the user.

Automatic tests use synthetic skies with a known smear, so the right answer is known: light kept, no new stars, ground
untouched, steady strength from frame to frame, and a clean switch-off with too few stars.

## Order of work

1. Map learning and finder, checked against the Python results; speed measured.
2. Correction of a single frame, with single image and preview.
3. Tracking, warm-up, clouds and trees.
4. Remove the old tool; settings, texts, README, changelog, roadmap.

## Left to the builder

Module layout, exact constants (start from the test scripts), threading, and how extra stacks reuse the existing
stacking code. The method is written from published techniques and our own measurements, not from RC Astro's software.
