//! Watermark overlay composited in output gamma/sRGB space (straight-alpha),
//! plus user-config-directory preset management (`%APPDATA%\AstroTimelapseStacker\watermarks\`).

use crate::error::{Result, TlError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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

/// Decoded 8-bit straight-alpha RGBA watermark image (in sRGB/output gamma space).
#[derive(Clone, Debug)]
pub struct LoadedWatermark {
    pub width: u32,
    pub height: u32,
    /// Packed `[R, G, B, A]` straight-alpha sRGB bytes.
    pub rgba: Vec<u8>,
}

impl LoadedWatermark {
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
        Ok(Self {
            width,
            height,
            rgba: rgba_img.into_raw(),
        })
    }

    /// Bilinear sample of straight-alpha RGBA at normalized watermark coordinates `u, v in [0, 1]`.
    #[inline]
    fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        let fx = (u * (self.width as f32 - 1.0)).clamp(0.0, (self.width - 1) as f32);
        let fy = (v * (self.height as f32 - 1.0)).clamp(0.0, (self.height - 1) as f32);
        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let wx = fx - x0 as f32;
        let wy = fy - y0 as f32;

        let w = self.width as usize;
        let p00 = (y0 as usize * w + x0 as usize) * 4;
        let p10 = (y0 as usize * w + x1 as usize) * 4;
        let p01 = (y1 as usize * w + x0 as usize) * 4;
        let p11 = (y1 as usize * w + x1 as usize) * 4;

        let mut out = [0.0f32; 4];
        for c in 0..4 {
            let top = self.rgba[p00 + c] as f32 * (1.0 - wx) + self.rgba[p10 + c] as f32 * wx;
            let bot = self.rgba[p01 + c] as f32 * (1.0 - wx) + self.rgba[p11 + c] as f32 * wx;
            out[c] = (top * (1.0 - wy) + bot * wy) * (1.0 / 255.0);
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

/// Composite a watermark onto a **gamma/sRGB-encoded** 16-bit RGB buffer using straight-alpha blending.
pub fn composite_watermark_u16_rgb(
    rgb_gamma: &mut [u16],
    canvas_w: u32,
    canvas_h: u32,
    wm: &LoadedWatermark,
    cfg: &WatermarkConfig,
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

    let inv_tw = 1.0 / (tw.max(1) as f32);
    let inv_th = 1.0 / (th.max(1) as f32);
    let stride = canvas_w as usize * 3;

    for cy in y_start..y_end {
        let v = ((cy - y0) as f32 + 0.5) * inv_th;
        let row_base = cy as usize * stride;
        for cx in x_start..x_end {
            let u = ((cx - x0) as f32 + 0.5) * inv_tw;
            let s = wm.sample_bilinear(u, v);
            let a = (s[3] * opacity).clamp(0.0, 1.0);
            if a <= 1e-5 {
                continue;
            }
            let inv_a = 1.0 - a;
            let idx = row_base + cx as usize * 3;
            for c in 0..3 {
                let bg = rgb_gamma[idx + c] as f32 * (1.0 / 65535.0);
                let blended = (bg * inv_a + s[c] * a).clamp(0.0, 1.0);
                rgb_gamma[idx + c] = (blended * 65535.0 + 0.5) as u16;
            }
        }
    }
}

/// Composite a watermark onto a **gamma/sRGB-encoded** 8-bit RGB buffer (JPEG8 / GUI preview)
/// using straight-alpha blending.
pub fn composite_watermark_u8_rgb(
    rgb_gamma: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    wm: &LoadedWatermark,
    cfg: &WatermarkConfig,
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

    let inv_tw = 1.0 / (tw.max(1) as f32);
    let inv_th = 1.0 / (th.max(1) as f32);
    let stride = canvas_w as usize * 3;

    for cy in y_start..y_end {
        let v = ((cy - y0) as f32 + 0.5) * inv_th;
        let row_base = cy as usize * stride;
        for cx in x_start..x_end {
            let u = ((cx - x0) as f32 + 0.5) * inv_tw;
            let s = wm.sample_bilinear(u, v);
            let a = (s[3] * opacity).clamp(0.0, 1.0);
            if a <= 1e-5 {
                continue;
            }
            let inv_a = 1.0 - a;
            let idx = row_base + cx as usize * 3;
            for c in 0..3 {
                let bg = rgb_gamma[idx + c] as f32 * (1.0 / 255.0);
                let blended = (bg * inv_a + s[c] * a).clamp(0.0, 1.0);
                rgb_gamma[idx + c] = (blended * 255.0 + 0.5) as u8;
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
    let path = dir.join(format!("{stem}.toml"));
    if path.exists() {
        std::fs::remove_file(path)?;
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
        // Normalized positions match identically
        assert!((px as f32 / 1200.0 - ex as f32 / 6000.0).abs() < 1e-4);
        assert!((py as f32 / 800.0 - ey as f32 / 4000.0).abs() < 1e-4);
    }

    #[test]
    fn straight_alpha_composite_u16_and_u8_match() {
        let wm = LoadedWatermark {
            width: 4,
            height: 4,
            // Pure white at 50% alpha
            rgba: [255, 255, 255, 128].repeat(16),
        };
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
        composite_watermark_u16_rgb(&mut buf16, 20, 20, &wm, &cfg);
        composite_watermark_u8_rgb(&mut buf8, 20, 20, &wm, &cfg);

        // Center pixel should be ~50% brightness in both 16-bit and 8-bit
        let idx = (10 * 20 + 10) * 3;
        assert!((buf16[idx] as f32 / 65535.0 - 128.0 / 255.0).abs() < 0.01);
        assert!((buf8[idx] as f32 / 255.0 - 128.0 / 255.0).abs() < 0.01);
        // Corner pixel stays untouched black
        assert_eq!(buf16[0], 0);
        assert_eq!(buf8[0], 0);
    }

    #[test]
    fn watermark_preset_roundtrip_in_temp_dir() {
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
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
