//! Static k-d tree for Euclidean range and nearest-neighbor queries.

const LEAF_SIZE: usize = 8;

enum Node {
    Leaf {
        start: usize,
        end: usize,
    },
    Split {
        axis: usize,
        split: f64,
        left: usize,
        right: usize,
    },
}

/// Static k-d tree storing `D`-dimensional points and an index permutation.
pub struct KdTree<const D: usize> {
    points: Vec<[f64; D]>,
    indices: Vec<usize>,
    nodes: Vec<Node>,
}

impl<const D: usize> KdTree<D> {
    pub fn new(points: Vec<[f64; D]>) -> Self {
        let n = points.len();
        let mut indices: Vec<usize> = (0..n).collect();
        let mut nodes = Vec::new();
        if n > 0 {
            nodes.push(Node::Leaf { start: 0, end: n });
            let mut stack = vec![(0usize, 0usize, n)];
            while let Some((node_idx, start, end)) = stack.pop() {
                if D == 0 || end - start <= LEAF_SIZE {
                    continue;
                }
                let mut min_b = points[indices[start]];
                let mut max_b = min_b;
                for point in indices[start + 1..end].iter().map(|&i| &points[i]) {
                    for ((lo, hi), &coord) in
                        min_b.iter_mut().zip(max_b.iter_mut()).zip(point.iter())
                    {
                        if coord < *lo {
                            *lo = coord;
                        }
                        if coord > *hi {
                            *hi = coord;
                        }
                    }
                }
                let mut axis = 0usize;
                let mut widest = -1.0_f64;
                for (d, (&lo, &hi)) in min_b.iter().zip(max_b.iter()).enumerate() {
                    let span = hi - lo;
                    if span > widest {
                        widest = span;
                        axis = d;
                    }
                }
                if !(widest > 0.0 && widest.is_finite()) {
                    continue;
                }
                let mid_offset = (end - start) / 2;
                let mid = start + mid_offset;
                indices[start..end]
                    .select_nth_unstable_by(mid_offset, |&a, &b| {
                        points[a][axis].total_cmp(&points[b][axis])
                    });
                let split = points[indices[mid]][axis];
                if !split.is_finite() {
                    continue;
                }
                let left = nodes.len();
                nodes.push(Node::Leaf { start, end: mid });
                let right = nodes.len();
                nodes.push(Node::Leaf { start: mid, end });
                nodes[node_idx] = Node::Split {
                    axis,
                    split,
                    left,
                    right,
                };
                stack.push((right, mid, end));
                stack.push((left, start, mid));
            }
        }
        Self {
            points,
            indices,
            nodes,
        }
    }

    /// Indices of all points with Euclidean distance `<= r` from `p`, sorted ascending.
    pub fn within(&self, p: &[f64; D], r: f64) -> Vec<usize> {
        let mut out = Vec::new();
        if self.nodes.is_empty() || r < 0.0 || r.is_nan() {
            return out;
        }
        let r_sq = r * r;
        let mut stack = vec![0usize];
        while let Some(node_idx) = stack.pop() {
            match self.nodes[node_idx] {
                Node::Leaf { start, end } => {
                    for &idx in &self.indices[start..end] {
                        if dist_sq(&self.points[idx], p) <= r_sq {
                            out.push(idx);
                        }
                    }
                }
                Node::Split {
                    axis,
                    split,
                    left,
                    right,
                } => {
                    let diff = p[axis] - split;
                    if diff <= 0.0 {
                        if diff * diff <= r_sq {
                            stack.push(right);
                        }
                        stack.push(left);
                    } else {
                        if diff * diff <= r_sq {
                            stack.push(left);
                        }
                        stack.push(right);
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Nearest point with distance `<= max_dist`: `(index, distance)`. Ties: lowest index.
    pub fn nearest(&self, p: &[f64; D], max_dist: f64) -> Option<(usize, f64)> {
        if self.nodes.is_empty() || max_dist < 0.0 || max_dist.is_nan() {
            return None;
        }
        let mut best_sq = max_dist * max_dist;
        let mut best_idx: Option<usize> = None;
        let mut stack = vec![(0usize, 0.0_f64)];
        while let Some((node_idx, min_sq)) = stack.pop() {
            if min_sq > best_sq {
                continue;
            }
            match self.nodes[node_idx] {
                Node::Leaf { start, end } => {
                    for &idx in &self.indices[start..end] {
                        let d_sq = dist_sq(&self.points[idx], p);
                        let is_better = match best_idx {
                            None => d_sq <= best_sq,
                            Some(b) => d_sq < best_sq || (d_sq == best_sq && idx < b),
                        };
                        if is_better {
                            best_sq = d_sq;
                            best_idx = Some(idx);
                        }
                    }
                }
                Node::Split {
                    axis,
                    split,
                    left,
                    right,
                } => {
                    let diff = p[axis] - split;
                    let diff_sq = diff * diff;
                    let (near, far) = if diff <= 0.0 {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    if diff_sq <= best_sq {
                        stack.push((far, diff_sq));
                    }
                    stack.push((near, 0.0));
                }
            }
        }
        best_idx.map(|idx| (idx, best_sq.sqrt()))
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

#[inline]
fn dist_sq<const D: usize>(a: &[f64; D], b: &[f64; D]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| {
            let diff = x - y;
            diff * diff
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        }

        fn next_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }
    }

    fn random_points(seed: u64, n: usize) -> Vec<[f64; 4]> {
        let mut rng = SplitMix64(seed);
        (0..n)
            .map(|_| {
                [
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                ]
            })
            .collect()
    }

    #[test]
    fn within_matches_brute_force() {
        let pts = random_points(1, 2000);
        let queries = random_points(2, 50);
        let tree = KdTree::new(pts.clone());
        for r in [0.025, 0.3] {
            let r_sq = r * r;
            for q in &queries {
                let got = tree.within(q, r);
                let expected: Vec<usize> = pts
                    .iter()
                    .enumerate()
                    .filter_map(|(i, pt)| (dist_sq(pt, q) <= r_sq).then_some(i))
                    .collect();
                assert_eq!(got, expected);
            }
        }
    }

    #[test]
    fn nearest_matches_brute_force() {
        let pts = random_points(3, 2000);
        let queries = random_points(4, 50);
        let tree = KdTree::new(pts.clone());
        for max_dist in [0.05, 0.25, f64::INFINITY] {
            let max_sq = max_dist * max_dist;
            for q in &queries {
                let got = tree.nearest(q, max_dist);
                let mut best: Option<(usize, f64)> = None;
                for (i, pt) in pts.iter().enumerate() {
                    let d_sq = dist_sq(pt, q);
                    let better = match best {
                        None => d_sq <= max_sq,
                        Some((bi, bd)) => d_sq < bd || (d_sq == bd && i < bi),
                    };
                    if better {
                        best = Some((i, d_sq));
                    }
                }
                let expected = best.map(|(i, d_sq)| (i, d_sq.sqrt()));
                assert_eq!(got, expected);
            }
        }

        let tie_pts = vec![[0.5, 0.5], [1.0, 0.0], [0.0, 1.0], [0.5, 0.5]];
        let tie_tree = KdTree::new(tie_pts);
        assert_eq!(tie_tree.nearest(&[0.5, 0.5], 1.0), Some((0, 0.0)));
    }

    #[test]
    fn empty_tree() {
        let tree: KdTree<3> = KdTree::new(Vec::new());
        assert_eq!(tree.len(), 0);
        assert!(tree.is_empty());
        assert!(tree.within(&[0.0, 0.0, 0.0], 10.0).is_empty());
        assert_eq!(tree.nearest(&[0.0, 0.0, 0.0], 10.0), None);
    }
}
