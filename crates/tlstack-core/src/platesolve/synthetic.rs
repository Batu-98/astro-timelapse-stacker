//! Deterministic synthetic sky catalog and projected star fields for plate-solver tests.

use std::sync::OnceLock;

use nalgebra::{Matrix3, Vector3};

use crate::catalog::{write_component, StarCatalog};
use crate::platesolve::SolveCamera;
use crate::stars::Star;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }

    fn next_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-300);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// 40,000-star all-sky synthetic catalog written once per process and cached.
pub fn synthetic_catalog() -> &'static StarCatalog {
    static CATALOG: OnceLock<StarCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        const N: usize = 40_000;
        const SEED: u64 = 0x544c_5354_4143_4b01;
        let mut rng = Rng(SEED);
        let mut vectors = Vec::with_capacity(N);
        let mut mag = Vec::with_capacity(N);
        let mut bp_rp = Vec::with_capacity(N);
        let pm_ra = vec![0.0_f64; N];
        let pm_dec = vec![0.0_f64; N];
        let source = vec![0_u8; N];

        let a = 0.48 * 10.0_f64.ln();
        let span = (a * 9.0).exp_m1();
        for _ in 0..N {
            let z = 2.0 * rng.next_f64() - 1.0;
            let phi = 2.0 * std::f64::consts::PI * rng.next_f64();
            let r = (1.0 - z * z).max(0.0).sqrt();
            vectors.push([r * phi.cos(), r * phi.sin(), z]);
            let m = 1.0 + (rng.next_f64() * span).ln_1p() / a;
            mag.push(m);
            let color = if rng.next_f64() < 0.05 {
                f64::NAN
            } else {
                -0.3 + 2.8 * rng.next_f64()
            };
            bp_rp.push(color);
        }

        let dir = std::env::temp_dir().join(format!("tlstack-synthetic-catalog-{}", std::process::id()));
        write_component(&dir, &vectors, &mag, &bp_rp, &pm_ra, &pm_dec, &source, "synthetic-1")
            .expect("write synthetic catalog");
        StarCatalog::open(&dir, false).expect("open synthetic catalog")
    })
}

#[derive(Clone, Copy, Debug)]
pub struct FieldOptions {
    pub centroid_sigma_px: f64,
    pub drop_fraction: f64,
    pub extra_fraction: f64,
    pub max_stars: usize,
    pub mirror_x: bool,
    pub seed: u64,
}

impl Default for FieldOptions {
    fn default() -> Self {
        Self {
            centroid_sigma_px: 0.3,
            drop_fraction: 0.10,
            extra_fraction: 0.10,
            max_stars: 1000,
            mirror_x: false,
            seed: 42,
        }
    }
}

/// Project `catalog` through `camera` and `rotation` (camera to sky) with configurable noise and clutter.
pub fn project_field(
    catalog: &StarCatalog,
    camera: &SolveCamera,
    rotation: &Matrix3<f64>,
    opts: &FieldOptions,
) -> Vec<Star> {
    let mut rng = Rng(opts.seed);
    let r_t = rotation.transpose();
    let w = camera.width as f64;
    let h = camera.height as f64;
    let mut stars = Vec::new();
    let mut min_flux = f64::INFINITY;
    let mut max_flux = 0.0_f64;

    for i in 0..catalog.stars.len() {
        let s = Vector3::from(catalog.vector(i, None));
        let cam = r_t * s;
        let Some((mut x, mut y)) = camera.project([cam[0], cam[1], cam[2]]) else {
            continue;
        };
        if x < 0.0 || x >= w || y < 0.0 || y >= h {
            continue;
        }
        if rng.next_f64() < opts.drop_fraction {
            continue;
        }
        let mag = catalog.magnitude(i);
        let flux = 10.0_f64.powf(-0.4 * (mag - 10.0)) * 1000.0;
        x += opts.centroid_sigma_px * rng.next_normal();
        y += opts.centroid_sigma_px * rng.next_normal();
        if x < 0.0 || x >= w || y < 0.0 || y >= h {
            continue;
        }
        min_flux = min_flux.min(flux);
        max_flux = max_flux.max(flux);
        stars.push(Star {
            x: x as f32,
            y: y as f32,
            flux: flux as f32,
            peak: (flux / 10.0) as f32,
            snr: 50.0,
        });
    }

    // Spurious detections (hot pixels, noise, satellites) follow the field's own brightness
    // distribution: each takes the flux of a randomly chosen real star of the field.
    let extra_count = (stars.len() as f64 * opts.extra_fraction).round_ties_even() as usize;
    let real_count = stars.len();
    for _ in 0..extra_count {
        let x = rng.next_f64() * w;
        let y = rng.next_f64() * h;
        let flux = if real_count > 0 {
            let pick = ((rng.next_f64() * real_count as f64) as usize).min(real_count - 1);
            stars[pick].flux as f64
        } else {
            1000.0
        };
        stars.push(Star {
            x: x as f32,
            y: y as f32,
            flux: flux as f32,
            peak: (flux / 10.0) as f32,
            snr: 50.0,
        });
    }

    if opts.mirror_x {
        let max_x = (camera.width as f64 - 1.0) as f32;
        for s in &mut stars {
            s.x = max_x - s.x;
        }
    }

    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    stars.truncate(opts.max_stars);
    stars
}

/// Uniform random star positions with log-uniform fluxes for false-positive testing.
pub fn random_field(width: u32, height: u32, count: usize, seed: u64) -> Vec<Star> {
    let mut rng = Rng(seed);
    let w = width as f64;
    let h = height as f64;
    let ln_lo = 1e3_f64.ln();
    let ln_span = 1e6_f64.ln() - ln_lo;
    let mut stars = Vec::with_capacity(count);
    for _ in 0..count {
        let x = rng.next_f64() * w;
        let y = rng.next_f64() * h;
        let flux = (ln_lo + rng.next_f64() * ln_span).exp();
        stars.push(Star {
            x: x as f32,
            y: y as f32,
            flux: flux as f32,
            peak: (flux / 10.0) as f32,
            snr: 50.0,
        });
    }
    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    stars
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platesolve::{focal_px, rotation_looking_at};

    #[test]
    fn synthetic_field_projects_inside_frame() {
        let cat1 = synthetic_catalog();
        let cat2 = synthetic_catalog();
        assert!(std::ptr::eq(cat1, cat2));

        let cam = SolveCamera {
            width: 6000,
            height: 4000,
            focal_px: focal_px(24.0, 5.94),
            k1: 0.0,
            pp_shift: (0.0, 0.0),
        };
        let rot = rotation_looking_at(90.0, 20.0, 0.0);
        let stars = project_field(cat1, &cam, &rot, &FieldOptions::default());
        assert!(stars.len() > 200, "got {} stars", stars.len());
        for s in &stars {
            assert!((0.0..6000.0).contains(&s.x));
            assert!((0.0..4000.0).contains(&s.y));
        }
        for pair in stars.windows(2) {
            assert!(pair[0].flux >= pair[1].flux);
        }
    }
}
