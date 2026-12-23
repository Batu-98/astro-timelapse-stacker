//! FITS images: a small reader and writer for what astro cameras and stackers exchange.
//!
//! Read: the image in the primary HDU with `BITPIX` 8, 16, 32, -32 or -64, as one plane (mono or
//! Bayer) or three planes (RGB). Written: 32-bit float, linear, one or three planes. Compressed
//! files, extensions and tables are refused with an error that names the file.
//!
//! References: FITS Standard 4.0 (IAU FITS Working Group, 2016). `ROWORDER`, `BAYERPAT`,
//! `XBAYROFF`, `YBAYROFF` and `PEDESTAL` are conventions of capture programs, not of the standard.

use crate::error::{Result, TlError};
use crate::image_buf::{float_to_u16, BayerImage, CfaPattern, DecodedFrame, LinearImage};
use rayon::prelude::*;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

const BLOCK: usize = 2880;
const CARD: usize = 80;
/// Largest header accepted (about 36,000 cards), so a damaged file cannot be read forever.
const MAX_HEADER_BLOCKS: usize = 1000;
/// White level of Bayer frames after scaling; calibration expects sensor-like units, not 0..1.
const BAYER_WHITE: f32 = 65535.0;

#[derive(Clone, Debug, PartialEq)]
pub enum FitsValue {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    None,
}

/// Header cards in file order. When a keyword repeats, the first one counts.
#[derive(Clone, Debug, Default)]
pub struct FitsHeader {
    cards: Vec<(String, FitsValue)>,
}

impl FitsHeader {
    pub fn get(&self, key: &str) -> Option<&FitsValue> {
        self.cards.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        match self.get(key)? {
            FitsValue::Int(v) => Some(*v as f64),
            FitsValue::Float(v) => Some(*v),
            _ => None,
        }
        .filter(|v| v.is_finite())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            FitsValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            FitsValue::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// A decoded image: planes one after another, rows from top to bottom, in the file's own units
/// (after `BZERO`/`BSCALE`). `data / full_scale` is the linear value in `0..1`.
#[derive(Clone, Debug)]
pub struct FitsImage {
    pub width: u32,
    pub height: u32,
    pub planes: u32,
    pub data: Vec<f32>,
    pub full_scale: f32,
    /// Black level in the units of `data`.
    pub pedestal: f32,
    /// Colour pattern of a single-plane Bayer frame, for the top-left corner of `data`.
    pub cfa: Option<CfaPattern>,
    pub header: FitsHeader,
}

fn decode_err(path: &Path, message: impl Into<String>) -> TlError {
    TlError::ImageDecode {
        path: path.to_path_buf(),
        message: message.into(),
    }
}

fn parse_value(text: &str) -> FitsValue {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix('\'') {
        // A doubled quote stands for one quote; a single one ends the string.
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\'' {
                out.push(c);
            } else if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                break;
            }
        }
        return FitsValue::Str(out.trim_end().to_string());
    }
    let text = text.split('/').next().unwrap_or("").trim();
    match text {
        "" => return FitsValue::None,
        "T" => return FitsValue::Bool(true),
        "F" => return FitsValue::Bool(false),
        _ => {}
    }
    if let Ok(v) = text.parse::<i64>() {
        return FitsValue::Int(v);
    }
    // FITS also allows `D` as the exponent letter.
    text.replace(['D', 'd'], "E")
        .parse::<f64>()
        .map_or(FitsValue::None, FitsValue::Float)
}

/// Read header blocks up to `END`; the reader is then at the first data byte.
fn read_header_from(reader: &mut impl Read, path: &Path) -> Result<(FitsHeader, usize)> {
    let mut header = FitsHeader::default();
    let mut block = [0u8; BLOCK];
    for n in 0..MAX_HEADER_BLOCKS {
        reader.read_exact(&mut block).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => decode_err(path, "FITS header has no END card"),
            _ => TlError::Io(e),
        })?;
        if n == 0 && !block.starts_with(b"SIMPLE  =") {
            return Err(decode_err(path, "not a FITS file (no SIMPLE card)"));
        }
        for card in block.as_chunks::<CARD>().0 {
            let key = String::from_utf8_lossy(&card[..8]).trim_end().to_string();
            if key == "END" {
                return Ok((header, (n + 1) * BLOCK));
            }
            if &card[8..10] == b"= " {
                let value = parse_value(&String::from_utf8_lossy(&card[10..]));
                header.cards.push((key, value));
            }
        }
    }
    Err(decode_err(path, "FITS header has no END card"))
}

/// Read only the header.
pub fn read_fits_header(path: &Path) -> Result<FitsHeader> {
    Ok(read_header_from(&mut BufReader::new(File::open(path)?), path)?.0)
}

/// `BAYERPAT` moved by the pattern offsets. It describes the top-left corner of the upright
/// picture (as Siril reads it), which is the top-left corner of our buffer.
fn cfa_pattern(header: &FitsHeader, path: &Path) -> Result<Option<CfaPattern>> {
    let Some(name) = header.get_str("BAYERPAT").map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut p: Vec<char> = name.to_ascii_uppercase().chars().collect();
    let known = ["RGGB", "BGGR", "GRBG", "GBRG"];
    if !known.contains(&p.iter().collect::<String>().as_str()) {
        return Err(decode_err(
            path,
            format!("unsupported BAYERPAT '{name}' (only RGGB, BGGR, GRBG and GBRG are supported)"),
        ));
    }
    let odd = |key: &str| (header.get_f64(key).unwrap_or(0.0).round() as i64).rem_euclid(2) == 1;
    if odd("XBAYROFF") {
        p = vec![p[1], p[0], p[3], p[2]];
    }
    if odd("YBAYROFF") {
        p = vec![p[2], p[3], p[0], p[1]];
    }
    Ok(Some(match p.iter().collect::<String>().as_str() {
        "RGGB" => CfaPattern::Rggb,
        "BGGR" => CfaPattern::Bggr,
        "GRBG" => CfaPattern::Grbg,
        _ => CfaPattern::Gbrg,
    }))
}

/// Value that counts as white for 32-bit and float data, whose type does not tell.
/// Fixed steps, never the maximum of the frame: that would make a sequence flicker.
fn open_ended_full_scale(max: f32, float: bool) -> f32 {
    if float && max <= 2.0 {
        1.0 // already 0..1; interpolation may overshoot a little
    } else if max <= 70_000.0 {
        65535.0
    } else {
        2f32.powi(max.log2().ceil() as i32)
    }
}

/// Read the image of the primary HDU.
pub fn read_fits(path: &Path) -> Result<FitsImage> {
    let err = |m: String| decode_err(path, m);
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let (header, data_start) = read_header_from(&mut reader, path)?;

    if header.get("ZIMAGE") == Some(&FitsValue::Bool(true)) {
        return Err(err("compressed FITS (ZIMAGE) is not supported".into()));
    }
    let axis = |key: &str| {
        header
            .get_i64(key)
            .ok_or_else(|| err(format!("FITS keyword {key} is missing or not a number")))
    };
    let naxis = axis("NAXIS")?;
    if naxis == 0 {
        return Err(err(
            "no image in the primary HDU (NAXIS = 0); compressed files and extensions are not supported".into(),
        ));
    }
    if naxis != 2 && naxis != 3 {
        return Err(err(format!("NAXIS = {naxis} is not supported (2 or 3 expected)")));
    }
    let size = |key: &str| {
        axis(key).and_then(|v| {
            u32::try_from(v)
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| err(format!("{key} = {v} is not a valid image size")))
        })
    };
    let (width, height) = (size("NAXIS1")?, size("NAXIS2")?);
    let planes = if naxis == 3 { size("NAXIS3")? } else { 1 };
    if planes != 1 && planes != 3 {
        return Err(err(format!("NAXIS3 = {planes} is not supported (1 or 3 expected)")));
    }
    let bitpix = axis("BITPIX")?;
    if ![8, 16, 32, -32, -64].contains(&bitpix) {
        return Err(err(format!("BITPIX = {bitpix} is not supported")));
    }
    let bytes_per = bitpix.unsigned_abs() / 8;
    // Checked against the file before anything is allocated.
    let need = (width as u64)
        .checked_mul(height as u64)
        .and_then(|v| v.checked_mul(planes as u64 * bytes_per))
        .unwrap_or(u64::MAX);
    let have = file_len.saturating_sub(data_start as u64);
    if need > have {
        return Err(err(format!("FITS data is cut off: {need} bytes expected, {have} present")));
    }
    let mut raw = vec![0u8; need as usize];
    reader.read_exact(&mut raw)?;

    let cfa = if planes == 1 { cfa_pattern(&header, path)? } else { None };
    let top_down = match header.get_str("ROWORDER").map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("TOP-DOWN") => true,
        Some("BOTTOM-UP") => false,
        // Raw Bayer frames come straight from a camera driver, which delivers the top row first.
        // Everything else follows the standard: the first row is the bottom one.
        _ => cfa.is_some(),
    };

    let bzero = header.get_f64("BZERO").unwrap_or(0.0);
    let bscale = header.get_f64("BSCALE").unwrap_or(1.0);
    if bscale <= 0.0 {
        return Err(err(format!("BSCALE = {bscale} is not supported (a positive value expected)")));
    }
    let blank = header.get_i64("BLANK").filter(|_| bitpix > 0);
    let value = |b: &[u8]| -> f32 {
        let v = match bitpix {
            8 => b[0] as f64,
            16 => i16::from_be_bytes([b[0], b[1]]) as f64,
            32 => i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64,
            -32 => f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64,
            _ => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        };
        let physical = (v * bscale + bzero) as f32;
        // Undefined pixels (NaN, BLANK) become black.
        if !physical.is_finite() || blank.is_some_and(|n| n as f64 == v) {
            0.0
        } else {
            physical
        }
    };
    let (w, h, step) = (width as usize, height as usize, bytes_per as usize);
    let mut data = vec![0.0f32; w * h * planes as usize];
    data.par_chunks_mut(w).enumerate().for_each(|(row, out)| {
        let (plane, y) = (row / h, row % h);
        let src_y = if top_down { y } else { h - 1 - y };
        let start = (plane * h + src_y) * w * step;
        for (dst, b) in out.iter_mut().zip(raw[start..].chunks_exact(step)) {
            *dst = value(b);
        }
    });

    let full_scale = match bitpix {
        8 => (255.0 * bscale + bzero) as f32,
        16 => (32767.0 * bscale + bzero) as f32,
        _ => {
            let max = data.par_iter().copied().reduce(|| 0.0, f32::max);
            let full = open_ended_full_scale(max, bitpix < 0 || bscale.fract() != 0.0);
            log::info!("{}: white level {full} (largest value {max})", path.display());
            full
        }
    };
    if !full_scale.is_finite() || full_scale <= 0.0 {
        return Err(err(format!("BZERO = {bzero} with BSCALE = {bscale} leaves no usable range")));
    }
    // Programs disagree on the sign. In 0..1 data the keyword is still in 16-bit units.
    let mut pedestal = header.get_f64("PEDESTAL").unwrap_or(0.0).abs() as f32;
    if full_scale <= 1.0 && pedestal > 1.0 {
        pedestal /= 65535.0;
    }
    if pedestal >= full_scale {
        log::warn!("{}: PEDESTAL {pedestal} is above the white level, ignored", path.display());
        pedestal = 0.0;
    }
    Ok(FitsImage {
        width,
        height,
        planes,
        data,
        full_scale,
        pedestal,
        cfa,
        header,
    })
}

/// Decode a FITS file for the pipeline: Bayer frames stay undebayered, mono becomes R = G = B.
pub fn decode_fits(path: &Path) -> Result<DecodedFrame> {
    let mut img = read_fits(path)?;
    if let Some(cfa) = img.cfa {
        let k = BAYER_WHITE / img.full_scale;
        img.data.par_iter_mut().for_each(|v| *v *= k);
        return Ok(DecodedFrame::Bayer(BayerImage {
            width: img.width,
            height: img.height,
            cfa,
            data: img.data,
            black_levels: [img.pedestal * k; 4],
            white_levels: [BAYER_WHITE; 4],
            wb_multipliers: [1.0; 3],
            cam_to_srgb: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }));
    }
    let n = img.width as usize * img.height as usize;
    let k = 1.0 / (img.full_scale - img.pedestal);
    let mut out = LinearImage::new_zeroed(img.width, img.height);
    out.data.par_chunks_exact_mut(3).enumerate().for_each(|(i, rgb)| {
        for (c, dst) in rgb.iter_mut().enumerate() {
            let src = if img.planes == 3 { c * n + i } else { i };
            *dst = float_to_u16((img.data[src] - img.pedestal) * k);
        }
    });
    Ok(DecodedFrame::LinearRgb(out))
}

fn card(key: &str, value: &FitsValue) -> [u8; CARD] {
    let text = match value {
        FitsValue::Str(s) if key == "COMMENT" => format!("COMMENT {s}"),
        // 68 characters fit between the quotes.
        FitsValue::Str(s) => {
            let mut quoted = String::new();
            for c in s.chars() {
                let part = if c == '\'' { "''".to_string() } else { c.to_string() };
                if quoted.len() + part.len() > 68 {
                    break;
                }
                quoted.push_str(&part);
            }
            format!("{key:<8}= '{quoted:<8}'")
        }
        FitsValue::Int(v) => format!("{key:<8}= {v:>20}"),
        FitsValue::Float(v) => format!("{key:<8}= {:>20}", format!("{v:.12E}")),
        FitsValue::Bool(v) => format!("{key:<8}= {:>20}", if *v { "T" } else { "F" }),
        FitsValue::None => format!("{key:<8}="),
    };
    let mut out = [b' '; CARD];
    for (dst, c) in out.iter_mut().zip(text.chars()) {
        *dst = if (' '..='~').contains(&c) { c as u8 } else { b'?' };
    }
    out
}

/// Write `image` as linear 32-bit float FITS, multiplied by `gain` and clipped to `0..1`.
/// An image with R = G = B is written as a single plane. `extra` cards go into the header.
pub fn write_fits(
    path: &Path,
    image: &LinearImage,
    gain: f32,
    extra: &[(String, FitsValue)],
) -> Result<()> {
    let mono = image.data.par_chunks_exact(3).all(|p| p[0] == p[1] && p[1] == p[2]);
    let key = |k: &str, v: FitsValue| (k.to_string(), v);
    let mut cards = vec![
        key("SIMPLE", FitsValue::Bool(true)),
        key("BITPIX", FitsValue::Int(-32)),
        key("NAXIS", FitsValue::Int(if mono { 2 } else { 3 })),
        key("NAXIS1", FitsValue::Int(image.width as i64)),
        key("NAXIS2", FitsValue::Int(image.height as i64)),
    ];
    if !mono {
        cards.push(key("NAXIS3", FitsValue::Int(3)));
    }
    cards.push(key("ROWORDER", FitsValue::Str("BOTTOM-UP".into())));
    cards.push(key("CREATOR", FitsValue::Str(format!("tlstack {}", env!("CARGO_PKG_VERSION")))));
    cards.extend_from_slice(extra);

    let mut head: Vec<u8> = cards.iter().flat_map(|(k, v)| card(k, v)).collect();
    head.extend_from_slice(b"END");
    head.resize(head.len().div_ceil(BLOCK) * BLOCK, b' ');

    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(&head)?;
    let w = image.width as usize;
    let mut written = 0usize;
    let mut row = vec![0u8; w * 4];
    for c in 0..if mono { 1 } else { 3 } {
        for src in image.data.chunks_exact(w * 3).rev() {
            for (dst, px) in row.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<3>().0) {
                let v = (px[c] as f32 / 65535.0 * gain).clamp(0.0, 1.0);
                *dst = v.to_be_bytes();
            }
            out.write_all(&row)?;
            written += row.len();
        }
    }
    out.write_all(&vec![0u8; written.div_ceil(BLOCK) * BLOCK - written])?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Write a file from raw card texts and data bytes.
    fn file(tag: &str, cards: &[&str], data: &[u8]) -> Tmp {
        let mut b = Vec::new();
        for c in ["SIMPLE  =                    T"].iter().chain(cards).chain(&["END"]) {
            b.extend_from_slice(format!("{c:<80}").as_bytes());
        }
        b.resize(b.len().div_ceil(BLOCK) * BLOCK, b' ');
        b.extend_from_slice(data);
        let p = std::env::temp_dir().join(format!("tlstack_fits_{tag}_{}.fits", std::process::id()));
        std::fs::write(&p, b).unwrap();
        Tmp(p)
    }

    fn u16_data(v: &[u16]) -> Vec<u8> {
        v.iter().flat_map(|&v| ((v as i32 - 32768) as i16).to_be_bytes()).collect()
    }

    #[test]
    fn unsigned_16_bit_and_row_order() {
        let base = ["BITPIX  = 16", "NAXIS   = 2", "NAXIS1  = 2", "NAXIS2  = 2", "BZERO   = 32768 / unsigned"];
        let data = u16_data(&[0, 1, 1000, 65535]);
        let f = file("u16", &base, &data);
        let img = read_fits(&f.0).unwrap();
        assert_eq!(img.full_scale, 65535.0);
        assert_eq!(img.data, [1000.0, 65535.0, 0.0, 1.0], "the first row is the bottom one");
        let mut cards = base.to_vec();
        cards.push("ROWORDER= 'TOP-DOWN'");
        let f = file("u16_td", &cards, &data);
        assert_eq!(read_fits(&f.0).unwrap().data, [0.0, 1.0, 1000.0, 65535.0]);
        let DecodedFrame::LinearRgb(rgb) = decode_fits(&f.0).unwrap() else { panic!("mono is RGB") };
        assert_eq!(rgb.data, [0, 0, 0, 1, 1, 1, 1000, 1000, 1000, 65535, 65535, 65535]);
    }

    #[test]
    fn other_sample_types() {
        let dims = ["NAXIS   = 2", "NAXIS1  = 2", "NAXIS2  = 1"];
        let read = |tag: &str, bitpix: &str, data: Vec<u8>| {
            let mut c = vec![bitpix];
            c.extend(dims);
            read_fits(&file(tag, &c, &data).0).unwrap()
        };
        let i = read("u8", "BITPIX  = 8", vec![0, 255]);
        assert_eq!((i.full_scale, i.data[1]), (255.0, 255.0));
        let i = read("i32", "BITPIX  = 32", [7i32, 40000].iter().flat_map(|v| v.to_be_bytes()).collect());
        assert_eq!((i.full_scale, i.data[1]), (65535.0, 40000.0));
        let i = read("i32hi", "BITPIX  = 32", [7i32, 200_000].iter().flat_map(|v| v.to_be_bytes()).collect());
        assert_eq!(i.full_scale, 262_144.0);
        let i = read("f32", "BITPIX  = -32", [f32::NAN, 0.25].iter().flat_map(|v| v.to_be_bytes()).collect());
        assert_eq!((i.full_scale, &i.data[..]), (1.0, &[0.0, 0.25][..]));
        let i = read("f64", "BITPIX  = -64", [100.0f64, 30000.0].iter().flat_map(|v| v.to_be_bytes()).collect());
        assert_eq!(i.full_scale, 65535.0);
    }

    #[test]
    fn frames_of_a_sequence_share_one_scale() {
        let cards = ["BITPIX  = -32", "NAXIS   = 2", "NAXIS1  = 2", "NAXIS2  = 1", "DATAMAX = 30000."];
        for max in [20_000.0f32, 65_000.0] {
            let f = file(&format!("scale{max}"), &cards, &[500.0f32, max].map(f32::to_be_bytes).concat());
            assert_eq!(read_fits(&f.0).unwrap().full_scale, 65535.0);
        }
    }

    #[test]
    fn rgb_cube() {
        let cards = ["BITPIX  = 8", "NAXIS   = 3", "NAXIS1  = 1", "NAXIS2  = 2", "NAXIS3  = 3"];
        let f = file("cube", &cards, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(read_fits(&f.0).unwrap().data, [2.0, 1.0, 4.0, 3.0, 6.0, 5.0]);
    }

    /// The same scene stored in both row orders gives the same sensor picture and pattern, for
    /// even and odd heights: `BAYERPAT` always names the corner of the upright picture.
    #[test]
    fn bayer_pattern_does_not_depend_on_row_order() {
        for h in [4usize, 5] {
            let rows: Vec<Vec<u16>> = (0..h).map(|y| (0..4).map(|x| (y * 10 + x) as u16).collect()).collect();
            let n2 = format!("NAXIS2  = {h}");
            let mut decoded = Vec::new();
            for order in ["TOP-DOWN", "BOTTOM-UP", ""] {
                let ro = format!("ROWORDER= '{order}'");
                let mut cards =
                    vec!["BITPIX  = 16", "NAXIS   = 2", "NAXIS1  = 4", &n2, "BZERO   = 32768.0", "BAYERPAT= 'RGGB    '"];
                if !order.is_empty() {
                    cards.push(&ro);
                }
                let mut stored = rows.clone();
                if order == "BOTTOM-UP" {
                    stored.reverse();
                }
                let f = file(&format!("cfa{h}{order}"), &cards, &u16_data(&stored.concat()));
                let DecodedFrame::Bayer(b) = decode_fits(&f.0).unwrap() else { panic!("Bayer expected") };
                assert_eq!((b.cfa, b.white_levels[0]), (CfaPattern::Rggb, 65535.0));
                decoded.push(b.data);
            }
            assert_eq!(decoded[0], rows.concat().iter().map(|&v| v as f32).collect::<Vec<_>>());
            assert!(decoded.iter().all(|d| *d == decoded[0]), "height {h}");
        }
    }

    #[test]
    fn bayer_offsets_and_pedestal() {
        let base = ["BITPIX  = 16", "NAXIS   = 2", "NAXIS1  = 2", "NAXIS2  = 2", "BZERO   = 32768", "BAYERPAT= 'RGGB'"];
        for (extra, want) in [
            ("XBAYROFF= 1", CfaPattern::Grbg),
            ("YBAYROFF= 1", CfaPattern::Gbrg),
            ("PEDESTAL= -100", CfaPattern::Rggb),
        ] {
            let mut c = base.to_vec();
            c.push(extra);
            let f = file(&extra[..8], &c, &u16_data(&[100; 4]));
            let DecodedFrame::Bayer(b) = decode_fits(&f.0).unwrap() else { panic!("Bayer expected") };
            assert_eq!(b.cfa, want);
            assert_eq!(b.black_levels[0], if extra.starts_with("PED") { 100.0 } else { 0.0 });
        }
        let mut c = base.to_vec();
        c[5] = "BAYERPAT= 'XTRANS'";
        assert!(read_fits(&file("xtrans", &c, &[0; 8]).0).unwrap_err().to_string().contains("BAYERPAT"));
    }

    #[test]
    fn bad_files_give_an_error() {
        let d = [0u8; 8];
        let check = |tag: &str, cards: &[&str], word: &str| {
            let f = file(tag, cards, &d);
            let e = read_fits(&f.0).unwrap_err().to_string();
            assert!(e.contains(word) && e.contains("tlstack_fits_"), "{tag}: {e}");
        };
        check("cut", &["BITPIX  = 16", "NAXIS   = 2", "NAXIS1  = 9", "NAXIS2  = 9"], "cut off");
        check("bits", &["BITPIX  = 24", "NAXIS   = 2", "NAXIS1  = 1", "NAXIS2  = 1"], "BITPIX");
        check("zero", &["BITPIX  = 8", "NAXIS   = 2", "NAXIS1  = 0", "NAXIS2  = 1"], "NAXIS1");
        check("neg", &["BITPIX  = 8", "NAXIS   = 2", "NAXIS1  = -4", "NAXIS2  = 1"], "NAXIS1");
        check("huge", &["BITPIX  = -64", "NAXIS   = 3", "NAXIS1  = 4294967295", "NAXIS2  = 4294967295", "NAXIS3  = 3"], "cut off");
        check("planes", &["BITPIX  = 8", "NAXIS   = 3", "NAXIS1  = 1", "NAXIS2  = 1", "NAXIS3  = 4"], "NAXIS3");
        check("ext", &["BITPIX  = 8", "NAXIS   = 0"], "primary HDU");
        check("zimage", &["BITPIX  = 8", "NAXIS   = 2", "ZIMAGE  = T"], "compressed");
        for scale in ["BSCALE  = 0", "BSCALE  = -1"] {
            check("scale", &["BITPIX  = 16", "NAXIS   = 2", "NAXIS1  = 1", "NAXIS2  = 1", "BZERO   = 32768", scale], "BSCALE");
        }
        check("range", &["BITPIX  = 8", "NAXIS   = 2", "NAXIS1  = 1", "NAXIS2  = 1", "BZERO   = -300"], "usable range");
        let p = Tmp(std::env::temp_dir().join(format!("tlstack_fits_noend_{}.fits", std::process::id())));
        std::fs::write(&p.0, format!("{:<2880}", "SIMPLE  = T")).unwrap();
        assert!(read_fits(&p.0).unwrap_err().to_string().contains("END"));
        std::fs::write(&p.0, vec![b'x'; 5000]).unwrap();
        assert!(read_fits(&p.0).unwrap_err().to_string().contains("not a FITS file"));
    }

    #[test]
    fn header_values_over_several_blocks() {
        let mut cards = vec!["COMMENT = not a value card"; 40];
        cards.extend(["OBJECT  = 'O''Neil  ' / name", "EXPTIME = 1.5D1 / s", "GAIN    = 100"]);
        cards.extend(["BITPIX  = 8", "NAXIS   = 2", "NAXIS1  = 1", "NAXIS2  = 1"]);
        let f = file("blocks", &cards, &[9]);
        let img = read_fits(&f.0).unwrap();
        assert_eq!(img.data, [9.0]);
        let h = read_fits_header(&f.0).unwrap();
        assert_eq!(h.get_str("OBJECT"), Some("O'Neil"));
        assert_eq!(h.get_f64("EXPTIME"), Some(15.0));
        assert_eq!(h.get_f64("GAIN"), Some(100.0));
    }

    #[test]
    fn round_trip_is_lossless() {
        let p = Tmp(std::env::temp_dir().join(format!("tlstack_fits_rt_{}.fits", std::process::id())));
        let mut img = LinearImage::new_zeroed(7, 5);
        for (i, v) in img.data.iter_mut().enumerate() {
            *v = (i * 619 % 65536) as u16;
        }
        let extra = [("OBJECT".to_string(), FitsValue::Str("it's".into())), ("CRVAL1".to_string(), FitsValue::Float(-0.0123456789012))];
        write_fits(&p.0, &img, 1.0, &extra).unwrap();
        assert_eq!(std::fs::metadata(&p.0).unwrap().len() % BLOCK as u64, 0);
        let DecodedFrame::LinearRgb(back) = decode_fits(&p.0).unwrap() else { panic!("RGB expected") };
        assert_eq!(back.data, img.data);
        let h = read_fits_header(&p.0).unwrap();
        assert_eq!(h.get_str("OBJECT"), Some("it's"));
        assert!((h.get_f64("CRVAL1").unwrap() + 0.0123456789012).abs() < 1e-14);
        // R = G = B becomes a single plane.
        img.data.as_chunks_mut::<3>().0.iter_mut().for_each(|p| *p = [p[0]; 3]);
        write_fits(&p.0, &img, 1.0, &[]).unwrap();
        assert_eq!(read_fits(&p.0).unwrap().planes, 1);
    }
}
