# What the meteor scan finds

Measured with `crates/tlstack-core/tests/meteor_real.rs` on the local sequences `tests/TL01` (dark sky, many satellites) and
`tests/TL02` (trees, moving clouds, meteors), medium sensitivity, with the mask of *Find sky*.

## Before (v0.7.1)

Streaks drawn into real photos, 24 in each of two frames. The brightness is that of the brightest point in units of the noise of
one pixel; a streak fades to nothing at both ends.

| Brightness | Found | Labelled *Meteor* | Median share of the length |
|---:|---:|---:|---:|
| 4 | 0 of 12 | 0 | - |
| 8 | 3 of 12 | 3 | 0.35 |
| 16 | 9 of 12 | 9 | 0.68 |
| 32 | 11 of 12 | 11 | 0.80 |

Real trails:

- **Meteors of TL02:** all five are found and labelled right (SHZ_5590, 5591, 5872, two in 5604), without their faint ends.
- **Clouds of TL02:** taken for trails in the first and last frame of a sequence, where all neighbours are on one side. In five
  such frames: 8 trails labelled *Meteor* and 9 labelled satellite or aircraft. With neighbours on both sides the same clouds
  are not found.
- **Satellite of TL01:** one satellite in DSC_0009, 0011 and 0012 is called a meteor in two of the three.
- **Trees of TL02:** a few short trails labelled satellite or aircraft at the edge of the mask, none labelled *Meteor*.

## After (branch `feat/keep-meteors`)

The same streaks. The share of streaks found is the same; those that are found are now whole.

| Brightness | Found | Labelled *Meteor* | Median share of the length | Before |
|---:|---:|---:|---:|---:|
| 4 | 0 of 12 | 0 | - | - |
| 8 | 3 of 12 | 3 | 0.89 | 0.35 |
| 16 | 9 of 12 | 9 | 0.95 | 0.68 |
| 32 | 11 of 12 | 11 | 0.97 | 0.80 |

Trails labelled *Meteor* in 95 photos, both versions with the mask of *Find sky*:

| Photos | Before | After |
|---|---:|---:|
| TL01, DSC_0006-0025 | 5 | 1 |
| TL02, SHZ_5271-5295 | 9 | 0 |
| TL02, SHZ_5590-5614 | 7 | 4 |
| TL02, SHZ_5865-5889 | 10 | 2 |

- **All five known meteors of TL02** are found and labelled right, and none of the seven known clouds is found.
- **DSC_0025** holds a trail that is not in the frames before it. It is the last photo, so it may also be a satellite.
- **SHZ_5865** is the one false meteor left: a tree top that the mask does not cover, in the first photo of its stretch, which has
  neighbours on one side only.
- **The satellite of TL01** is labelled *Sat?* in all three photos. One satellite or aircraft trail of TL01 has no partner in the
  neighbour photos (DSC_0006); its faint continuation is in DSC_0007, so the label is right.
- **Still missed:** streaks of 80 px unless they are very bright, and most streaks below 8 times the noise. *High* was not measured.
- **Time** per photo, four scans at once: 0.7 s on TL02 (before 1.2 to 2.1 s), 2.7 s on TL01 with its many satellites (before 2.9 to
  4.4 s).

`survey` in `meteor_real.rs` prints every trail of a range of photos: `TLSTACK_SURVEY=TL02:5271-5295`.
