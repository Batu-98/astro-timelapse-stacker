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
