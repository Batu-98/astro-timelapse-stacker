//! Geometric four-star "quad" hash codes and local maxima selection on the unit sphere.
//!
//! A quad takes the two most distant stars `A` and `B`, projects all four stars onto the
//! gnomonic tangent plane centered at the `A`-`B` midpoint, and applies the similarity
//! transform mapping `A -> 0` and `B -> 1`. The complex coordinates of `C` and `D` form a
//! rotation- and scale-invariant 4-element code.
//!
//! Credits the geometric hashing method to astrometry.net (Lang et al. 2010) and tetra3
//! (Apache-2.0); implemented fresh for `tlstack-core`.

use crate::kdtree::KdTree;

pub const INNER_STARS: usize = 3;

pub const QUAD_BANDS_DEG: [(f64, f64); 6] = [
    (3.2, 5.1),
    (5.1, 8.2),
    (8.2, 13.1),
    (13.1, 21.0),
    (21.0, 33.6),
    (33.6, 53.7),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadBand {
    pub low: f64,
    pub high: f64,
}

impl QuadBand {
    pub fn radius(&self) -> f64 {
        self.high / 4.0
    }
}

pub fn quad_bands() -> [QuadBand; 6] {
    QUAD_BANDS_DEG.map(|(lo, hi)| QuadBand {
        low: lo.to_radians(),
        high: hi.to_radians(),
    })
}

pub fn chord(angle: f64) -> f64 {
    2.0 * (angle / 2.0).sin()
}

/// Indices of stars that have the lowest `rank` within angular `radius`, stably sorted by `rank`.
pub fn local_maxima(vectors: &[[f64; 3]], rank: &[usize], radius: f64) -> Vec<usize> {
    if vectors.is_empty() || rank.len() < vectors.len() {
        return Vec::new();
    }
    let tree = KdTree::new(vectors.to_vec());
    let r = chord(radius);
    let mut kept = Vec::new();
    for (i, v) in vectors.iter().enumerate() {
        let ri = rank[i];
        if tree
            .within(v, r)
            .into_iter()
            .all(|other| rank[other] >= ri)
        {
            kept.push(i);
        }
    }
    kept.sort_by_key(|&i| rank[i]);
    kept
}

/// Compute the canonical 4-element quad code and star index permutation `[a, b, c, d]`.
pub fn quad_code(v: &[[f64; 3]; 4]) -> Option<([f64; 4], [usize; 4])> {
    if v.iter().flatten().any(|x| !x.is_finite()) {
        return None;
    }
    let mut a = 0usize;
    let mut b = 1usize;
    let mut min_dot = f64::INFINITY;
    for i in 0..4 {
        for j in 0..4 {
            let val = if i == j { 2.0 } else { dot(v[i], v[j]) };
            if val < min_dot {
                min_dot = val;
                a = i;
                b = j;
            }
        }
    }

    if a == b {
        return None;
    }
    let mut others = [0usize; 2];
    let mut oi = 0usize;
    for k in 0..4 {
        if k != a && k != b {
            others[oi] = k;
            oi += 1;
        }
    }
    let mut c = others[0];
    let mut d = others[1];

    let center = normalize(add(v[a], v[b]))?;
    for &vk in v {
        if dot(vk, center) <= 0.0 {
            return None;
        }
    }

    let helper = if center[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let east = normalize(cross(helper, center))?;
    let north = cross(center, east);

    let mut z = [Complex::new(0.0, 0.0); 4];
    for k in 0..4 {
        let s = dot(v[k], center);
        let p = scale(v[k], 1.0 / s);
        z[k] = Complex::new(dot(p, east), dot(p, north));
    }

    let span = z[b].sub(z[a]);
    if span.abs() < 1e-12 {
        return None;
    }

    let mut w = [Complex::new(0.0, 0.0); 4];
    for k in 0..4 {
        w[k] = z[k].sub(z[a]).div(span);
    }

    let half = Complex::new(0.5, 0.0);
    if w[c].sub(half).abs() > 0.5 || w[d].sub(half).abs() > 0.5 {
        return None;
    }

    if w[c].re + w[d].re > 1.0 {
        std::mem::swap(&mut a, &mut b);
        for wk in &mut w {
            *wk = Complex::new(1.0 - wk.re, -wk.im);
        }
    }
    if w[c].re > w[d].re {
        std::mem::swap(&mut c, &mut d);
    }

    Some(([w[c].re, w[c].im, w[d].re, w[d].im], [a, b, c, d]))
}

#[derive(Clone, Debug, Default)]
pub struct Quads {
    pub stars: Vec<[u32; 4]>,
    pub codes: Vec<[f64; 4]>,
    pub arcs: Vec<f64>,
}

/// Build quads from the stars listed in `pattern` whose anchor separation falls in `band`.
pub fn build_quads(
    vectors: &[[f64; 3]],
    pattern: &[usize],
    band: &QuadBand,
    allowed: Option<&[bool]>,
    limit: Option<usize>,
) -> Quads {
    let mut out = Quads::default();
    if pattern.len() < 4 || limit == Some(0) || pattern.iter().any(|&i| i >= vectors.len()) {
        return out;
    }

    let points: Vec<[f64; 3]> = pattern.iter().map(|&idx| vectors[idx]).collect();
    let tree = KdTree::new(points.clone());
    let max_chord = chord(band.high);

    let mut pairs = Vec::new();
    for (i, pi) in points.iter().enumerate() {
        for j in tree.within(pi, max_chord) {
            if j <= i {
                continue;
            }
            let dist = chord_dist(*pi, points[j]);
            let arc = 2.0 * (dist / 2.0).clamp(-1.0, 1.0).asin();
            if arc >= band.low {
                pairs.push((i, j));
            }
        }
    }
    pairs.sort_unstable_by_key(|&(i, j)| (i + j, i));

    for (first, second) in pairs {
        if let Some(allow) = allowed {
            let ok_first = allow.get(pattern[first]).copied().unwrap_or(false);
            let ok_second = allow.get(pattern[second]).copied().unwrap_or(false);
            if !(ok_first && ok_second) {
                continue;
            }
        }
        let Some(middle) = normalize(add(points[first], points[second])) else {
            continue;
        };
        let half = dot(points[first], middle).clamp(-1.0, 1.0).acos();
        let inside: Vec<usize> = tree
            .within(&middle, chord(half))
            .into_iter()
            .filter(|&k| k != first && k != second)
            .take(INNER_STARS)
            .collect();

        for p in 0..inside.len() {
            for q in (p + 1)..inside.len() {
                let members = [first, second, inside[p], inside[q]];
                let quad_vecs = [
                    points[members[0]],
                    points[members[1]],
                    points[members[2]],
                    points[members[3]],
                ];
                let Some((code, order)) = quad_code(&quad_vecs) else {
                    continue;
                };
                out.stars.push([
                    pattern[members[order[0]]] as u32,
                    pattern[members[order[1]]] as u32,
                    pattern[members[order[2]]] as u32,
                    pattern[members[order[3]]] as u32,
                ]);
                out.codes.push(code);
                let arc = dot(points[members[order[0]]], points[members[order[1]]])
                    .clamp(-1.0, 1.0)
                    .acos();
                out.arcs.push(arc);
                if let Some(max_q) = limit {
                    if out.stars.len() >= max_q {
                        return out;
                    }
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    #[inline]
    fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self {
            re: self.re - other.re,
            im: self.im - other.im,
        }
    }

    #[inline]
    fn div(self, other: Self) -> Self {
        let denom = other.re * other.re + other.im * other.im;
        Self {
            re: (self.re * other.re + self.im * other.im) / denom,
            im: (self.im * other.re - self.re * other.im) / denom,
        }
    }

    #[inline]
    fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }
}

#[inline]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let n = dot(v, v).sqrt();
    if n < 1e-12 {
        None
    } else {
        Some(scale(v, 1.0 / n))
    }
}

#[inline]
fn chord_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn load_fixture() -> Value {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/quad_fixture.json"
        ))
        .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn fixture_vectors(fixture: &Value) -> Vec<[f64; 3]> {
        fixture["vectors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                [
                    row[0].as_f64().unwrap(),
                    row[1].as_f64().unwrap(),
                    row[2].as_f64().unwrap(),
                ]
            })
            .collect()
    }

    fn rotate_rodrigues(v: [f64; 3], axis: [f64; 3], angle: f64) -> [f64; 3] {
        let k = normalize(axis).unwrap();
        let (s, c) = angle.sin_cos();
        let kxv = cross(k, v);
        let kdv = dot(k, v);
        [
            v[0] * c + kxv[0] * s + k[0] * kdv * (1.0 - c),
            v[1] * c + kxv[1] * s + k[1] * kdv * (1.0 - c),
            v[2] * c + kxv[2] * s + k[2] * kdv * (1.0 - c),
        ]
    }

    #[test]
    fn quad_code_matches_python_fixture() {
        let fixture = load_fixture();
        let vectors = fixture_vectors(&fixture);
        let expected_list = fixture["quad_codes"].as_array().unwrap();
        for (start, expected) in expected_list.iter().enumerate() {
            let v = [
                vectors[start],
                vectors[start + 1],
                vectors[start + 2],
                vectors[start + 3],
            ];
            let got = quad_code(&v);
            if expected.is_null() {
                assert!(got.is_none(), "expected None at start={start}, got {got:?}");
            } else {
                let (code, order) = got.unwrap_or_else(|| panic!("expected Some at start={start}"));
                let exp_order: [usize; 4] = [
                    expected["order"][0].as_u64().unwrap() as usize,
                    expected["order"][1].as_u64().unwrap() as usize,
                    expected["order"][2].as_u64().unwrap() as usize,
                    expected["order"][3].as_u64().unwrap() as usize,
                ];
                assert_eq!(order, exp_order, "order mismatch at start={start}");
                for i in 0..4 {
                    let exp_c = expected["code"][i].as_f64().unwrap();
                    assert!(
                        (code[i] - exp_c).abs() < 1e-9,
                        "code[{i}] mismatch at start={start}: got {}, exp {exp_c}",
                        code[i]
                    );
                }
            }
        }
    }

    #[test]
    fn build_quads_matches_python_fixture() {
        let fixture = load_fixture();
        let vectors = fixture_vectors(&fixture);
        let band_index = fixture["band_index"].as_u64().unwrap() as usize;
        let band = quad_bands()[band_index];
        let limit = fixture["quads"]["limit"].as_u64().unwrap() as usize;
        let pattern: Vec<usize> = (0..vectors.len()).collect();

        let quads = build_quads(&vectors, &pattern, &band, None, Some(limit));

        let exp_stars = fixture["quads"]["stars"].as_array().unwrap();
        let exp_codes = fixture["quads"]["codes"].as_array().unwrap();
        let exp_arcs = fixture["quads"]["arcs"].as_array().unwrap();

        assert_eq!(quads.stars.len(), exp_stars.len());
        assert_eq!(quads.codes.len(), exp_codes.len());
        assert_eq!(quads.arcs.len(), exp_arcs.len());

        for idx in 0..exp_stars.len() {
            let es: [u32; 4] = [
                exp_stars[idx][0].as_u64().unwrap() as u32,
                exp_stars[idx][1].as_u64().unwrap() as u32,
                exp_stars[idx][2].as_u64().unwrap() as u32,
                exp_stars[idx][3].as_u64().unwrap() as u32,
            ];
            assert_eq!(quads.stars[idx], es, "stars mismatch at quad {idx}");
            for c in 0..4 {
                let ec = exp_codes[idx][c].as_f64().unwrap();
                assert!(
                    (quads.codes[idx][c] - ec).abs() < 1e-9,
                    "code[{c}] mismatch at quad {idx}"
                );
            }
            let ea = exp_arcs[idx].as_f64().unwrap();
            assert!(
                (quads.arcs[idx] - ea).abs() < 1e-12,
                "arc mismatch at quad {idx}"
            );
        }
    }

    #[test]
    fn local_maxima_matches_python_fixture() {
        let fixture = load_fixture();
        let vectors = fixture_vectors(&fixture);
        let band_index = fixture["band_index"].as_u64().unwrap() as usize;
        let band = quad_bands()[band_index];
        let rank: Vec<usize> = (0..vectors.len()).collect();

        let got = local_maxima(&vectors, &rank, band.radius());
        let expected: Vec<usize> = fixture["local_maxima"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as usize)
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn quad_code_is_rotation_invariant() {
        let fixture = load_fixture();
        let vectors = fixture_vectors(&fixture);
        let start = fixture["quad_codes"]
            .as_array()
            .unwrap()
            .iter()
            .position(|entry| !entry.is_null())
            .unwrap();
        let orig = [
            vectors[start],
            vectors[start + 1],
            vectors[start + 2],
            vectors[start + 3],
        ];
        let (code_a, order_a) = quad_code(&orig).unwrap();
        let axis = [0.4, -0.7, 0.5];
        let angle = 1.2345_f64;
        let rotated = orig.map(|v| rotate_rodrigues(v, axis, angle));
        let (code_b, order_b) = quad_code(&rotated).unwrap();
        assert_eq!(order_a, order_b);
        for i in 0..4 {
            assert!((code_a[i] - code_b[i]).abs() < 1e-9);
        }
    }

    #[test]
    fn quad_code_rejects_non_finite_input() {
        let u = normalize([1.0, 0.0, 0.0]).unwrap();
        assert!(quad_code(&[u, u, u, [f64::NAN; 3]]).is_none());
        assert!(quad_code(&[[f64::NAN; 3]; 4]).is_none());
        assert!(quad_code(&[[2.0, 0.0, 0.0]; 4]).is_none());
    }

    #[test]
    fn quad_code_rejects_far_hemisphere_and_outside_circle() {
        let a = normalize([1.0, -0.1, 0.0]).unwrap();
        let b = normalize([1.0, 0.1, 0.0]).unwrap();
        let c = normalize([1.0, 0.0, 0.12]).unwrap();
        let d = normalize([1.0, 0.01, -0.02]).unwrap();
        assert!(quad_code(&[a, b, c, d]).is_none());

        let a2 = normalize([1.0, 0.05, 0.0]).unwrap();
        let b2 = normalize([-1.0, 0.05, 0.0]).unwrap();
        let c2 = normalize([0.0, -0.9, 0.4]).unwrap();
        let d2 = normalize([0.0, 0.9, 0.4]).unwrap();
        assert!(quad_code(&[a2, b2, c2, d2]).is_none());
    }

    #[test]
    fn quad_bands_are_radians() {
        assert_eq!(quad_bands()[0].low, 3.2f64.to_radians());
    }
}
