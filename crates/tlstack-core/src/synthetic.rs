use crate::image_buf::{float_to_u16, LinearImage, SkyMask};

/// Configuration for generating realistic synthetic night-sky timelapse sequences
/// for automated quality verification and interactive GUI demos.
#[derive(Clone, Debug)]
pub struct SyntheticSceneConfig {
    pub width: u32,
    pub height: u32,
    pub num_frames: usize,
    /// Rotation step in radians per frame around the celestial pole.
    pub rotation_per_frame_rad: f32,
    /// Barrel radial lens distortion coefficient `k1` (simulates wide-angle 14-20mm lens!).
    pub radial_distortion_k1: f32,
    /// Additive Gaussian sensor noise standard deviation in linear [0..1] units.
    pub noise_sigma: f32,
    /// Number of stars to render in the sky.
    pub num_stars: usize,
    /// Inject a bright diagonal satellite/airplane streak on this frame index (if `Some`).
    pub satellite_frame: Option<usize>,
    /// Number of stuck hot pixels injected at fixed sensor coordinates.
    pub num_hot_pixels: usize,
}

impl Default for SyntheticSceneConfig {
    fn default() -> Self {
        Self {
            width: 640,
            height: 400,
            num_frames: 7,
            rotation_per_frame_rad: 0.012,
            radial_distortion_k1: -0.18,
            noise_sigma: 0.025,
            num_stars: 140,
            satellite_frame: Some(2),
            num_hot_pixels: 40,
        }
    }
}

pub struct SyntheticSequence {
    pub frames: Vec<LinearImage>,
    pub clean_reference: LinearImage,
    pub ground_truth_mask: SkyMask,
}

/// Generate a deterministic synthetic night-sky timelapse sequence with:
/// - Smoothly rotating stars with realistic PSF and star colors
/// - Wide-angle radial barrel distortion (so global homography alone leaves corner error)
/// - Static foreground mountain silhouette (for Freeze Ground testing)
/// - Per-frame sensor noise + fixed hot pixels
/// - Optional bright satellite/airplane trail on a single frame
pub fn generate_synthetic_sequence(cfg: &SyntheticSceneConfig) -> SyntheticSequence {
    let w = cfg.width;
    let h = cfg.height;
    let wf = w as f32;
    let hf = h as f32;

    // 1. Build static mountain horizon profile
    let mut horizon_y = vec![0.0f32; w as usize];
    for x in 0..w {
        let u = x as f32 / wf;
        let ridge = 0.68
            + 0.07 * (u * 9.0 + 0.4).sin()
            + 0.04 * (u * 21.0 + 1.7).cos()
            + 0.02 * (u * 47.0).sin();
        horizon_y[x as usize] = ridge * hf;
    }

    let mut mask_alpha = vec![0.0f32; (w as usize) * (h as usize)];
    for y in 0..h {
        let yf = y as f32;
        for x in 0..w {
            let hy = horizon_y[x as usize];
            mask_alpha[(y as usize) * (w as usize) + (x as usize)] =
                if yf < hy - 1.5 { 1.0 } else { 0.0 };
        }
    }
    let ground_truth_mask = SkyMask {
        width: w,
        height: h,
        alpha: mask_alpha,
    };

    // 2. Generate deterministic stars in undistorted sky coordinates
    let mut rng = Lcg::new(0xA570_57A2_DEAD_BEEF);
    struct SynStar {
        x: f32,
        y: f32,
        brightness: f32,
        sigma: f32,
        color: [f32; 3],
    }
    let mut stars = Vec::with_capacity(cfg.num_stars);
    for _ in 0..cfg.num_stars {
        // Place stars across an expanded area so stars enter/exit cleanly during rotation
        let x = rng.next_f32() * wf * 1.15 - wf * 0.075;
        let y = rng.next_f32() * hf * 0.80 - hf * 0.05;
        let brightness = 0.25 + 0.75 * rng.next_f32().powf(1.8);
        let sigma = 1.05 + 0.45 * rng.next_f32();
        // Realistic B/A/F/G/K/M star color temperatures
        let temp = rng.next_f32();
        let color = if temp < 0.25 {
            [0.78, 0.88, 1.0]
        } else if temp < 0.70 {
            [1.0, 0.98, 0.95]
        } else {
            [1.0, 0.80, 0.58]
        };
        stars.push(SynStar {
            x,
            y,
            brightness,
            sigma,
            color,
        });
    }

    // Fixed sensor hot pixels
    let mut hot_pixels = Vec::with_capacity(cfg.num_hot_pixels);
    for _ in 0..cfg.num_hot_pixels {
        let hx = (rng.next_f32() * (w - 6) as f32) as u32 + 3;
        let hy = (rng.next_f32() * (h - 6) as f32) as u32 + 3;
        let ch = (rng.next_u64() % 3) as usize;
        hot_pixels.push((hx, hy, ch));
    }

    // Celestial pole slightly above top-left corner for realistic diagonal + rotational star motion
    let pole_x = wf * 0.18;
    let pole_y = -hf * 0.25;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let norm_r = cx.hypot(cy).max(1.0);

    let distort = |ux: f32, uy: f32| -> (f32, f32) {
        let dx = (ux - cx) / norm_r;
        let dy = (uy - cy) / norm_r;
        let r2 = dx * dx + dy * dy;
        let factor = 1.0 + cfg.radial_distortion_k1 * r2;
        (cx + dx * factor * norm_r, cy + dy * factor * norm_r)
    };

    let render_frame = |frame_idx: usize, add_noise: bool, rng: &mut Lcg| -> LinearImage {
        let mut buf = vec![0.0f32; (w as usize) * (h as usize) * 3];

        // Subtle night-sky gradient + dark mountain foreground
        for y in 0..h {
            let yf = y as f32;
            let sky_grad = (yf / hf).clamp(0.0, 1.0);
            for x in 0..w {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 3;
                if yf < horizon_y[x as usize] {
                    // Dark blue-navy night sky with slight horizon glow
                    buf[idx] = 0.03 + 0.03 * sky_grad;
                    buf[idx + 1] = 0.04 + 0.04 * sky_grad;
                    buf[idx + 2] = 0.08 + 0.05 * sky_grad;
                } else {
                    // Static textured mountain foreground
                    let tex = 0.015
                        * (((x as f32 * 0.12).sin() * (y as f32 * 0.17).cos()) * 0.5 + 0.5);
                    buf[idx] = 0.06 + tex;
                    buf[idx + 1] = 0.055 + tex;
                    buf[idx + 2] = 0.05 + tex * 0.8;
                }
            }
        }

        // Render rotated & wide-angle-distorted stars onto sky region only
        let mid = (cfg.num_frames / 2) as f32;
        let angle = (frame_idx as f32 - mid) * cfg.rotation_per_frame_rad;
        let ca = angle.cos();
        let sa = angle.sin();

        for s in &stars {
            let rx = s.x - pole_x;
            let ry = s.y - pole_y;
            let ux = pole_x + rx * ca - ry * sa;
            let uy = pole_y + rx * sa + ry * ca;
            let (sx, sy) = distort(ux, uy);

            let rad = (s.sigma * 3.5).ceil() as i32;
            let x0_i = ((sx.floor() as i32) - rad).max(0);
            let x1_i = ((sx.ceil() as i32) + rad).min(w as i32 - 1);
            let y0_i = ((sy.floor() as i32) - rad).max(0);
            let y1_i = ((sy.ceil() as i32) + rad).min(h as i32 - 1);
            if x1_i < x0_i || y1_i < y0_i {
                continue;
            }
            let x0 = x0_i as u32;
            let x1 = x1_i as u32;
            let y0 = y0_i as u32;
            let y1 = y1_i as u32;
            let inv_2s2 = 1.0 / (2.0 * s.sigma * s.sigma);

            for y in y0..=y1 {
                let yf = y as f32;
                for x in x0..=x1 {
                    if yf >= horizon_y[x as usize] {
                        continue;
                    }
                    let d2 = (x as f32 - sx).powi(2) + (yf - sy).powi(2);
                    let intensity = s.brightness * (-d2 * inv_2s2).exp();
                    let idx = ((y as usize) * (w as usize) + (x as usize)) * 3;
                    buf[idx] += intensity * s.color[0];
                    buf[idx + 1] += intensity * s.color[1];
                    buf[idx + 2] += intensity * s.color[2];
                }
            }
        }

        // Optional bright satellite / airplane trail on one frame
        if add_noise && cfg.satellite_frame == Some(frame_idx) {
            let x_start = wf * 0.15;
            let y_start = hf * 0.18;
            let x_end = wf * 0.85;
            let y_end = hf * 0.48;
            let steps = 600;
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let px = x_start + (x_end - x_start) * t;
                let py = y_start + (y_end - y_start) * t;
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        let ix = px.round() as i32 + dx;
                        let iy = py.round() as i32 + dy;
                        if ix >= 0 && iy >= 0 && ix < w as i32 && iy < h as i32 {
                            let d2 = (ix as f32 - px).powi(2) + (iy as f32 - py).powi(2);
                            let val = 0.75 * (-d2 / 1.2).exp();
                            let idx = ((iy as usize) * (w as usize) + (ix as usize)) * 3;
                            buf[idx] += val;
                            buf[idx + 1] += val * 0.9;
                            buf[idx + 2] += val * 0.85;
                        }
                    }
                }
            }
        }

        // Sensor noise + hot pixels
        if add_noise {
            if cfg.noise_sigma > 0.0 {
                for v in &mut buf {
                    *v += rng.next_gaussian() * cfg.noise_sigma;
                }
            }
            for &(hx, hy, ch) in &hot_pixels {
                let idx = ((hy as usize) * (w as usize) + (hx as usize)) * 3 + ch;
                buf[idx] = 0.95;
            }
        }

        LinearImage {
            width: w,
            height: h,
            data: buf.into_iter().map(float_to_u16).collect(),
        }
    };

    let ref_idx = cfg.num_frames / 2;
    let clean_reference = render_frame(ref_idx, false, &mut rng);
    let mut frames = Vec::with_capacity(cfg.num_frames);
    for i in 0..cfg.num_frames {
        frames.push(render_frame(i, true, &mut rng));
    }

    SyntheticSequence {
        frames,
        clean_reference,
        ground_truth_mask,
    }
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }
    fn next_gaussian(&mut self) -> f32 {
        let u1 = self.next_f32().max(1e-6);
        let u2 = self.next_f32();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }
}
