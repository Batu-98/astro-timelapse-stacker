//! Which stacks the correction looks at before the first output frame.

/// Stacks wanted for the smear map, and how many places to try for them.
pub(crate) const LEARN_STACKS: usize = 6;
const LEARN_TRIES: usize = 18;

/// Ranges of frames to learn from, spread over the sequence. They share no frames. The first
/// few cover the sequence roughly, the later ones fill the gaps.
pub(crate) fn learning_ranges(frames: usize, window: usize) -> Vec<(usize, usize)> {
    let window = window.clamp(1, frames.max(1));
    let tries = (frames / window).min(LEARN_TRIES);
    let free = frames - window * usize::from(frames > 0);
    let start = |k: usize| if tries > 1 { k * free / (tries - 1) } else { free / 2 };
    let step = tries.div_ceil(LEARN_STACKS).max(1);
    // The middle one of every `step` places first.
    let order = (0..step).map(|i| (i + step / 2) % step);
    order.flat_map(|first| (first..tries).step_by(step)).map(|k| (start(k), start(k) + window)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learning_ranges_do_not_overlap() {
        assert_eq!(learning_ranges(3, 5), [(0, 3)], "a short sequence is one range");
        for frames in [5, 7, 30, 97, 649] {
            let mut ranges = learning_ranges(frames, 5);
            assert_eq!(ranges.len(), (frames / 5).min(18), "{frames} frames");
            // Early, middle and late frames are among the first ones tried.
            if frames >= 90 {
                let third = |r: &(usize, usize)| r.0 * 3 / frames;
                let first: Vec<usize> = ranges[..LEARN_STACKS].iter().map(third).collect();
                assert!((0..3).all(|t| first.iter().filter(|f| **f == t).count() == 2), "{first:?}");
            }
            ranges.sort();
            assert!(ranges.iter().all(|(a, b)| b - a == 5 && *b <= frames));
            assert!(ranges.windows(2).all(|p| p[0].1 <= p[1].0), "{ranges:?}");
        }
        assert_eq!(learning_ranges(4, 1).len(), 4);
    }
}
