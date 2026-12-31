use crate::error::{Result, TlError};
use crate::ffmpeg::{find_ffmpeg, quiet_command};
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
use std::io::{BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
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

pub const FITS_EXTENSIONS: &[&str] = &["fits", "fit", "fts"];

pub const IMAGE_EXTENSIONS: &[&str] = &["tif", "tiff", "png", "jpg", "jpeg"];

pub fn is_raw_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn is_fits_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| FITS_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let low = ext.to_ascii_lowercase();
            [RAW_EXTENSIONS, FITS_EXTENSIONS, IMAGE_EXTENSIONS]
                .iter()
                .any(|list| list.contains(&low.as_str()))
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
        5
    } else if FITS_EXTENSIONS.contains(&ext.as_str()) {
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
/// keeping the highest-fidelity format (RAW > FITS > TIFF > PNG > JPEG).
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
/// `input_color` applies to TIFF, PNG and JPEG only; FITS is always linear.
pub fn decode_frame(path: &Path, input_color: InputColorSpace) -> Result<DecodedFrame> {
    if is_raw_path(path) {
        decode_raw(path)
    } else if is_fits_path(path) {
        crate::fits::decode_fits(path)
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
    /// Linear 32-bit float FITS. Output gamma and watermark do not apply. The pipeline works
    /// in 16 bits, so the values carry 16-bit precision.
    Fits32,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Tiff16 => "tif",
            OutputFormat::Png16 => "png",
            OutputFormat::Jpeg8 => "jpg",
            OutputFormat::Fits32 => "fits",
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

/// Save a `LinearImage` to 16-bit TIFF, 16-bit PNG, 8-bit JPEG or 32-bit float FITS with chosen gamma & exposure.
pub fn save_image(
    image: &LinearImage,
    path: &Path,
    format: OutputFormat,
    gamma: OutputGamma,
    exposure_stops: f32,
) -> Result<()> {
    save_image_with_watermark(image, path, format, gamma, exposure_stops, None)
}

type EncodeResult = std::result::Result<(), Box<dyn std::error::Error>>;

/// Creates `path` and lets `encode` write the picture. The end of the file is written here and
/// checked: a `BufWriter` that is only dropped hides that the disk is full.
pub(crate) fn write_image_file(
    path: &Path,
    encode: impl FnOnce(&mut BufWriter<File>) -> EncodeResult,
) -> Result<()> {
    write_checked(BufWriter::new(File::create(path)?), encode).map_err(|e| TlError::ImageEncode {
        path: path.to_path_buf(),
        message: e.to_string(),
    })
}

fn write_checked<W: Write>(mut out: W, encode: impl FnOnce(&mut W) -> EncodeResult) -> EncodeResult {
    encode(&mut out)?;
    Ok(out.flush()?)
}

fn write_tiff16<W: Write + Seek>(out: &mut W, width: u32, height: u32, data: &[u16]) -> EncodeResult {
    let mut encoder = tiff::encoder::TiffEncoder::new(out)?;
    Ok(encoder.write_image::<tiff::encoder::colortype::RGB16>(width, height, data)?)
}

/// Writes the picture and the end chunk, which the writer would otherwise write unchecked.
pub(crate) fn write_png<W: Write>(encoder: png::Encoder<'_, W>, bytes: &[u8]) -> EncodeResult {
    let mut writer = encoder.write_header()?;
    writer.write_image_data(bytes)?;
    Ok(writer.finish()?)
}

fn write_jpeg8<W: Write>(out: &mut W, width: u32, height: u32, bytes: &[u8]) -> EncodeResult {
    let encoder = image::codecs::jpeg::JpegEncoder::new(out);
    Ok(image::ImageEncoder::write_image(encoder, bytes, width, height, image::ExtendedColorType::Rgb8)?)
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
            if passthrough_linear {
                write_image_file(path, |out| write_tiff16(out, image.width, image.height, &image.data))?;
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
                write_image_file(path, |out| write_tiff16(out, image.width, image.height, &encoded))?;
            }
        }
        OutputFormat::Png16 => {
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
            write_image_file(path, |out| {
                let mut encoder = png::Encoder::new(out, image.width, image.height);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Sixteen);
                encoder.set_compression(png::Compression::Fast);
                write_png(encoder, &bytes)
            })?;
        }
        OutputFormat::Fits32 => crate::fits::write_fits(path, image, gain, &[])?,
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
            write_image_file(path, |out| write_jpeg8(out, image.width, image.height, &bytes))?;
        }
    }
    Ok(())
}

/// Optional direct FFmpeg pipe video codec selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    /// H.264 MP4 (widely playable)
    H264Mp4,
    /// H.265 / HEVC 10-bit MP4 (high quality, compact)
    Hevc10Mp4,
    /// Apple ProRes 422 `.mov` (10-bit editing master for DaVinci / Premiere)
    ProRes422Hq,
}

impl VideoCodec {
    /// Recommended container extension for this codec (`mp4` or `mov`).
    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::H264Mp4 | VideoCodec::Hevc10Mp4 => "mp4",
            VideoCodec::ProRes422Hq => "mov",
        }
    }
}

/// Target output resolution preset for FFmpeg video export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoResolution {
    /// Keep native source frame dimensions (rounded to even pixels).
    #[default]
    Original,
    /// 4K UHD (3840px long edge, or 3840x2160 / 2160x3840 with aspect preset).
    Uhd4k,
    /// 1440p QHD (2560px long edge, or 2560x1440 / 1440x2560 with aspect preset).
    Qhd1440p,
    /// 1080p Full HD (1920px long edge, or 1920x1080 / 1080x1920 with aspect preset).
    Fhd1080p,
    /// Explicit pixel dimensions (clamped to `64..=16384`, rounded to even pixels).
    Custom { width: u32, height: u32 },
}

impl VideoResolution {
    /// Parse a CLI-friendly resolution string (`original`, `4k`, `1440p`, `1080p`, or `WxH`).
    pub fn parse_str(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "original" | "native" | "source" => Some(Self::Original),
            "4k" | "uhd" | "2160p" => Some(Self::Uhd4k),
            "1440p" | "2k" | "qhd" => Some(Self::Qhd1440p),
            "1080p" | "fhd" | "hd" => Some(Self::Fhd1080p),
            _ => {
                let (w_str, h_str) = lower.split_once('x')?;
                let w: u32 = w_str.trim().parse().ok()?;
                let h: u32 = h_str.trim().parse().ok()?;
                if w >= 64 && h >= 64 && w <= 16384 && h <= 16384 {
                    Some(Self::Custom { width: w, height: h })
                } else {
                    None
                }
            }
        }
    }
}

/// Target output aspect ratio for FFmpeg video export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoAspect {
    /// Preserve the source frame's aspect ratio.
    #[default]
    Original,
    /// Standard 16:9 widescreen (YouTube, TV, cinema monitors).
    Widescreen16x9,
    /// Vertical 9:16 (Reels, Shorts, TikTok).
    Vertical9x16,
    /// Portrait 4:5 (Instagram feed).
    Portrait4x5,
}

impl VideoAspect {
    /// Parse a CLI-friendly aspect ratio string (`original`, `16:9`, `9:16`, `4:5`).
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "original" | "native" | "source" => Some(Self::Original),
            "16:9" | "16x9" | "widescreen" => Some(Self::Widescreen16x9),
            "9:16" | "9x16" | "vertical" => Some(Self::Vertical9x16),
            "4:5" | "4x5" | "portrait" => Some(Self::Portrait4x5),
            _ => None,
        }
    }
}

/// How frames are adapted when the target video aspect ratio differs from the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFitMode {
    /// Center-crop to fill the frame with no black bars (recommended for timelapses).
    #[default]
    Crop,
    /// Fit the entire frame inside the target dimensions with black letterbox/pillarbox bars.
    Fit,
}

/// Quality tier controlling FFmpeg CRF / ProRes profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoQuality {
    /// Smaller files, fast sharing (H.264 CRF 20, HEVC CRF 21, ProRes 422 LT).
    Balanced,
    /// Default high quality (H.264 CRF 16, HEVC CRF 17, ProRes 422 HQ).
    #[default]
    High,
    /// Near-lossless archival master (H.264 CRF 12, HEVC CRF 13, ProRes 422 HQ).
    Archival,
}

impl VideoQuality {
    pub fn h264_crf(self) -> &'static str {
        match self {
            VideoQuality::Balanced => "20",
            VideoQuality::High => "16",
            VideoQuality::Archival => "12",
        }
    }

    pub fn hevc_crf(self) -> &'static str {
        match self {
            VideoQuality::Balanced => "21",
            VideoQuality::High => "17",
            VideoQuality::Archival => "13",
        }
    }

    pub fn prores_profile(self) -> &'static str {
        match self {
            VideoQuality::Balanced => "1", // ProRes 422 LT
            VideoQuality::High | VideoQuality::Archival => "3", // ProRes 422 HQ
        }
    }

    pub fn summary_for(self, codec: VideoCodec) -> &'static str {
        match codec {
            VideoCodec::H264Mp4 => match self {
                VideoQuality::Balanced => "CRF 20",
                VideoQuality::High => "CRF 16",
                VideoQuality::Archival => "CRF 12",
            },
            VideoCodec::Hevc10Mp4 => match self {
                VideoQuality::Balanced => "CRF 21",
                VideoQuality::High => "CRF 17",
                VideoQuality::Archival => "CRF 13",
            },
            VideoCodec::ProRes422Hq => match self {
                VideoQuality::Balanced => "422 LT",
                VideoQuality::High | VideoQuality::Archival => "422 HQ",
            },
        }
    }
}

#[inline]
fn round_even(v: u32) -> u32 {
    v.max(2) & !1
}

/// Compute the final even-pixel output dimensions `(width, height)` for a video export.
pub fn resolve_video_dimensions(
    src_w: u32,
    src_h: u32,
    resolution: VideoResolution,
    aspect: VideoAspect,
) -> (u32, u32) {
    let sw = src_w.max(2);
    let sh = src_h.max(2);
    match resolution {
        VideoResolution::Custom { width, height } => (
            round_even(width.clamp(64, 16384)),
            round_even(height.clamp(64, 16384)),
        ),
        VideoResolution::Original => match aspect {
            VideoAspect::Original => (round_even(sw), round_even(sh)),
            VideoAspect::Widescreen16x9 => largest_box_with_aspect(sw, sh, 16, 9),
            VideoAspect::Vertical9x16 => largest_box_with_aspect(sw, sh, 9, 16),
            VideoAspect::Portrait4x5 => largest_box_with_aspect(sw, sh, 4, 5),
        },
        VideoResolution::Uhd4k => preset_dims_for_aspect(sw, sh, 3840, 2160, 2700, aspect),
        VideoResolution::Qhd1440p => preset_dims_for_aspect(sw, sh, 2560, 1440, 1800, aspect),
        VideoResolution::Fhd1080p => preset_dims_for_aspect(sw, sh, 1920, 1080, 1350, aspect),
    }
}

fn largest_box_with_aspect(src_w: u32, src_h: u32, ar_w: u32, ar_h: u32) -> (u32, u32) {
    let (sw, sh) = (src_w as f64, src_h as f64);
    let target = (ar_w as f64) / (ar_h as f64);
    let (w, h) = if sw / sh > target {
        ((sh * target).round() as u32, src_h)
    } else {
        (src_w, (sw / target).round() as u32)
    };
    (round_even(w), round_even(h))
}

fn preset_dims_for_aspect(
    src_w: u32,
    src_h: u32,
    long_16_9: u32,
    short_16_9: u32,
    height_4_5: u32,
    aspect: VideoAspect,
) -> (u32, u32) {
    match aspect {
        VideoAspect::Original => {
            if src_w >= src_h {
                let h = ((long_16_9 as f64) * (src_h as f64) / (src_w as f64)).round() as u32;
                (round_even(long_16_9), round_even(h))
            } else {
                let w = ((long_16_9 as f64) * (src_w as f64) / (src_h as f64)).round() as u32;
                (round_even(w), round_even(long_16_9))
            }
        }
        VideoAspect::Widescreen16x9 => (round_even(long_16_9), round_even(short_16_9)),
        VideoAspect::Vertical9x16 => (round_even(short_16_9), round_even(long_16_9)),
        VideoAspect::Portrait4x5 => (round_even(short_16_9), round_even(height_4_5)),
    }
}

/// Build the FFmpeg `-vf` filter graph for scaling, aspect-ratio cropping/padding, and BT.709 tagging.
pub fn build_video_filter_graph(
    src_w: u32,
    src_h: u32,
    resolution: VideoResolution,
    aspect: VideoAspect,
    fit_mode: VideoFitMode,
    gamma: OutputGamma,
) -> String {
    let color_trc = match gamma {
        OutputGamma::Srgb => "iec61966-2-1",
        OutputGamma::Rec709 => "bt709",
        OutputGamma::Linear => "linear",
    };
    let setparams = format!(
        "setparams=colorspace=bt709:color_primaries=bt709:color_trc={color_trc}:range=tv"
    );
    let (dst_w, dst_h) = resolve_video_dimensions(src_w, src_h, resolution, aspect);

    if resolution == VideoResolution::Original && aspect == VideoAspect::Original {
        return format!(
            "scale=trunc(iw/2)*2:trunc(ih/2)*2:out_color_matrix=bt709:out_range=tv,{setparams}"
        );
    }

    let same_aspect = aspect == VideoAspect::Original
        && !matches!(resolution, VideoResolution::Custom { .. });
    if same_aspect {
        return format!(
            "scale={dst_w}:{dst_h}:flags=lanczos:out_color_matrix=bt709:out_range=tv,{setparams}"
        );
    }

    match fit_mode {
        VideoFitMode::Crop => format!(
            "scale={dst_w}:{dst_h}:flags=lanczos:force_original_aspect_ratio=increase:out_color_matrix=bt709:out_range=tv,crop={dst_w}:{dst_h},{setparams}"
        ),
        VideoFitMode::Fit => format!(
            "scale={dst_w}:{dst_h}:flags=lanczos:force_original_aspect_ratio=decrease:out_color_matrix=bt709:out_range=tv,pad={dst_w}:{dst_h}:(ow-iw)/2:(oh-ih)/2:black,{setparams}"
        ),
    }
}

static TMP_VIDEO_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn video_temp_path(output_path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    if let Some(stem) = output_path.file_stem() {
        name.push(stem);
    } else {
        name.push("video");
    }
    let n = TMP_VIDEO_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    name.push(format!(".tlstack-{}-{n}", std::process::id()));
    if let Some(ext) = output_path.extension() {
        name.push(".");
        name.push(ext);
    }
    output_path.with_file_name(name)
}

/// Streams stacked frames directly into `ffmpeg` stdin via a temporary sibling file, renamed on
/// success so cancelled or failed runs never leave a short video under `output_path`.
pub struct FfmpegVideoWriter {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr_handle: Option<JoinHandle<String>>,
    output_path: PathBuf,
    temp_path: PathBuf,
    finished: bool,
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
        Self::spawn_with_options(
            &find_ffmpeg(None).ok_or(TlError::FfmpegMissing)?,
            output_path,
            width,
            height,
            fps,
            codec,
            VideoResolution::Original,
            VideoAspect::Original,
            VideoFitMode::Crop,
            VideoQuality::High,
            gamma,
            exposure_stops,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_options(
        exe: &Path,
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        codec: VideoCodec,
        resolution: VideoResolution,
        aspect: VideoAspect,
        fit_mode: VideoFitMode,
        quality: VideoQuality,
        gamma: OutputGamma,
        exposure_stops: f32,
    ) -> Result<Self> {
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let mut cmd = quiet_command(exe);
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

        let color_trc = match gamma {
            OutputGamma::Srgb => "iec61966-2-1",
            OutputGamma::Rec709 => "bt709",
            OutputGamma::Linear => "linear",
        };
        let vf = build_video_filter_graph(width, height, resolution, aspect, fit_mode, gamma);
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
                    quality.h264_crf(),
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
                    quality.hevc_crf(),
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
                    quality.prores_profile(),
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

        let temp_path = video_temp_path(output_path);
        cmd.arg(&temp_path)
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
            output_path: output_path.to_path_buf(),
            temp_path,
            finished: false,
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
        std::fs::rename(&self.temp_path, &self.output_path)?;
        self.finished = true;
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
        if !self.finished {
            let _ = std::fs::remove_file(&self.temp_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_video_writer_removes_temp_file_and_keeps_target() {
        let dir = std::env::temp_dir().join(format!(
            "tlstack_video_tmp_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("timelapse.mp4");
        let tmp = video_temp_path(&target);
        assert_eq!(tmp.parent(), target.parent());
        assert_eq!(tmp.extension(), target.extension());
        assert_ne!(tmp, target);
        std::fs::write(&tmp, b"partial").unwrap();
        let child = if cfg!(windows) {
            quiet_command(Path::new("cmd")).args(["/C", "exit 0"]).spawn().unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let writer = FfmpegVideoWriter {
            child,
            stdin: None,
            stderr_handle: None,
            output_path: target.clone(),
            temp_path: tmp.clone(),
            finished: false,
            width: 1,
            height: 1,
            gamma: OutputGamma::Srgb,
            lut_u16: Box::new([0u16; 65536]),
            frame_buf: Vec::new(),
        };
        drop(writer);
        assert!(!tmp.exists());
        assert!(!target.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A disk with room for `room` bytes.
    struct SmallDisk {
        file: std::io::Cursor<Vec<u8>>,
        room: usize,
    }

    impl Write for SmallDisk {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.room - self.file.position() as usize);
            if n == 0 && !buf.is_empty() {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            self.file.write(&buf[..n])
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for SmallDisk {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.file.seek(pos)
        }
    }

    #[test]
    fn a_full_disk_is_an_error_for_every_missing_byte() {
        type Encode = fn(&mut BufWriter<SmallDisk>) -> EncodeResult;
        let encoders: [(&str, Encode); 3] = [
            ("tiff", |out| write_tiff16(out, 8, 6, &[1000; 144])),
            ("png", |out| {
                let mut encoder = png::Encoder::new(out, 8, 6);
                encoder.set_color(png::ColorType::Rgb);
                write_png(encoder, &[90; 144])
            }),
            ("jpeg", |out| write_jpeg8(out, 8, 6, &[90; 144])),
        ];
        for (name, encode) in encoders {
            let save = |room: usize| {
                let mut size = 0;
                let disk = SmallDisk { file: Default::default(), room };
                let result = write_checked(BufWriter::new(disk), |out| {
                    encode(out)?;
                    out.flush()?;
                    size = out.get_ref().file.get_ref().len();
                    Ok(())
                });
                (result.is_ok(), size)
            };
            let (ok, size) = save(1 << 20);
            assert!(ok && size > 100, "{name}: {size} bytes");
            assert!(save(size).0, "{name}: exactly enough room");
            for room in 0..size {
                let disk = SmallDisk { file: Default::default(), room };
                assert!(write_checked(BufWriter::new(disk), encode).is_err(), "{name}: {room} of {size} bytes");
            }
        }
    }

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

    #[test]
    fn test_resolve_video_dimensions_and_filter_graph() {
        // 24 MP Nikon 3:2 (6016x4016)
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Original, VideoAspect::Original),
            (6016, 4016)
        );
        // Odd source rounded to even
        assert_eq!(
            resolve_video_dimensions(6015, 4015, VideoResolution::Original, VideoAspect::Original),
            (6014, 4014)
        );
        // 4K keeping 3:2 aspect (3840 * 4016 / 6016 = 2563.4 -> even 2562)
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Uhd4k, VideoAspect::Original),
            (3840, 2562)
        );
        // 4K 16:9, 9:16, 4:5
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Uhd4k, VideoAspect::Widescreen16x9),
            (3840, 2160)
        );
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Fhd1080p, VideoAspect::Vertical9x16),
            (1080, 1920)
        );
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Fhd1080p, VideoAspect::Portrait4x5),
            (1080, 1350)
        );
        // Original + 16:9 crops height inside 6016x4016
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Original, VideoAspect::Widescreen16x9),
            (6016, 3384)
        );
        // Custom clamps & rounds to even
        assert_eq!(
            resolve_video_dimensions(6016, 4016, VideoResolution::Custom { width: 1281, height: 721 }, VideoAspect::Original),
            (1280, 720)
        );

        // Filter graphs
        let vf_orig = build_video_filter_graph(
            6016, 4016, VideoResolution::Original, VideoAspect::Original, VideoFitMode::Crop, OutputGamma::Srgb,
        );
        assert!(vf_orig.contains("scale=trunc(iw/2)*2:trunc(ih/2)*2"));
        assert!(!vf_orig.contains("crop="));

        let vf_4k_crop = build_video_filter_graph(
            6016, 4016, VideoResolution::Uhd4k, VideoAspect::Widescreen16x9, VideoFitMode::Crop, OutputGamma::Rec709,
        );
        assert!(vf_4k_crop.contains("scale=3840:2160:flags=lanczos:force_original_aspect_ratio=increase"));
        assert!(vf_4k_crop.contains("crop=3840:2160"));
        assert!(vf_4k_crop.contains("color_trc=bt709"));

        let vf_9x16_fit = build_video_filter_graph(
            6016, 4016, VideoResolution::Fhd1080p, VideoAspect::Vertical9x16, VideoFitMode::Fit, OutputGamma::Srgb,
        );
        assert!(vf_9x16_fit.contains("scale=1080:1920:flags=lanczos:force_original_aspect_ratio=decrease"));
        assert!(vf_9x16_fit.contains("pad=1080:1920:(ow-iw)/2:(oh-ih)/2:black"));

        // CLI string parsers
        assert_eq!(VideoResolution::parse_str("4k"), Some(VideoResolution::Uhd4k));
        assert_eq!(VideoResolution::parse_str("1080p"), Some(VideoResolution::Fhd1080p));
        assert_eq!(VideoResolution::parse_str("1920x1200"), Some(VideoResolution::Custom { width: 1920, height: 1200 }));
        assert_eq!(VideoResolution::parse_str("bad"), None);
        assert_eq!(VideoAspect::parse_str("16:9"), Some(VideoAspect::Widescreen16x9));
        assert_eq!(VideoAspect::parse_str("9:16"), Some(VideoAspect::Vertical9x16));
        assert_eq!(VideoAspect::parse_str("4:5"), Some(VideoAspect::Portrait4x5));
    }
}
