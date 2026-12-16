//! Watermark overlay composited in output gamma/sRGB space (straight-alpha),
//! with premultiplied-alpha area-averaged downscaling (cached per target size)
//! and user-config-directory preset management (`%APPDATA%\AstroTimelapseStacker\watermarks\`).

use crate::error::{Result, TlError};
use crate::image_buf::srgb_to_linear;
use crate::io::OutputGamma;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 9-point placement anchor for a watermark overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WatermarkAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

impl WatermarkAnchor {
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top Left",
            Self::TopCenter => "Top Center",
            Self::TopRight => "Top Right",
            Self::MiddleLeft => "Middle Left",
            Self::Center => "Center",
            Self::MiddleRight => "Middle Right",
            Self::BottomLeft => "Bottom Left",
            Self::BottomCenter => "Bottom Center",
            Self::BottomRight => "Bottom Right",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "topleft" | "tl" => Some(Self::TopLeft),
            "topcenter" | "tc" | "top" => Some(Self::TopCenter),
            "topright" | "tr" => Some(Self::TopRight),
            "middleleft" | "ml" | "left" => Some(Self::MiddleLeft),
            "center" | "middle" | "c" => Some(Self::Center),
            "middleright" | "mr" | "right" => Some(Self::MiddleRight),
            "bottomleft" | "bl" => Some(Self::BottomLeft),
            "bottomcenter" | "bc" | "bottom" => Some(Self::BottomCenter),
            "bottomright" | "br" => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Resolution-independent watermark configuration.
/// `scale_pct`, `offset_x_pct`, and `offset_y_pct` are proportional to the output image size
/// so Proxy previews and Full-Resolution exports match identically.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatermarkConfig {
    pub enabled: bool,
    pub image_path: Option<PathBuf>,
    /// Watermark width as a percentage of output image width (`1.0..=100.0`).
    pub scale_pct: f32,
    pub anchor: WatermarkAnchor,
    /// Horizontal margin/offset as a percentage of output image width (`-50.0..=50.0`).
    pub offset_x_pct: f32,
    /// Vertical margin/offset as a percentage of output image height (`-50.0..=50.0`).
    pub offset_y_pct: f32,
    /// Global opacity multiplier (`0.0..=1.0`).
    pub opacity: f32,
}

impl Default for WatermarkConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            image_path: None,
            scale_pct: 12.0,
            anchor: WatermarkAnchor::BottomRight,
            offset_x_pct: 2.5,
            offset_y_pct: 2.5,
            opacity: 0.75,
        }
    }
}

impl WatermarkConfig {
    pub fn is_active(&self) -> bool {
        self.enabled && self.opacity > 1e-4 && self.image_path.is_some()
    }
}

/// Cached pre-filtered watermark at a specific `(target_w, target_h)`, stored as
/// straight-alpha sRGB floats `[r, g, b, a]` in `[0.0, 1.0]` computed via premultiplied-alpha
/// area-averaged downscaling / bilinear upscaling.
type ResizedCache = Mutex<HashMap<(u32, u32), Arc<Vec<[f32; 4]>>>>;

/// Decoded 8-bit straight-alpha RGBA watermark image (in sRGB space) with a per-target-size
/// pre-filtered cache so repeated frames and Proxy/Export renders are fast and alias-free.
#[derive(Debug)]
pub struct LoadedWatermark {
    pub width: u32,
    pub height: u32,
    /// Packed `[R, G, B, A]` straight-alpha sRGB bytes.
    pub rgba: Vec<u8>,
    resized_cache: ResizedCache,
}

impl Clone for LoadedWatermark {
    fn clone(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
            resized_cache: Mutex::new(HashMap::new()),
        }
    }
}

impl LoadedWatermark {
    /// Construct from raw RGBA8 bytes (primarily for tests or in-memory watermarks).
    pub fn from_rgba8(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
            resized_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Load a `.png`, `.jpg`, `.jpeg`, or `.webp` watermark image from disk.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let dyn_img = image::open(path).map_err(|e| TlError::ImageDecode {
            path: path.to_path_buf(),
            message: format!("Failed to decode watermark image: {e}"),
        })?;
        let rgba_img = dyn_img.to_rgba8();
        let (width, height) = rgba_img.dimensions();
        if width == 0 || height == 0 {
            return Err(TlError::ImageDecode {
                path: path.to_path_buf(),
                message: "Watermark image has zero dimensions".into(),
            });
        }
        Ok(Self::from_rgba8(width, height, rgba_img.into_raw()))
    }

    /// Return a cached straight-alpha sRGB `[r, g, b, a]` buffer pre-filtered to `(tw, th)`
    /// using premultiplied-alpha area averaging when downscaling and premultiplied bilinear
    /// interpolation when upscaling.
    fn get_or_build_resized(&self, tw: u32, th: u32) -> Arc<Vec<[f32; 4]>> {
        if let Ok(guard) = self.resized_cache.lock() {
            if let Some(hit) = guard.get(&(tw, th)) {
                return Arc::clone(hit);
            }
        }
        let built = Arc::new(self.build_resized(tw, th));
        if let Ok(mut guard) = self.resized_cache.lock() {
            if guard.len() >= 8 {
                guard.clear();
            }
            guard.insert((tw, th), Arc::clone(&built));
        }
        built
    }

    fn build_resized(&self, tw: u32, th: u32) -> Vec<[f32; 4]> {
        let tw_u = tw.max(1) as usize;
        let th_u = th.max(1) as usize;
        let sw = self.width as usize;
        let sh = self.height as usize;
        let mut out = vec![[0.0f32; 4]; tw_u * th_u];

        let downscale = tw < self.width || th < self.height;
        if downscale {
            // Exact box/area-averaged downsampling in premultiplied-alpha space so edges stay
            // clean (no dark fringes) and match consistently between Proxy and Full-Res Export.
            let sx_ratio = self.width as f64 / tw_u as f64;
            let sy_ratio = self.height as f64 / th_u as f64;
            for dy in 0..th_u {
                let y0_f = dy as f64 * sy_ratio;
                let y1_f = ((dy + 1) as f64 * sy_ratio).min(sh as f64);
                let y0 = (y0_f.floor() as usize).min(sh - 1);
                let y1 = (y1_f.ceil() as usize).clamp(y0 + 1, sh);
                for dx in 0..tw_u {
                    let x0_f = dx as f64 * sx_ratio;
                    let x1_f = ((dx + 1) as f64 * sx_ratio).min(sw as f64);
                    let x0 = (x0_f.floor() as usize).min(sw - 1);
                    let x1 = (x1_f.ceil() as usize).clamp(x0 + 1, sw);

                    let mut pr = 0.0f64;
                    let mut pg = 0.0f64;
                    let mut pb = 0.0f64;
                    let mut pa = 0.0f64;
                    let mut w_sum = 0.0f64;
                    for sy in y0..y1 {
                        let wy = ((sy as f64 + 1.0).min(y1_f) - (sy as f64).max(y0_f)).max(0.0);
                        if wy <= 0.0 {
                            continue;
                        }
                        let row_base = sy * sw * 4;
                        for sx in x0..x1 {
                            let wx =
                                ((sx as f64 + 1.0).min(x1_f) - (sx as f64).max(x0_f)).max(0.0);
                            let w = wx * wy;
                            if w <= 0.0 {
                                continue;
                            }
                            let p = row_base + sx * 4;
                            let a = self.rgba[p + 3] as f64 * (1.0 / 255.0);
                            let r = self.rgba[p] as f64 * (1.0 / 255.0);
                            let g = self.rgba[p + 1] as f64 * (1.0 / 255.0);
                            let b = self.rgba[p + 2] as f64 * (1.0 / 255.0);
                            pr += r * a * w;
                            pg += g * a * w;
                            pb += b * a * w;
                            pa += a * w;
                            w_sum += w;
                        }
                    }
                    if w_sum > 0.0 {
                        let a = (pa / w_sum) as f32;
                        if a > 1e-6 {
                            let inv_pa = 1.0 / pa;
                            out[dy * tw_u + dx] = [
                                (pr * inv_pa).clamp(0.0, 1.0) as f32,
                                (pg * inv_pa).clamp(0.0, 1.0) as f32,
                                (pb * inv_pa).clamp(0.0, 1.0) as f32,
                                a.clamp(0.0, 1.0),
                            ];
                        }
                    }
                }
            }
        } else {
            // Premultiplied-alpha bilinear interpolation when upscaling or at 1:1.
            let inv_tw = 1.0 / tw_u as f32;
            let inv_th = 1.0 / th_u as f32;
            for dy in 0..th_u {
                let v = (dy as f32 + 0.5) * inv_th;
                let fy = (v * self.height as f32 - 0.5).clamp(0.0, (self.height - 1) as f32);
                let y0 = fy.floor() as usize;
                let y1 = (y0 + 1).min(sh - 1);
                let wy = fy - y0 as f32;
                for dx in 0..tw_u {
                    let u = (dx as f32 + 0.5) * inv_tw;
                    let fx = (u * self.width as f32 - 0.5).clamp(0.0, (self.width - 1) as f32);
                    let x0 = fx.floor() as usize;
                    let x1 = (x0 + 1).min(sw - 1);
                    let wx = fx - x0 as f32;

                    let sample_pm = |sx: usize, sy: usize| -> [f32; 4] {
                        let p = (sy * sw + sx) * 4;
                        let a = self.rgba[p + 3] as f32 * (1.0 / 255.0);
                        let r = self.rgba[p] as f32 * (1.0 / 255.0);
                        let g = self.rgba[p + 1] as f32 * (1.0 / 255.0);
                        let b = self.rgba[p + 2] as f32 * (1.0 / 255.0);
                        [r * a, g * a, b * a, a]
                    };
                    let p00 = sample_pm(x0, y0);
                    let p10 = sample_pm(x1, y0);
                    let p01 = sample_pm(x0, y1);
                    let p11 = sample_pm(x1, y1);

                    let mut pm = [0.0f32; 4];
                    for c in 0..4 {
                        let top = p00[c] * (1.0 - wx) + p10[c] * wx;
                        let bot = p01[c] * (1.0 - wx) + p11[c] * wx;
                        pm[c] = top * (1.0 - wy) + bot * wy;
                    }
                    let a = pm[3].clamp(0.0, 1.0);
                    if a > 1e-6 {
                        out[dy * tw_u + dx] = [
                            (pm[0] / a).clamp(0.0, 1.0),
                            (pm[1] / a).clamp(0.0, 1.0),
                            (pm[2] / a).clamp(0.0, 1.0),
                            a,
                        ];
                    }
                }
            }
        }
        out
    }
}

/// Compute target `(x, y, target_w, target_h)` rectangle for placing a watermark onto `(canvas_w, canvas_h)`.
pub fn compute_placement(
    canvas_w: u32,
    canvas_h: u32,
    wm_w: u32,
    wm_h: u32,
    cfg: &WatermarkConfig,
) -> Option<(i32, i32, u32, u32)> {
    if canvas_w == 0 || canvas_h == 0 || wm_w == 0 || wm_h == 0 || !cfg.enabled || cfg.opacity <= 1e-4
    {
        return None;
    }
    let scale = cfg.scale_pct.clamp(1.0, 100.0) / 100.0;
    let target_w = ((canvas_w as f32 * scale).round() as u32).max(1);
    let aspect = wm_h as f32 / wm_w as f32;
    let target_h = ((target_w as f32 * aspect).round() as u32).max(1);

    let off_x = (canvas_w as f32 * (cfg.offset_x_pct.clamp(-50.0, 50.0) / 100.0)).round() as i32;
    let off_y = (canvas_h as f32 * (cfg.offset_y_pct.clamp(-50.0, 50.0) / 100.0)).round() as i32;

    let cw = canvas_w as i32;
    let ch = canvas_h as i32;
    let tw = target_w as i32;
    let th = target_h as i32;

    let x = match cfg.anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::MiddleLeft | WatermarkAnchor::BottomLeft => {
            off_x
        }
        WatermarkAnchor::TopCenter | WatermarkAnchor::Center | WatermarkAnchor::BottomCenter => {
            (cw - tw) / 2 + off_x
        }
        WatermarkAnchor::TopRight | WatermarkAnchor::MiddleRight | WatermarkAnchor::BottomRight => {
            cw - tw - off_x
        }
    };

    let y = match cfg.anchor {
        WatermarkAnchor::TopLeft | WatermarkAnchor::TopCenter | WatermarkAnchor::TopRight => off_y,
        WatermarkAnchor::MiddleLeft | WatermarkAnchor::Center | WatermarkAnchor::MiddleRight => {
            (ch - th) / 2 + off_y
        }
        WatermarkAnchor::BottomLeft
        | WatermarkAnchor::BottomCenter
        | WatermarkAnchor::BottomRight => ch - th - off_y,
    };

    Some((x, y, target_w, target_h))
}

/// Convert a watermark sRGB channel value to the target output transfer curve.
/// For `OutputGamma::Rec709`, using sRGB values directly is accepted as visually equivalent
/// for logo overlays; for `OutputGamma::Linear`, RGB is linearized while alpha stays untouched.
#[inline]
fn wm_channel_for_gamma(srgb_val: f32, gamma: OutputGamma) -> f32 {
    match gamma {
        OutputGamma::Linear => srgb_to_linear(srgb_val),
        OutputGamma::Srgb | OutputGamma::Rec709 => srgb_val,
    }
}

/// Composite a watermark onto a 16-bit RGB buffer encoded with `gamma` using straight-alpha blending.
pub fn composite_watermark_u16_rgb(
    rgb_out: &mut [u16],
    canvas_w: u32,
    canvas_h: u32,
    wm: &LoadedWatermark,
    cfg: &WatermarkConfig,
    gamma: OutputGamma,
) {
    let Some((x0, y0, tw, th)) = compute_placement(canvas_w, canvas_h, wm.width, wm.height, cfg)
    else {
        return;
    };
    let opacity = cfg.opacity.clamp(0.0, 1.0);
    let cw = canvas_w as i32;
    let ch = canvas_h as i32;
    let y_start = y0.max(0);
    let y_end = (y0 + th as i32).min(ch);
    let x_start = x0.max(0);
    let x_end = (x0 + tw as i32).min(cw);
    if y_start >= y_end || x_start >= x_end {
        return;
    }

    let resized = wm.get_or_build_resized(tw, th);
    let tw_u = tw as usize;
    let stride = canvas_w as usize * 3;

    for cy in y_start..y_end {
        let wy = (cy - y0) as usize;
        let wm_row = wy * tw_u;
        let row_base = cy as usize * stride;
        for cx in x_start..x_end {
            let wx = (cx - x0) as usize;
            let s = resized[wm_row + wx];
            let a = (s[3] * opacity).clamp(0.0, 1.0);
            if a <= 1e-5 {
                continue;
            }
            let inv_a = 1.0 - a;
            let idx = row_base + cx as usize * 3;
            for c in 0..3 {
                let bg = rgb_out[idx + c] as f32 * (1.0 / 65535.0);
                let fg = wm_channel_for_gamma(s[c], gamma);
                let blended = (bg * inv_a + fg * a).clamp(0.0, 1.0);
                rgb_out[idx + c] = (blended * 65535.0 + 0.5) as u16;
            }
        }
    }
}

/// Composite a watermark onto an 8-bit RGB buffer encoded with `gamma` (JPEG8 / GUI sRGB preview)
/// using straight-alpha blending.
pub fn composite_watermark_u8_rgb(
    rgb_out: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    wm: &LoadedWatermark,
    cfg: &WatermarkConfig,
    gamma: OutputGamma,
) {
    let Some((x0, y0, tw, th)) = compute_placement(canvas_w, canvas_h, wm.width, wm.height, cfg)
    else {
        return;
    };
    let opacity = cfg.opacity.clamp(0.0, 1.0);
    let cw = canvas_w as i32;
    let ch = canvas_h as i32;
    let y_start = y0.max(0);
    let y_end = (y0 + th as i32).min(ch);
    let x_start = x0.max(0);
    let x_end = (x0 + tw as i32).min(cw);
    if y_start >= y_end || x_start >= x_end {
        return;
    }

    let resized = wm.get_or_build_resized(tw, th);
    let tw_u = tw as usize;
    let stride = canvas_w as usize * 3;

    for cy in y_start..y_end {
        let wy = (cy - y0) as usize;
        let wm_row = wy * tw_u;
        let row_base = cy as usize * stride;
        for cx in x_start..x_end {
            let wx = (cx - x0) as usize;
            let s = resized[wm_row + wx];
            let a = (s[3] * opacity).clamp(0.0, 1.0);
            if a <= 1e-5 {
                continue;
            }
            let inv_a = 1.0 - a;
            let idx = row_base + cx as usize * 3;
            for c in 0..3 {
                let bg = rgb_out[idx + c] as f32 * (1.0 / 255.0);
                let fg = wm_channel_for_gamma(s[c], gamma);
                let blended = (bg * inv_a + fg * a).clamp(0.0, 1.0);
                rgb_out[idx + c] = (blended * 255.0 + 0.5) as u8;
            }
        }
    }
}

/// Named watermark preset stored as a TOML file inside the user config directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatermarkPreset {
    pub name: String,
    #[serde(flatten)]
    pub config: WatermarkConfig,
}

/// Sanitize a preset name into a safe filename stem.
fn sanitize_preset_stem(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "watermark".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Platform-appropriate user config directory for watermark presets:
/// - Windows: `%APPDATA%\AstroTimelapseStacker\watermarks`
/// - macOS/Linux: `$XDG_CONFIG_HOME/AstroTimelapseStacker/watermarks` or `$HOME/.config/AstroTimelapseStacker/watermarks`
pub fn watermark_presets_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata)
                .join("AstroTimelapseStacker")
                .join("watermarks");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg)
                .join("AstroTimelapseStacker")
                .join("watermarks");
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        return PathBuf::from(home)
            .join(".config")
            .join("AstroTimelapseStacker")
            .join("watermarks");
    }
    PathBuf::from("watermarks")
}

pub fn save_watermark_preset_in(dir: &Path, preset: &WatermarkPreset) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stem = sanitize_preset_stem(&preset.name);
    let path = dir.join(format!("{stem}.toml"));
    let text = toml::to_string_pretty(preset)
        .map_err(|e| TlError::InvalidConfig(format!("Failed to serialize watermark preset: {e}")))?;
    std::fs::write(&path, text)?;
    Ok(path)
}

pub fn load_watermark_preset_in(dir: &Path, name: &str) -> Result<WatermarkPreset> {
    let stem = sanitize_preset_stem(name);
    let direct = dir.join(format!("{stem}.toml"));
    if direct.exists() {
        let text = std::fs::read_to_string(&direct)?;
        return toml::from_str(&text)
            .map_err(|e| TlError::InvalidConfig(format!("Failed to parse watermark preset: {e}")));
    }
    // Fallback: scan directory for matching preset.name (case-insensitive)
    for preset in list_watermark_presets_in(dir) {
        if preset.name.eq_ignore_ascii_case(name.trim()) {
            return Ok(preset);
        }
    }
    Err(TlError::InvalidConfig(format!(
        "Watermark preset '{}' not found in {}",
        name,
        dir.display()
    )))
}

pub fn list_watermark_presets_in(dir: &Path) -> Vec<WatermarkPreset> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
        {
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(preset) = toml::from_str::<WatermarkPreset>(&text) {
                    out.push(preset);
                }
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn delete_watermark_preset_in(dir: &Path, name: &str) -> Result<()> {
    let stem = sanitize_preset_stem(name);
    let direct = dir.join(format!("{stem}.toml"));
    if direct.exists() {
        std::fs::remove_file(direct)?;
        return Ok(());
    }
    // Fallback: scan directory for any `.toml` whose `preset.name` matches (case-insensitive),
    // matching `load_watermark_preset_in` when filename != preset name.
    let target = name.trim();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
            {
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if let Ok(preset) = toml::from_str::<WatermarkPreset>(&text) {
                        if preset.name.eq_ignore_ascii_case(target) {
                            std::fs::remove_file(p)?;
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn save_watermark_preset(preset: &WatermarkPreset) -> Result<PathBuf> {
    save_watermark_preset_in(&watermark_presets_dir(), preset)
}

pub fn load_watermark_preset(name: &str) -> Result<WatermarkPreset> {
    load_watermark_preset_in(&watermark_presets_dir(), name)
}

pub fn list_watermark_presets() -> Vec<WatermarkPreset> {
    list_watermark_presets_in(&watermark_presets_dir())
}

pub fn delete_watermark_preset(name: &str) -> Result<()> {
    delete_watermark_preset_in(&watermark_presets_dir(), name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_scales_proportionally_between_proxy_and_full_res() {
        let cfg = WatermarkConfig {
            enabled: true,
            image_path: Some(PathBuf::from("logo.png")),
            scale_pct: 10.0,
            anchor: WatermarkAnchor::BottomRight,
            offset_x_pct: 2.0,
            offset_y_pct: 3.0,
            opacity: 0.8,
        };
        let (px, py, pw, ph) = compute_placement(1200, 800, 400, 100, &cfg).unwrap();
        let (ex, ey, ew, eh) = compute_placement(6000, 4000, 400, 100, &cfg).unwrap();
        assert_eq!(pw, 120);
        assert_eq!(ph, 30);
        assert_eq!(ew, 600);
        assert_eq!(eh, 150);
        assert!((px as f32 / 1200.0 - ex as f32 / 6000.0).abs() < 1e-4);
        assert!((py as f32 / 800.0 - ey as f32 / 4000.0).abs() < 1e-4);
    }

    #[test]
    fn straight_alpha_composite_u16_and_u8_match_in_srgb() {
        let wm = LoadedWatermark::from_rgba8(4, 4, [255, 255, 255, 128].repeat(16));
        let cfg = WatermarkConfig {
            enabled: true,
            image_path: Some(PathBuf::from("w.png")),
            scale_pct: 50.0,
            anchor: WatermarkAnchor::Center,
            offset_x_pct: 0.0,
            offset_y_pct: 0.0,
            opacity: 1.0,
        };
        let mut buf16 = vec![0u16; 20 * 20 * 3];
        let mut buf8 = vec![0u8; 20 * 20 * 3];
        composite_watermark_u16_rgb(&mut buf16, 20, 20, &wm, &cfg, OutputGamma::Srgb);
        composite_watermark_u8_rgb(&mut buf8, 20, 20, &wm, &cfg, OutputGamma::Srgb);

        let idx = (10 * 20 + 10) * 3;
        assert!((buf16[idx] as f32 / 65535.0 - 128.0 / 255.0).abs() < 0.01);
        assert!((buf8[idx] as f32 / 255.0 - 128.0 / 255.0).abs() < 0.01);
        assert_eq!(buf16[0], 0);
        assert_eq!(buf8[0], 0);
    }

    #[test]
    fn linear_gamma_converts_srgb_watermark_to_linear_rgb() {
        // 100% opaque mid-gray sRGB 128 -> linear ~0.21586 * 65535 (~14146)
        let wm = LoadedWatermark::from_rgba8(4, 4, [128, 128, 128, 255].repeat(16));
        let cfg = WatermarkConfig {
            enabled: true,
            image_path: Some(PathBuf::from("gray.png")),
            scale_pct: 50.0,
            anchor: WatermarkAnchor::Center,
            offset_x_pct: 0.0,
            offset_y_pct: 0.0,
            opacity: 1.0,
        };
        let mut buf16 = vec![0u16; 20 * 20 * 3];
        composite_watermark_u16_rgb(&mut buf16, 20, 20, &wm, &cfg, OutputGamma::Linear);
        let idx = (10 * 20 + 10) * 3;
        let expected = 0.2158 * 65535.0;
        let tol = 0.01 * 65535.0;
        assert!(
            (buf16[idx] as f32 - expected).abs() <= tol,
            "Linear mid-gray watermark should be ~{expected:.0} (±{tol:.0}), got {}",
            buf16[idx]
        );
    }

    #[test]
    fn watermark_preset_roundtrip_and_delete_by_mismatched_filename() {
        let tmp = std::env::temp_dir().join("tlstack_wm_preset_test");
        let _ = std::fs::remove_dir_all(&tmp);
        let p = WatermarkPreset {
            name: "My Astro Logo".to_string(),
            config: WatermarkConfig {
                enabled: true,
                image_path: Some(PathBuf::from("logo.png")),
                scale_pct: 15.0,
                anchor: WatermarkAnchor::BottomLeft,
                offset_x_pct: 3.0,
                offset_y_pct: 4.0,
                opacity: 0.65,
            },
        };
        save_watermark_preset_in(&tmp, &p).unwrap();
        let list = list_watermark_presets_in(&tmp);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0], p);
        let loaded = load_watermark_preset_in(&tmp, "My Astro Logo").unwrap();
        assert_eq!(loaded, p);
        delete_watermark_preset_in(&tmp, "My Astro Logo").unwrap();
        assert!(list_watermark_presets_in(&tmp).is_empty());

        // Filename differs from preset.name: both load and delete must find it by scanning
        let renamed_path = tmp.join("arbitrary_file_name.toml");
        std::fs::write(&renamed_path, toml::to_string_pretty(&p).unwrap()).unwrap();
        assert_eq!(load_watermark_preset_in(&tmp, "My Astro Logo").unwrap(), p);
        delete_watermark_preset_in(&tmp, "My Astro Logo").unwrap();
        assert!(!renamed_path.exists());
        assert!(list_watermark_presets_in(&tmp).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
