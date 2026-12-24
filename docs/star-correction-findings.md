# Star correction: findings from the test phase

**Date:** 2026-12-24 | **Status:** throwaway tests finished, design written, no product code
**Roadmap:** section 12, item 7 (own corner star correction close to BlurXTerminator)
**Design:** `docs/superpowers/specs/2026-12-24-star-correction-design.md` (approved 2026-12-24)

## Decisions

| Decision | Status |
| :--- | :--- |
| New method; nothing taken from the current star shape tool | Decided |
| No user data collection and no shared map library | Decided 2026-12-24 |
| Every sequence learns its own smear map | Decided 2026-12-24 |
| Faint stars and flicker: option 2, follow each star through the sequence | Decided and confirmed by a test, 2026-12-24 |

## Method

1. **Learn, once per sequence.** The frame is split into 18 x 12 regions. Bright, single, unclipped stars in each region are averaged into a picture of how a star is drawn there, per colour channel. The sharpest regions give the target shape, which is made round.
2. **Find.** Each region is searched for its own smeared shape, brightest first, subtracting what was found.
3. **Correct.** The smeared shape is subtracted and the round target is added with the same total light. Strength depends on smear, signal-to-noise (SNR) and neighbours.
4. **Protect.** The ground is untouched, and a corrected spot cannot fall clearly below the local sky.

It uses no AI model, plate solving or catalog. The Gaia catalog was used only to check results.

## Results on TL02

Test stack: frames 5590-5594. It was one of the six stacks the map was learned from; two unseen stacks gave nearly the same result (wings 0.14-0.16).
Light around bright corner stars, relative to each star's original centre (left / right corner):

| | Wings, 3-12 px | Centre, under 3 px |
| :--- | :---: | :---: |
| Uncorrected | 0.50 / 0.64 | 0.82 / 0.78 |
| Current tool, 0.8 | 0.37 / 0.41 | 0.62 / 0.58 |
| **New method** | **0.14 / 0.14** | **1.24 / 1.27** |
| BlurXTerminator, sharpen 0 | 0.07 / 0.09 | 1.02 / 0.89 |

- **Real stars kept:** of 261 peaks 3-22 px from the 93 brightest corrected stars, 2 vanished, one of them a catalog star.
- **New peaks above 5 sigma:** 160 of about 62,000. 85 of them sit on a detected star, so sharpened wing pieces cannot be ruled out there.
- **Ground pixels changed:** 0.
- **Speed (Python test code):** about 25 s per frame; learning 17-35 s per stack.

## Other nights

Same camera model, lens model and aperture (Z6 II, 24 mm f/1.4G at f/1.4). Each night learned from two stacks and was tested on a third, unseen one.

| Wing light, stars with smear above 35% | 7 Aug 2026 | 8 Aug 2026 |
| :--- | :---: | :---: |
| Uncorrected | 0.60 | 0.69 |
| With the TL02 map | 0.36 | 0.59 |
| **With the night's own map** | **0.12** | **0.11** |

- Two maps from one night differ by 2-4%; maps from different nights differ by 17-24%.
- Within TL02, maps about 350 frames apart still matched (9%, against 8% for adjacent stacks, in an earlier and noisier version of the map).
- The TL02 map put false second points beside some stars on 8 Aug. The night's own map did not.
- **Likely cause: focus. Not proven.** Exposure also differed (8, 10 and 13 s), and the two effects were not separated.

**Consequence:** a saved or shared map per lens is not reliable. An old map is at most a fallback for frames with too few stars, after a check that it fits.

## Known problems

1. **Faint stars are mostly not corrected.** Of about 14,200 stars in areas with smear above 20%, about 2,800 get more than half the correction. Mean strength there: 0.01 at SNR 5-8, 0.14 at 8-15, 0.58 at 15-40.
2. **Very bright stars flicker.** 9 of 225 change by more than 5% between frames, the worst by 10%. In two of the five worst, the measured brightness jumps as the star crosses the clipping limit (0.9). The other three are not explained.
3. **Medium corner stars flicker slightly more:** 1.9% to 2.5% (smear above 30%, SNR 15-40).
4. **Clipped stars** have their brightness and size estimated from the wings.

## Not tested

- Another lens, focal length or aperture; star trailing separately from lens smear
- Star colour before and after
- Flicker with windows that share fewer than 4 of 5 frames
- Frames with few stars, and long single-image stacks

## Design options

Shared by all options:

- The map is learned once at the start, from several moments of the sequence. A single photo learns from itself.
- The existing *Star shape correction* switch and strength slider stay; the method behind them changes.
- Hard limits (clipping, bright-star rule) become smooth transitions.

| | 1. Each frame alone | **2. Follow the stars (chosen)** | 3. Sky-wide filter for faint stars |
| :--- | :--- | :--- | :--- |
| How | The tested method with smooth limits | Each star is tracked; its light is averaged with earlier frames | Bright stars one by one; a fixed filter per region for the rest of the sky |
| Faint stars | Most streaks stay | Clearly more corrected | Most corrected |
| Flicker | Limited gain for faint stars | Expected low | Expected low, no decision per star |
| Cost | Half of the goal is missed | More code; preview can differ slightly from the export | More sky noise, texture may change |
| Single photo | Works | Works, without the tracking gain | Works |

The entries for options 2 and 3 are expectations, not measurements.

**Why option 2:** it addresses both open problems. Following a star over about 25 frames should halve its measurement noise with 5-frame stacks.
**Main risk:** passing clouds and stars that go behind trees.
**Fallback, not chosen:** measure the whole sequence first and correct in a second pass. Possibly the most stable, but every frame is processed twice.

## Test of option 2 (following the stars)

30 consecutive windows of TL02 (5 frames, stride 1). The last 10 were corrected twice with the same code: once from each frame alone (option 1) and once with tracking.

| | Uncorrected | 1. Each frame alone | 2. Tracked |
| :--- | :---: | :---: | :---: |
| Smeared stars corrected by more than half (of about 16,400) | - | 2,770 | **7,097** |
| Wing light, smear above 30%, SNR 8-15 | 0.26 | 0.23 | **0.00** |
| Wing light, smear above 30%, SNR 15-40 | 0.48 | 0.18 | **0.16** |
| Flicker, smear above 30%, SNR 8-15 | 3.0% | 4.1% | **3.0%** |
| Flicker, smear above 30%, SNR 15-40 | 1.9% | 3.4% | **1.9%** |
| Bright smeared stars (of 210) flickering above 5% | 0 | 1 | **0** |
| Worst bright smeared star | 3.9% | 12.0% | **3.9%** |

- **Flicker:** no added flicker, except a small rise for the faintest corner stars (SNR 5-8: 4.8% to 5.1%).
- **New peaks above 5 sigma:** 981 with tracking, 249 without. 81% of the 981 were already fainter peaks in the same frame, and 98% were found in five earlier stacks that share no frames with it (7% for random spots). That check cannot rule out wing pieces, which repeat in every frame.
- **Smooth limits alone did not remove the flicker.** Tracking did.

## Speed of the Rust code

Measured on 2026-12-24 on one TL02 stack (24 MP, 40,700 stars), Core i5-14600K, median of three runs: **1.70 s per frame**
(prepare 0.11 s, find and measure 1.18 s, correct 0.42 s). Learning a map from one stack takes about 0.5 s. The goal was 5 s.
The result matches the test script: 99.8% of its stars above SNR 8 are found, their light differs by 0.9% (median), and with
the same input no corrected sky pixel differs by more than half a noise unit.

**Still open after the test of option 2**

1. **Slow start:** the number of well corrected stars grows from 2,757 in the first window to 6,424 in the 20th. Uncorrected, stars would visibly sharpen at the start of a video.
2. **Wing pieces of the brightest corner stars** can still become small false points: 81 corrected neighbours near 50 such stars, where about 67 are expected.
3. **Clouds and stars passing behind trees** were not tested; brightness changed only about 4% here.
4. **Moderately smeared areas** (20-30%) are corrected to about 60% by design.

## Files

Local only, git-ignored: `test_output/star_correction/` (pictures, flicker clips, `other_nights/`, `tracking/`) and `spike_scripts/` inside it (test scripts, maps, masks).
