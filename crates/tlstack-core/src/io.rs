use crate::error::{Result, TlError};
use crate::image_buf::{
    float_to_u16, linear_to_rec709, linear_to_srgb, srgb_to_linear, BayerImage, CfaPattern,
    DecodedFrame, LinearImage,
};
use crate::watermark::{
    composite_watermark_u16_rgb, composite_watermark_u8_rgb, LoadedWatermark, WatermarkConfig,
};
use rawler::rawimage::RawPhotometricInterpretation;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::thread::JoinHandle;

fn srgb_u16_to_linear_lut() -> &'static [u16; 65536] {
    static LUT: OnceLock<Box<[u16; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        const INV: f32 = 1.0 / 65535.0;
        let mut table = vec![0u16; 65536].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = float_to_u16(srgb_to_linear(i as f32 * INV));
        }
        table
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact 65536 length"))
    })
}

fn srgb_u8_to_linear_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        const INV: f32 = 1.0 / 255.0;
        let mut table = [0u16; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = float_to_u16(srgb_to_linear(i as f32 * INV));
        }
        table
    })
}

fn build_output_lut_u16(gamma: OutputGamma, exposure_gain: f32) -> Box<[u16; 65536]> {
    const INV: f32 = 1.0 / 65535.0;
    let mut table = vec![0u16; 65536].into_boxed_slice();
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = float_to_u16(apply_output_transfer(i as f32 * INV, gamma, exposure_gain));
    }
    table
        .try_into()
        .unwrap_or_else(|_| unreachable!("exact 65536 length"))
}

fn build_output_lut_u8(gamma: OutputGamma, exposure_gain: f32) -> Box<[u8; 65536]> {
    const INV: f32 = 1.0 / 65535.0;
    let mut table = vec![0u8; 65536].into_boxed_slice();
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = (apply_output_transfer(i as f32 * INV, gamma, exposure_gain) * 255.0 + 0.5) as u8;
    }
    table
        .try_into()
        .unwrap_or_else(|_| unreachable!("exact 65536 length"))
}

pub const RAW_EXTENSIONS: &[&str] = &[
    "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "dng", "raf", "orf", "rw2", "pef", "srw",
    "3fr", "iiq", "rwl",
];

pub const IMAGE_EXTENSIONS: &[&str] = &["tif", "tiff", "png", "jpg", "jpeg"];

pub fn is_raw_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let low = ext.to_ascii_lowercase();
            RAW_EXTENSIONS.contains(&low.as_str()) || IMAGE_EXTENSIONS.contains(&low.as_str())
        })
        .unwrap_or(false)
}

fn format_priority(path: &Path) -> u8 {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if RAW_EXTENSIONS.contains(&ext.as_str()) {
        4
    } else if matches!(ext.as_str(), "tif" | "tiff") {
        3
    } else if ext == "png" {
        2
    } else {
        1
    }
}

/// Discover all supported image frames in a directory, sorted in natural filename order
/// (so `IMG_9.ARW` precedes `IMG_10.ARW`). Automatically ignores saved sky-mask PNG files
/// (e.g. `sky_mask.png`, `*_mask.png`) and deduplicates RAW+JPEG pairs by filename stem,
/// keeping the highest-fidelity format (RAW > TIFF > PNG > JPEG).
pub fn discover_frames_in_dir(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut raw_files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && is_supported_image_path(p) && !is_mask_filename(p))
        .collect();
    raw_files.sort_by(|a, b| natural_cmp_path(a, b));

    let total_found = raw_files.len();
    let mut by_stem: HashMap<String, PathBuf> = HashMap::with_capacity(total_found);
    for path in raw_files {
        let stem_key = path
            .file_stem()
            .and_then(|s| s.to_str())
            .or_else(|| path.file_name().and_then(|s| s.to_str()))
            .unwrap_or("")
            .to_ascii_lowercase();
        match by_stem.get(&stem_key) {
            Some(existing) if format_priority(existing) >= format_priority(&path) => {}
            _ => {
                by_stem.insert(stem_key, path);
            }
        }
    }

    let skipped = total_found.saturating_sub(by_stem.len());
    if skipped > 0 {
        log::info!(
            "Skipped {} lower-priority duplicate frame(s) (e.g. RAW+JPEG pairs) in {}",
            skipped,
            dir.display()
        );
    }

    let mut files: Vec<PathBuf> = by_stem.into_values().collect();
    files.sort_by(|a, b| natural_cmp_path(a, b));
    Ok(files)
}

fn is_mask_filename(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let low = stem.to_ascii_lowercase();
    low == "sky_mask" || low == "mask" || low.ends_with("_mask")
}

/// Natural comparison for filenames so numeric indices sort numerically.
pub fn natural_cmp_path(a: &Path, b: &Path) -> std::cmp::Ordering {
    let sa = a
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let sb = b
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    natural_cmp_str(&sa, &sb)
}

fn natural_cmp_str(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.bytes().peekable();
    let mut ib = b.bytes().peekable();
    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na: u128 = 0;
                let mut la = 0usize;
                while let Some(&d) = ia.peek() {
                    if d.is_ascii_digit() {
                        na = na.saturating_mul(10).saturating_add((d - b'0') as u128);
                        la += 1;
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut nb: u128 = 0;
                let mut lb = 0usize;
                while let Some(&d) = ib.peek() {
                    if d.is_ascii_digit() {
                        nb = nb.saturating_mul(10).saturating_add((d - b'0') as u128);
                        lb += 1;
                        ib.next();
                    } else {
                        break;
                    }
                }
                match na.cmp(&nb) {
                    std::cmp::Ordering::Equal => {
                        if la != lb {
                            return la.cmp(&lb);
                        }
                    }
                    ord => return ord,
                }
            }
            (Some(ca), Some(cb)) => {
                if ca != cb {
                    return ca.cmp(&cb);
                }
                ia.next();
                ib.next();
            }
        }
    }
}

/// How standard non-RAW inputs (TIFF/PNG/JPEG) should be linearized on load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InputColorSpace {
    /// Assume sRGB gamma for standard TIFF/PNG/JPEG and convert to linear (recommended for camera/Lightroom exports).
    #[default]
    Srgb,
    /// Input TIFF/PNG is already linear (no inverse gamma applied).
    Linear,
}

/// Decode any supported RAW or standard image file into a `DecodedFrame`.
pub fn decode_frame(path: &Path, input_color: InputColorSpace) -> Result<DecodedFrame> {
    if is_raw_path(path) {
        decode_raw(path)
    } else {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "tif" | "tiff" => decode_tiff(path, input_color).map(DecodedFrame::LinearRgb),
            "png" => decode_png(path, input_color).map(DecodedFrame::LinearRgb),
            _ => decode_generic_image(path, input_color).map(DecodedFrame::LinearRgb),
        }
    }
}

/// Decode a camera RAW file via `rawler` into a pre-demosaic `BayerImage` (or `LinearRgb` for 3-channel LinearRaw).
fn decode_raw(path: &Path) -> Result<DecodedFrame> {
    let raw = rawler::decode_file(path).map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;

    let full_w = raw.width;
    let full_h = raw.height;
    let cpp = raw.cpp;

    // Determine usable active/crop rectangle snapped to even offsets to preserve 2x2 Bayer phase.
    let (crop_x, crop_y, crop_w, crop_h) = if let Some(rect) = raw.crop_area.or(raw.active_area) {
        let x0 = (rect.p.x & !1).min(full_w);
        let y0 = (rect.p.y & !1).min(full_h);
        let w = (rect.d.w.min(full_w.saturating_sub(x0))) & !1;
        let h = (rect.d.h.min(full_h.saturating_sub(y0))) & !1;
        if w >= 16 && h >= 16 {
            (x0, y0, w, h)
        } else {
            (0, 0, full_w & !1, full_h & !1)
        }
    } else {
        (0, 0, full_w & !1, full_h & !1)
    };

    // Extract camera white balance normalized to G = 1.0
    let mut wb = [1.0f32; 3];
    let raw_wb = raw.wb_coeffs;
    if raw_wb[0].is_finite()
        && raw_wb[1].is_finite()
        && raw_wb[2].is_finite()
        && raw_wb[0] > 0.0
        && raw_wb[1] > 0.0
        && raw_wb[2] > 0.0
    {
        wb[0] = raw_wb[0] / raw_wb[1];
        wb[1] = 1.0;
        wb[2] = raw_wb[2] / raw_wb[1];
    } else {
        let nwb = raw.neutralwb();
        if nwb[1] > 0.0 && nwb[0].is_finite() && nwb[2].is_finite() {
            wb[0] = (nwb[0] / nwb[1]).clamp(0.25, 8.0);
            wb[1] = 1.0;
            wb[2] = (nwb[2] / nwb[1]).clamp(0.25, 8.0);
        }
    }

    // Compute 3x3 camera-RGB -> linear sRGB matrix from rawler's normalized cam_to_xyz
    let cam_to_srgb = compute_cam_to_srgb(&raw);

    let pixels_f32 = raw.data.as_f32();

    // 3-channel LinearRaw DNG
    if cpp == 3 {
        let blks = raw.blacklevel.as_bayer_array();
        let whts = raw.whitelevel.as_bayer_array();
        let mut out = vec![0u16; crop_w * crop_h * 3];
        for y in 0..crop_h {
            let sy = y + crop_y;
            for x in 0..crop_w {
                let sx = x + crop_x;
                let src = (sy * full_w + sx) * 3;
                let mut rgb = [0.0f32; 3];
                for c in 0..3 {
                    let span = (whts[c] - blks[c]).max(1.0);
                    rgb[c] = ((pixels_f32[src + c] - blks[c]) / span).max(0.0) * wb[c];
                }
                let sr = (cam_to_srgb[0][0] * rgb[0]
                    + cam_to_srgb[0][1] * rgb[1]
                    + cam_to_srgb[0][2] * rgb[2])
                    .clamp(0.0, 1.0);
                let sg = (cam_to_srgb[1][0] * rgb[0]
                    + cam_to_srgb[1][1] * rgb[1]
                    + cam_to_srgb[1][2] * rgb[2])
                    .clamp(0.0, 1.0);
                let sb = (cam_to_srgb[2][0] * rgb[0]
                    + cam_to_srgb[2][1] * rgb[1]
                    + cam_to_srgb[2][2] * rgb[2])
                    .clamp(0.0, 1.0);
                let dst = (y * crop_w + x) * 3;
                out[dst] = float_to_u16(sr);
                out[dst + 1] = float_to_u16(sg);
                out[dst + 2] = float_to_u16(sb);
            }
        }
        return Ok(DecodedFrame::LinearRgb(LinearImage {
            width: crop_w as u32,
            height: crop_h as u32,
            data: out,
        }));
    }

    // Single-channel Bayer CFA
    let cfa = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) => {
            let shifted = cfg.cfa.shift(crop_x, crop_y);
            if shifted.width != 2 || shifted.height != 2 {
                return Err(TlError::ImageDecode {
                    path: path.to_path_buf(),
                    message: format!(
                        "Unsupported non-2x2 CFA sensor pattern ({}x{}: '{}', e.g. Fuji X-Trans). Only 2x2 Bayer RAW sensors are supported.",
                        shifted.width, shifted.height, shifted.name
                    ),
                });
            }
            parse_cfa_pattern(&shifted.name).ok_or_else(|| TlError::ImageDecode {
                path: path.to_path_buf(),
                message: format!(
                    "Unsupported CFA pattern '{}' (only RGGB, BGGR, GRBG, GBRG Bayer sensors are supported).",
                    shifted.name
                ),
            })?
        }
        RawPhotometricInterpretation::BlackIsZero => {
            // Monochrome raw -> replicate to RGB
            let blks = raw.blacklevel.as_bayer_array();
            let whts = raw.whitelevel.as_bayer_array();
            let span = (whts[0] - blks[0]).max(1.0);
            let mut out = vec![0u16; crop_w * crop_h * 3];
            for y in 0..crop_h {
                let sy = y + crop_y;
                for x in 0..crop_w {
                    let sx = x + crop_x;
                    let v = float_to_u16(((pixels_f32[sy * full_w + sx] - blks[0]) / span).clamp(0.0, 1.0));
                    let dst = (y * crop_w + x) * 3;
                    out[dst] = v;
                    out[dst + 1] = v;
                    out[dst + 2] = v;
                }
            }
            return Ok(DecodedFrame::LinearRgb(LinearImage {
                width: crop_w as u32,
                height: crop_h as u32,
                data: out,
            }));
        }
        other => {
            return Err(TlError::ImageDecode {
                path: path.to_path_buf(),
                message: format!(
                    "Unsupported RAW photometric interpretation ({other:?}, cpp={cpp})."
                ),
            });
        }
    };

    let mut cropped = vec![0.0f32; crop_w * crop_h];
    for y in 0..crop_h {
        let src_start = (y + crop_y) * full_w + crop_x;
        let dst_start = y * crop_w;
        cropped[dst_start..dst_start + crop_w]
            .copy_from_slice(&pixels_f32[src_start..src_start + crop_w]);
    }

    let shifted_bl = raw.blacklevel.shift(crop_x, crop_y);
    let black_levels = shifted_bl.as_bayer_array();
    let white_levels = shift_bayer_array(raw.whitelevel.as_bayer_array(), crop_x, crop_y);

    Ok(DecodedFrame::Bayer(BayerImage {
        width: crop_w as u32,
        height: crop_h as u32,
        cfa,
        data: cropped,
        black_levels,
        white_levels,
        wb_multipliers: wb,
        cam_to_srgb,
    }))
}

fn shift_bayer_array(arr: [f32; 4], dx: usize, dy: usize) -> [f32; 4] {
    let sx0 = dx & 1;
    let sx1 = (dx + 1) & 1;
    let sy0 = (dy & 1) << 1;
    let sy1 = ((dy + 1) & 1) << 1;
    [
        arr[sy0 | sx0],
        arr[sy0 | sx1],
        arr[sy1 | sx0],
        arr[sy1 | sx1],
    ]
}

fn parse_cfa_pattern(name: &str) -> Option<CfaPattern> {
    match name.to_ascii_uppercase().as_str() {
        "RGGB" => Some(CfaPattern::Rggb),
        "BGGR" => Some(CfaPattern::Bggr),
        "GRBG" => Some(CfaPattern::Grbg),
        "GBRG" => Some(CfaPattern::Gbrg),
        _ => None,
    }
}

fn compute_cam_to_srgb(raw: &rawler::RawImage) -> [[f32; 3]; 3] {
    let cam_to_xyz = raw.cam_to_xyz_normalized();
    // Standard XYZ (D65) -> linear sRGB matrix
    const XYZ_TO_SRGB: [[f32; 3]; 3] = [
        [3.2404542, -1.5371385, -0.4985314],
        [-0.969_266, 1.876_010_8, 0.041_556],
        [0.0556434, -0.2040259, 1.0572252],
    ];

    let mut m = [[0.0f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            m[r][c] = XYZ_TO_SRGB[r][0] * cam_to_xyz[0][c]
                + XYZ_TO_SRGB[r][1] * cam_to_xyz[1][c]
                + XYZ_TO_SRGB[r][2] * cam_to_xyz[2][c];
        }
    }

    // Validate matrix sanity (avoid NaN or degenerate matrices from unknown cameras)
    let valid = m
        .iter()
        .flatten()
        .all(|v| v.is_finite() && v.abs() < 10.0)
        && (m[0][0] + m[1][1] + m[2][2]) > 0.5;
    if !valid {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }

    // Normalize rows so white (1, 1, 1) maps cleanly to (1, 1, 1)
    for row in &mut m {
        let sum = row[0] + row[1] + row[2];
        if sum.abs() > 0.1 {
            row[0] /= sum;
            row[1] /= sum;
            row[2] /= sum;
        }
    }
    m
}

/// Decode 16-bit or 8-bit TIFF preserving full 16-bit precision.
fn decode_tiff(path: &Path, input_color: InputColorSpace) -> Result<LinearImage> {
    let file = File::open(path)?;
    let mut decoder = tiff::decoder::Decoder::new(file).map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let (width, height) = decoder.dimensions().map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let colortype = decoder.colortype().map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let decoded = decoder.read_image().map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;

    let n_pix = (width as usize) * (height as usize);
    let mut rgb_u16 = vec![0u16; n_pix * 3];

    match decoded {
        tiff::decoder::DecodingResult::U16(buf) => match (colortype, input_color) {
            (tiff::ColorType::RGB(16), InputColorSpace::Linear) => {
                rgb_u16.copy_from_slice(&buf[..n_pix * 3]);
            }
            (tiff::ColorType::RGB(16), InputColorSpace::Srgb) => {
                let lut = srgb_u16_to_linear_lut();
                rgb_u16
                    .par_iter_mut()
                    .zip(buf[..n_pix * 3].par_iter())
                    .for_each(|(dst, &src)| *dst = lut[src as usize]);
            }
            (tiff::ColorType::RGBA(16), InputColorSpace::Linear) => {
                for i in 0..n_pix {
                    rgb_u16[i * 3] = buf[i * 4];
                    rgb_u16[i * 3 + 1] = buf[i * 4 + 1];
                    rgb_u16[i * 3 + 2] = buf[i * 4 + 2];
                }
            }
            (tiff::ColorType::RGBA(16), InputColorSpace::Srgb) => {
                let lut = srgb_u16_to_linear_lut();
                for i in 0..n_pix {
                    rgb_u16[i * 3] = lut[buf[i * 4] as usize];
                    rgb_u16[i * 3 + 1] = lut[buf[i * 4 + 1] as usize];
                    rgb_u16[i * 3 + 2] = lut[buf[i * 4 + 2] as usize];
                }
            }
            (tiff::ColorType::Gray(16), InputColorSpace::Linear) => {
                for i in 0..n_pix {
                    let v = buf[i];
                    rgb_u16[i * 3] = v;
                    rgb_u16[i * 3 + 1] = v;
                    rgb_u16[i * 3 + 2] = v;
                }
            }
            (tiff::ColorType::Gray(16), InputColorSpace::Srgb) => {
                let lut = srgb_u16_to_linear_lut();
                for i in 0..n_pix {
                    let v = lut[buf[i] as usize];
                    rgb_u16[i * 3] = v;
                    rgb_u16[i * 3 + 1] = v;
                    rgb_u16[i * 3 + 2] = v;
                }
            }
            _ => return decode_generic_image(path, input_color),
        },
        tiff::decoder::DecodingResult::U8(buf) => {
            let lut8 = srgb_u8_to_linear_lut();
            let conv_u8 = |b: u8| -> u16 {
                match input_color {
                    InputColorSpace::Srgb => lut8[b as usize],
                    InputColorSpace::Linear => ((b as u16) << 8) | (b as u16),
                }
            };
            match colortype {
                tiff::ColorType::RGB(8) => {
                    for (i, dst) in rgb_u16.iter_mut().enumerate() {
                        *dst = conv_u8(buf[i]);
                    }
                }
                tiff::ColorType::RGBA(8) => {
                    for i in 0..n_pix {
                        rgb_u16[i * 3] = conv_u8(buf[i * 4]);
                        rgb_u16[i * 3 + 1] = conv_u8(buf[i * 4 + 1]);
                        rgb_u16[i * 3 + 2] = conv_u8(buf[i * 4 + 2]);
                    }
                }
                tiff::ColorType::Gray(8) => {
                    for i in 0..n_pix {
                        let v = conv_u8(buf[i]);
                        rgb_u16[i * 3] = v;
                        rgb_u16[i * 3 + 1] = v;
                        rgb_u16[i * 3 + 2] = v;
                    }
                }
                _ => return decode_generic_image(path, input_color),
            }
        }
        tiff::decoder::DecodingResult::F32(buf) => match colortype {
            tiff::ColorType::RGB(32) => {
                for (i, dst) in rgb_u16.iter_mut().enumerate() {
                    *dst = float_to_u16(buf[i]);
                }
            }
            _ => return decode_generic_image(path, input_color),
        },
        _ => return decode_generic_image(path, input_color),
    }

    Ok(LinearImage {
        width,
        height,
        data: rgb_u16,
    })
}

/// Decode 16-bit or 8-bit PNG cleanly preserving full 16-bit precision.
fn decode_png(path: &Path, input_color: InputColorSpace) -> Result<LinearImage> {
    let file = File::open(path)?;
    let decoder = png::Decoder::new(file);
    let mut reader = decoder.read_info().map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| TlError::ImageDecode {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
    let bytes = &buf[..info.buffer_size()];
    let width = info.width;
    let height = info.height;
    let n_pix = (width as usize) * (height as usize);
    let mut out = vec![0u16; n_pix * 3];

    match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgb, png::BitDepth::Sixteen) => {
            let lut = match input_color {
                InputColorSpace::Srgb => Some(srgb_u16_to_linear_lut()),
                InputColorSpace::Linear => None,
            };
            out.par_iter_mut()
                .zip(bytes.par_chunks_exact(2))
                .for_each(|(dst, pair)| {
                    let raw = u16::from_be_bytes([pair[0], pair[1]]);
                    *dst = match lut {
                        Some(l) => l[raw as usize],
                        None => raw,
                    };
                });
        }
        (png::ColorType::Rgba, png::BitDepth::Sixteen) => {
            let lut = match input_color {
                InputColorSpace::Srgb => Some(srgb_u16_to_linear_lut()),
                InputColorSpace::Linear => None,
            };
            for i in 0..n_pix {
                for c in 0..3 {
                    let b = (i * 4 + c) * 2;
                    let raw = u16::from_be_bytes([bytes[b], bytes[b + 1]]);
                    out[i * 3 + c] = match lut {
                        Some(l) => l[raw as usize],
                        None => raw,
                    };
                }
            }
        }
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            let lut8 = srgb_u8_to_linear_lut();
            for i in 0..(n_pix * 3) {
                let b = bytes[i];
                out[i] = match input_color {
                    InputColorSpace::Srgb => lut8[b as usize],
                    InputColorSpace::Linear => ((b as u16) << 8) | (b as u16),
                };
            }
        }
        (png::ColorType::Rgba, png::BitDepth::Eight) => {
            let lut8 = srgb_u8_to_linear_lut();
            for i in 0..n_pix {
                for c in 0..3 {
                    let b = bytes[i * 4 + c];
                    out[i * 3 + c] = match input_color {
                        InputColorSpace::Srgb => lut8[b as usize],
                        InputColorSpace::Linear => ((b as u16) << 8) | (b as u16),
                    };
                }
            }
        }
        _ => return decode_generic_image(path, input_color),
    }

    Ok(LinearImage {
        width,
        height,
        data: out,
    })
}

fn decode_generic_image(path: &Path, input_color: InputColorSpace) -> Result<LinearImage> {
    let dyn_img = image::open(path).map_err(|e| TlError::ImageDecode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let rgb16 = dyn_img.to_rgb16();
    let (width, height) = rgb16.dimensions();
    let mut data = rgb16.into_raw();
    if input_color == InputColorSpace::Srgb {
        let lut = srgb_u16_to_linear_lut();
        data.par_iter_mut().for_each(|v| *v = lut[*v as usize]);
    }
    Ok(LinearImage {
        width,
        height,
        data,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputFormat {
    Tiff16,
    Png16,
    Jpeg8,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Tiff16 => "tif",
            OutputFormat::Png16 => "png",
            OutputFormat::Jpeg8 => "jpg",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputGamma {
    /// Standard sRGB transfer curve (recommended for Lightroom, Premiere, web).
    #[default]
    Srgb,
    /// Rec.709 video transfer curve (recommended for DaVinci Resolve / video grading).
    Rec709,
    /// Pure linear 16-bit (for astro post-processing / PixInsight / ACES).
    Linear,
}

#[inline]
pub fn apply_output_transfer(linear_val: f32, gamma: OutputGamma, exposure_gain: f32) -> f32 {
    let v = (linear_val * exposure_gain).clamp(0.0, 1.0);
    match gamma {
        OutputGamma::Srgb => linear_to_srgb(v),
        OutputGamma::Rec709 => linear_to_rec709(v),
        OutputGamma::Linear => v,
    }
}

/// Save a `LinearImage` to 16-bit TIFF, 16-bit PNG, or 8-bit JPEG with chosen gamma & exposure.
pub fn save_image(
    image: &LinearImage,
    path: &Path,
    format: OutputFormat,
    gamma: OutputGamma,
    exposure_stops: f32,
) -> Result<()> {
    save_image_with_watermark(image, path, format, gamma, exposure_stops, None)
}

/// Save a `LinearImage` to disk, optionally compositing a watermark in output gamma/sRGB space
/// (straight-alpha) as the final step before encoding.
pub fn save_image_with_watermark(
    image: &LinearImage,
    path: &Path,
    format: OutputFormat,
    gamma: OutputGamma,
    exposure_stops: f32,
    watermark: Option<(&LoadedWatermark, &WatermarkConfig)>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let gain = 2.0f32.powf(exposure_stops);
    let active_wm = watermark.filter(|(_, cfg)| cfg.is_active());
    let passthrough_linear =
        gamma == OutputGamma::Linear && exposure_stops.abs() < 1e-4 && active_wm.is_none();

    match format {
        OutputFormat::Tiff16 => {
            let file = File::create(path)?;
            let mut encoder = tiff::encoder::TiffEncoder::new(BufWriter::new(file)).map_err(|e| {
                TlError::ImageEncode {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                }
            })?;
            if passthrough_linear {
                encoder
                    .write_image::<tiff::encoder::colortype::RGB16>(
                        image.width,
                        image.height,
                        &image.data,
                    )
                    .map_err(|e| TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: e.to_string(),
                    })?;
            } else {
                let mut encoded: Vec<u16> =
                    if gamma == OutputGamma::Linear && exposure_stops.abs() < 1e-4 {
                        image.data.clone()
                    } else {
                        let lut = build_output_lut_u16(gamma, gain);
                        image.data.par_iter().map(|&v| lut[v as usize]).collect()
                    };
                if let Some((wm, wm_cfg)) = active_wm {
                    composite_watermark_u16_rgb(
                        &mut encoded,
                        image.width,
                        image.height,
                        wm,
                        wm_cfg,
                        gamma,
                    );
                }
                encoder
                    .write_image::<tiff::encoder::colortype::RGB16>(
                        image.width,
                        image.height,
                        &encoded,
                    )
                    .map_err(|e| TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: e.to_string(),
                    })?;
            }
        }
        OutputFormat::Png16 => {
            let file = File::create(path)?;
            let mut encoder = png::Encoder::new(BufWriter::new(file), image.width, image.height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Sixteen);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder.write_header().map_err(|e| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
            let mut bytes = vec![0u8; image.data.len() * 2];
            if let Some((wm, wm_cfg)) = active_wm {
                let mut encoded: Vec<u16> =
                    if gamma == OutputGamma::Linear && exposure_stops.abs() < 1e-4 {
                        image.data.clone()
                    } else {
                        let lut = build_output_lut_u16(gamma, gain);
                        image.data.par_iter().map(|&v| lut[v as usize]).collect()
                    };
                composite_watermark_u16_rgb(
                    &mut encoded,
                    image.width,
                    image.height,
                    wm,
                    wm_cfg,
                    gamma,
                );
                bytes
                    .par_chunks_exact_mut(2)
                    .zip(encoded.par_iter())
                    .for_each(|(dst, &v)| dst.copy_from_slice(&v.to_be_bytes()));
            } else if passthrough_linear {
                bytes
                    .par_chunks_exact_mut(2)
                    .zip(image.data.par_iter())
                    .for_each(|(dst, &v)| dst.copy_from_slice(&v.to_be_bytes()));
            } else {
                let lut = build_output_lut_u16(gamma, gain);
                bytes
                    .par_chunks_exact_mut(2)
                    .zip(image.data.par_iter())
                    .for_each(|(dst, &v)| dst.copy_from_slice(&lut[v as usize].to_be_bytes()));
            }
            writer
                .write_image_data(&bytes)
                .map_err(|e| TlError::ImageEncode {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                })?;
        }
        OutputFormat::Jpeg8 => {
            let lut = build_output_lut_u8(gamma, gain);
            let mut bytes: Vec<u8> = image.data.par_iter().map(|&v| lut[v as usize]).collect();
            if let Some((wm, wm_cfg)) = active_wm {
                composite_watermark_u8_rgb(
                    &mut bytes,
                    image.width,
                    image.height,
                    wm,
                    wm_cfg,
                    gamma,
                );
            }
            let img_buf: image::RgbImage =
                image::ImageBuffer::from_raw(image.width, image.height, bytes).ok_or_else(|| {
                    TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: "Failed to build RGB8 buffer".into(),
                    }
                })?;
            img_buf.save(path).map_err(|e| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
        }
    }
    Ok(())
}

/// Optional direct FFmpeg pipe video codec selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    /// H.264 10-bit/8-bit MP4 (CRF 16, widely playable)
    H264Mp4,
    /// H.265 / HEVC 10-bit MP4 (high quality, compact)
    Hevc10Mp4,
    /// Apple ProRes 422 HQ `.mov` (10-bit editing master for DaVinci / Premiere)
    ProRes422Hq,
}

/// Streams stacked frames directly into `ffmpeg` stdin without writing temporary files.
pub struct FfmpegVideoWriter {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr_handle: Option<JoinHandle<String>>,
    width: u32,
    height: u32,
    gamma: OutputGamma,
    lut_u16: Box<[u16; 65536]>,
    frame_buf: Vec<u8>,
}

impl FfmpegVideoWriter {
    pub fn spawn(
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        codec: VideoCodec,
        gamma: OutputGamma,
        exposure_stops: f32,
    ) -> Result<Self> {
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-y",
            "-nostats",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb48le",
            "-s",
            &format!("{}x{}", width, height),
            "-r",
            &fps.max(1).to_string(),
            "-i",
            "-",
        ]);

        // Ensure even dimensions and BT.709 color conversion matrix + frame metadata for YUV codecs
        let color_trc = match gamma {
            OutputGamma::Srgb => "iec61966-2-1",
            OutputGamma::Rec709 => "bt709",
            OutputGamma::Linear => "linear",
        };
        let vf = format!(
            "scale=trunc(iw/2)*2:trunc(ih/2)*2:out_color_matrix=bt709:out_range=tv,setparams=colorspace=bt709:color_primaries=bt709:color_trc={color_trc}:range=tv"
        );
        match codec {
            VideoCodec::H264Mp4 => {
                cmd.args([
                    "-vf",
                    &vf,
                    "-c:v",
                    "libx264",
                    "-preset",
                    "medium",
                    "-crf",
                    "16",
                    "-pix_fmt",
                    "yuv420p",
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    color_trc,
                    "-color_range",
                    "tv",
                    "-movflags",
                    "+faststart",
                ]);
            }
            VideoCodec::Hevc10Mp4 => {
                cmd.args([
                    "-vf",
                    &vf,
                    "-c:v",
                    "libx265",
                    "-preset",
                    "medium",
                    "-crf",
                    "17",
                    "-pix_fmt",
                    "yuv420p10le",
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    color_trc,
                    "-color_range",
                    "tv",
                    "-movflags",
                    "+faststart",
                ]);
            }
            VideoCodec::ProRes422Hq => {
                cmd.args([
                    "-vf",
                    &vf,
                    "-c:v",
                    "prores_ks",
                    "-profile:v",
                    "3",
                    "-pix_fmt",
                    "yuv422p10le",
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    color_trc,
                    "-color_range",
                    "tv",
                ]);
            }
        }

        cmd.arg(output_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| TlError::Ffmpeg(format!("Failed to launch ffmpeg: {e}")))?;
        let stdin = child.stdin.take();
        let stderr_handle = child.stderr.take().map(|stderr| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stderr.take(65536).read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            })
        });

        let lut_u16 = build_output_lut_u16(gamma, 2.0f32.powf(exposure_stops));
        let frame_buf = vec![0u8; (width as usize) * (height as usize) * 3 * 2];

        Ok(Self {
            child,
            stdin,
            stderr_handle,
            width,
            height,
            gamma,
            lut_u16,
            frame_buf,
        })
    }

    fn collect_stderr_and_wait(&mut self) -> (Option<ExitStatus>, String) {
        drop(self.stdin.take());
        let status = self.child.wait().ok();
        let stderr = self
            .stderr_handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        (status, stderr)
    }

    pub fn write_frame(&mut self, image: &LinearImage) -> Result<()> {
        self.write_frame_with_watermark(image, None)
    }

    pub fn write_frame_with_watermark(
        &mut self,
        image: &LinearImage,
        watermark: Option<(&LoadedWatermark, &WatermarkConfig)>,
    ) -> Result<()> {
        if image.width != self.width || image.height != self.height {
            return Err(TlError::DimensionMismatch {
                expected_w: self.width,
                expected_h: self.height,
                got_w: image.width,
                got_h: image.height,
            });
        }
        let expected_bytes = image.data.len() * 2;
        if self.frame_buf.len() != expected_bytes {
            self.frame_buf.resize(expected_bytes, 0);
        }
        let lut = &self.lut_u16;
        let row_samples = (self.width as usize) * 3;
        let row_bytes = row_samples * 2;
        if let Some((wm, wm_cfg)) = watermark.filter(|(_, c)| c.is_active()) {
            let mut encoded: Vec<u16> = image.data.par_iter().map(|&v| lut[v as usize]).collect();
            composite_watermark_u16_rgb(
                &mut encoded,
                self.width,
                self.height,
                wm,
                wm_cfg,
                self.gamma,
            );
            self.frame_buf
                .par_chunks_exact_mut(row_bytes)
                .zip(encoded.par_chunks_exact(row_samples))
                .for_each(|(dst_row, src_row)| {
                    for (dst, &v) in dst_row.as_chunks_mut::<2>().0.iter_mut().zip(src_row.iter()) {
                        *dst = v.to_le_bytes();
                    }
                });
        } else {
            self.frame_buf
                .par_chunks_exact_mut(row_bytes)
                .zip(image.data.par_chunks_exact(row_samples))
                .for_each(|(dst_row, src_row)| {
                    for (dst, &v) in dst_row.as_chunks_mut::<2>().0.iter_mut().zip(src_row.iter()) {
                        *dst = lut[v as usize].to_le_bytes();
                    }
                });
        }
        let write_res = {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| TlError::Ffmpeg("FFmpeg stdin already closed".into()))?;
            stdin.write_all(&self.frame_buf)
        };
        if let Err(e) = write_res {
            let (status, stderr) = self.collect_stderr_and_wait();
            let detail = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("");
            return Err(match (detail.is_empty(), status) {
                (false, Some(st)) => TlError::Ffmpeg(format!(
                    "Failed writing frame to ffmpeg ({e}); ffmpeg {st}: {detail}"
                )),
                (false, None) => TlError::Ffmpeg(format!(
                    "Failed writing frame to ffmpeg ({e}); ffmpeg stderr: {detail}"
                )),
                (true, Some(st)) => TlError::Ffmpeg(format!(
                    "Failed writing frame to ffmpeg ({e}); ffmpeg exited with {st}"
                )),
                (true, None) => {
                    TlError::Ffmpeg(format!("Failed writing frame to ffmpeg: {e}"))
                }
            });
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        let (status_opt, stderr) = self.collect_stderr_and_wait();
        let status = status_opt
            .ok_or_else(|| TlError::Ffmpeg("Failed waiting for ffmpeg process".into()))?;
        if !status.success() {
            let detail = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("");
            return Err(TlError::Ffmpeg(format!(
                "ffmpeg exited with {status}: {detail}"
            )));
        }
        Ok(())
    }
}

impl Drop for FfmpegVideoWriter {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
        if let Some(h) = self.stderr_handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cfa_pattern_rejects_non_bayer() {
        assert_eq!(parse_cfa_pattern("RGGB"), Some(CfaPattern::Rggb));
        assert_eq!(parse_cfa_pattern("bggr"), Some(CfaPattern::Bggr));
        assert_eq!(parse_cfa_pattern("GRBG"), Some(CfaPattern::Grbg));
        assert_eq!(parse_cfa_pattern("GBRG"), Some(CfaPattern::Gbrg));
        // Fuji X-Trans 6x6 pattern must be rejected instead of falling back to RGGB
        assert_eq!(
            parse_cfa_pattern("RBGBRGGRGGBGGBGGRGGRBGBRGBGGRGGBGGBGG"),
            None
        );
        assert_eq!(parse_cfa_pattern("RGGBRGGB"), None);
        assert_eq!(parse_cfa_pattern(""), None);
    }
}
