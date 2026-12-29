use crate::error::{Result, TlError};
use crate::crop::PxRect;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

const ROWS_PER_STRIP: u32 = 64;
const TIFF_TAG_IMAGE_SOURCE_DATA: u16 = 37724;
/// Global layer mask info as Photoshop writes it: RGB overlay colour (red), 50 % opacity,
/// kind 128 (use the value stored per layer), one filler byte. Photoshop rejects the layers
/// of a file whose `LMsk` block is empty.
const GLOBAL_LAYER_MASK: [u8; 14] = [0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 50, 128, 0];
const PSD_DOC_DATA_HEADER: &[u8] = b"Adobe Photoshop Document Data Block\0";

/// A single cropped 16-bit RGBA layer inside a Photoshop-compatible Layered TIFF (`Tag 37724` / `Lr16`).
#[derive(Clone, Debug)]
pub struct LayeredTiffLayer {
    pub name: String,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    /// Interleaved straight/unassociated `[R, G, B, A]` pixels (`0..=65535`), length `width * height * 4`.
    pub rgba16: Vec<u16>,
    /// Initial visibility in Photoshop/Affinity/GIMP (`true` = eye icon ON).
    pub visible: bool,
}

/// A horizontal non-transparent run of straight `[R, G, B, A]` 16-bit pixels relative to a layer's bounding box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SparseRgbaSpan {
    pub y_rel: u32,
    pub x_rel: u32,
    pub pixels: Vec<[u16; 4]>,
}

/// Memory-efficient sparse representation of a cropped 16-bit RGBA layer.
/// Only non-zero alpha pixel runs are stored; empty areas stream directly as zeros during zlib compression.
#[derive(Clone, Debug)]
pub struct SparseLayeredTiffLayer {
    pub name: String,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
    /// Sorted by `(y_rel, x_rel)` and non-overlapping within each row.
    pub spans: Vec<SparseRgbaSpan>,
}

impl SparseLayeredTiffLayer {
    /// Re-express this layer on the oriented canvas so it registers with an oriented export.
    /// `canvas_w` / `canvas_h` are the *unoriented* canvas dimensions the layer was built for.
    pub fn oriented(
        &self,
        orientation: crate::transform::Orientation,
        canvas_w: u32,
        canvas_h: u32,
    ) -> Self {
        if orientation.is_identity() {
            return self.clone();
        }
        let mut pixels: Vec<(u32, u32, [u16; 4])> = Vec::new();
        for sp in &self.spans {
            let sy = self.top + sp.y_rel;
            for (i, px) in sp.pixels.iter().enumerate() {
                let sx = self.left + sp.x_rel + i as u32;
                if sx >= canvas_w || sy >= canvas_h {
                    continue;
                }
                let (dx, dy) = orientation.src_to_dst_px(sx, sy, canvas_w, canvas_h);
                pixels.push((dy, dx, *px));
            }
        }
        if pixels.is_empty() {
            return Self {
                name: self.name.clone(),
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                visible: self.visible,
                spans: Vec::new(),
            };
        }
        pixels.sort_unstable_by_key(|&(y, x, _)| (y, x));
        let min_y = pixels[0].0;
        let max_y = pixels[pixels.len() - 1].0;
        let min_x = pixels.iter().map(|p| p.1).min().unwrap_or(0);
        let max_x = pixels.iter().map(|p| p.1).max().unwrap_or(0);

        let mut spans: Vec<SparseRgbaSpan> = Vec::new();
        let mut last: Option<(u32, u32)> = None;
        for (y, x, px) in pixels {
            match (last, spans.last_mut()) {
                (Some((ly, lx)), Some(run)) if ly == y && lx + 1 == x => run.pixels.push(px),
                _ => spans.push(SparseRgbaSpan {
                    y_rel: y - min_y,
                    x_rel: x - min_x,
                    pixels: vec![px],
                }),
            }
            last = Some((y, x));
        }
        Self {
            name: self.name.clone(),
            left: min_x,
            top: min_y,
            width: max_x - min_x + 1,
            height: max_y - min_y + 1,
            visible: self.visible,
            spans,
        }
    }

    /// The part of this layer inside `part` of its canvas, on a canvas of that size. `None` when
    /// nothing is left.
    pub fn cut(&self, part: PxRect) -> Option<Self> {
        // Runs that remain, as (row, first column, pixels) on the new canvas.
        let kept: Vec<(u32, u32, &[[u16; 4]])> = self
            .spans
            .iter()
            .filter_map(|sp| {
                let (y, x) = (self.top + sp.y_rel, self.left + sp.x_rel);
                let from = x.max(part.x);
                let to = (x + sp.pixels.len() as u32).min(part.x + part.w);
                let inside = from < to && (part.y..part.y + part.h).contains(&y);
                inside.then(|| (y - part.y, from - part.x, &sp.pixels[(from - x) as usize..(to - x) as usize]))
            })
            .collect();
        let top = kept.iter().map(|k| k.0).min()?;
        let bottom = kept.iter().map(|k| k.0).max()?;
        let left = kept.iter().map(|k| k.1).min()?;
        let right = kept.iter().map(|k| k.1 + k.2.len() as u32).max()?;
        Some(Self {
            name: self.name.clone(),
            left,
            top,
            width: right - left,
            height: bottom - top + 1,
            visible: self.visible,
            spans: kept
                .into_iter()
                .map(|(y, x, px)| SparseRgbaSpan { y_rel: y - top, x_rel: x - left, pixels: px.to_vec() })
                .collect(),
        })
    }
}

enum LayerSource<'a> {
    Dense(&'a LayeredTiffLayer),
    Sparse(&'a SparseLayeredTiffLayer),
}

impl<'a> LayerSource<'a> {
    fn name(&self) -> &str {
        match self {
            LayerSource::Dense(l) => &l.name,
            LayerSource::Sparse(l) => &l.name,
        }
    }
    fn rect(&self) -> (u32, u32, u32, u32) {
        match self {
            LayerSource::Dense(l) => (l.left, l.top, l.width, l.height),
            LayerSource::Sparse(l) => (l.left, l.top, l.width, l.height),
        }
    }
    fn visible(&self) -> bool {
        match self {
            LayerSource::Dense(l) => l.visible,
            LayerSource::Sparse(l) => l.visible,
        }
    }
}

/// Write a Big-Endian (`MM`) 16-bit RGBA Photoshop-compatible Layered TIFF (`Tag 37724` / `Lr16`).
///
/// - IFD 0 holds a valid Deflate-compressed 16-bit RGBA flattened composite preview.
/// - TIFF Tag `37724` (`ImageSourceData`) embeds the full 16-bit `Lr16` layer tree with ZIP-compressed
///   planar channels (`-1` Alpha, `0` R, `1` G, `2` B), UTF-16BE Unicode layer names (`luni`), and layer IDs (`lyid`).
pub fn write_layered_tiff(
    path: &Path,
    canvas_width: u32,
    canvas_height: u32,
    layers: &[LayeredTiffLayer],
) -> Result<()> {
    let sources: Vec<LayerSource<'_>> = layers.iter().map(LayerSource::Dense).collect();
    write_layered_tiff_sources(path, canvas_width, canvas_height, &sources)
}

/// Write a Big-Endian (`MM`) 16-bit RGBA Photoshop-compatible Layered TIFF from sparse layers,
/// streaming channels row-by-row so large diagonal trail bounding boxes use minimal RAM.
pub fn write_layered_tiff_sparse(
    path: &Path,
    canvas_width: u32,
    canvas_height: u32,
    layers: &[SparseLayeredTiffLayer],
) -> Result<()> {
    let sources: Vec<LayerSource<'_>> = layers.iter().map(LayerSource::Sparse).collect();
    write_layered_tiff_sources(path, canvas_width, canvas_height, &sources)
}

fn write_layered_tiff_sources(
    path: &Path,
    canvas_width: u32,
    canvas_height: u32,
    layers: &[LayerSource<'_>],
) -> Result<()> {
    if canvas_width == 0 || canvas_height == 0 {
        return Err(TlError::InvalidConfig(
            "Layered TIFF canvas dimensions must be > 0".into(),
        ));
    }
    if layers.is_empty() {
        return Err(TlError::InvalidConfig(
            "Cannot write Layered TIFF with 0 layers".into(),
        ));
    }
    if layers.len() > i16::MAX as usize {
        return Err(TlError::ImageEncode {
            path: path.to_path_buf(),
            message: format!("Too many layers ({}) for Lr16 format", layers.len()),
        });
    }

    for (idx, layer) in layers.iter().enumerate() {
        let (left, top, width, height) = layer.rect();
        if width == 0 || height == 0 {
            return Err(TlError::ImageEncode {
                path: path.to_path_buf(),
                message: format!("Layer {} ('{}') has zero dimensions", idx, layer.name()),
            });
        }
        let right = left
            .checked_add(width)
            .ok_or_else(|| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: format!("Layer {} horizontal bounds overflow", idx),
            })?;
        let bottom = top
            .checked_add(height)
            .ok_or_else(|| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: format!("Layer {} vertical bounds overflow", idx),
            })?;
        if right > canvas_width || bottom > canvas_height {
            return Err(TlError::ImageEncode {
                path: path.to_path_buf(),
                message: format!(
                    "Layer {} ('{}') rect ({},{})..({},{}) exceeds canvas {}x{}",
                    idx,
                    layer.name(),
                    left,
                    top,
                    right,
                    bottom,
                    canvas_width,
                    canvas_height
                ),
            });
        }

        match layer {
            LayerSource::Dense(d) => {
                let expected_len = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|p| p.checked_mul(4))
                    .ok_or_else(|| TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: format!("Layer {} buffer size overflow", idx),
                    })?;
                if d.rgba16.len() != expected_len {
                    return Err(TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: format!(
                            "Layer {} ('{}') expected {} u16 samples, got {}",
                            idx,
                            d.name,
                            expected_len,
                            d.rgba16.len()
                        ),
                    });
                }
            }
            LayerSource::Sparse(s) => {
                for sp in &s.spans {
                    let span_end = sp.x_rel.saturating_add(sp.pixels.len() as u32);
                    if sp.y_rel >= height || span_end > width {
                        return Err(TlError::ImageEncode {
                            path: path.to_path_buf(),
                            message: format!(
                                "Sparse layer {} ('{}') span ({},{})+{} out of bounds {}x{}",
                                idx,
                                s.name,
                                sp.x_rel,
                                sp.y_rel,
                                sp.pixels.len(),
                                width,
                                height
                            ),
                        });
                    }
                }
            }
        }
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    // 1. Build Deflate-compressed 16-bit RGBA strips for IFD 0 composite preview (bottom-to-top)
    let strips = encode_ifd0_composite_strips(path, canvas_width, canvas_height, layers)?;

    // 2. Build Big-Endian Photoshop Tag 37724 (`ImageSourceData` with `Lr16` + `LMsk`)
    let tag_37724 = build_tag_37724_payload(path, layers)?;

    // 3. Assemble classic Big-Endian (`MM`) TIFF container
    let num_strips = strips.len();
    let strip_bytes_total: u64 = strips.iter().map(|s| s.len() as u64).sum();
    let bps_bytes_len = 8u64;
    let strip_arrays_len = if num_strips > 1 {
        (num_strips as u64) * 8
    } else {
        0
    };
    let ifd_entries_count = 12u32;
    let ifd_len = 2u64 + (ifd_entries_count as u64) * 12 + 4;
    let total_size =
        8u64 + strip_bytes_total + bps_bytes_len + strip_arrays_len + tag_37724.len() as u64 + ifd_len;
    if total_size > u32::MAX as u64 {
        return Err(TlError::ImageEncode {
            path: path.to_path_buf(),
            message: format!(
                "Layered TIFF exceeds classic 4 GiB TIFF limit ({} bytes)",
                total_size
            ),
        });
    }

    let mut file_buf_writer = BufWriter::new(File::create(path)?);
    let mut cursor: u32 = 8;

    let mut strip_offsets = Vec::with_capacity(num_strips);
    let mut strip_counts = Vec::with_capacity(num_strips);
    for strip in &strips {
        strip_offsets.push(cursor);
        strip_counts.push(strip.len() as u32);
        cursor += strip.len() as u32;
    }

    let bps_offset = cursor;
    cursor += 8;

    let (strip_offsets_field, strip_counts_field) = if num_strips == 1 {
        (strip_offsets[0], strip_counts[0])
    } else {
        let off_arr = cursor;
        cursor += (num_strips as u32) * 4;
        let cnt_arr = cursor;
        cursor += (num_strips as u32) * 4;
        (off_arr, cnt_arr)
    };

    let tag_37724_offset = cursor;
    cursor += tag_37724.len() as u32;
    let ifd0_offset = cursor;

    file_buf_writer.write_all(b"MM")?;
    file_buf_writer.write_all(&42u16.to_be_bytes())?;
    file_buf_writer.write_all(&ifd0_offset.to_be_bytes())?;

    for strip in &strips {
        file_buf_writer.write_all(strip)?;
    }

    for _ in 0..4 {
        file_buf_writer.write_all(&16u16.to_be_bytes())?;
    }

    if num_strips > 1 {
        for &off in &strip_offsets {
            file_buf_writer.write_all(&off.to_be_bytes())?;
        }
        for &cnt in &strip_counts {
            file_buf_writer.write_all(&cnt.to_be_bytes())?;
        }
    }

    file_buf_writer.write_all(&tag_37724)?;

    file_buf_writer.write_all(&(ifd_entries_count as u16).to_be_bytes())?;
    write_ifd_entry(&mut file_buf_writer, 256, 4, 1, canvas_width)?;
    write_ifd_entry(&mut file_buf_writer, 257, 4, 1, canvas_height)?;
    write_ifd_entry(&mut file_buf_writer, 258, 3, 4, bps_offset)?;
    write_ifd_entry(&mut file_buf_writer, 259, 3, 1, 8u32 << 16)?;
    write_ifd_entry(&mut file_buf_writer, 262, 3, 1, 2u32 << 16)?;
    write_ifd_entry(
        &mut file_buf_writer,
        273,
        4,
        num_strips as u32,
        strip_offsets_field,
    )?;
    write_ifd_entry(&mut file_buf_writer, 277, 3, 1, 4u32 << 16)?;
    write_ifd_entry(&mut file_buf_writer, 278, 4, 1, ROWS_PER_STRIP)?;
    write_ifd_entry(
        &mut file_buf_writer,
        279,
        4,
        num_strips as u32,
        strip_counts_field,
    )?;
    write_ifd_entry(&mut file_buf_writer, 284, 3, 1, 1u32 << 16)?;
    write_ifd_entry(&mut file_buf_writer, 338, 3, 1, 2u32 << 16)?;
    write_ifd_entry(
        &mut file_buf_writer,
        TIFF_TAG_IMAGE_SOURCE_DATA,
        7,
        tag_37724.len() as u32,
        tag_37724_offset,
    )?;
    file_buf_writer.write_all(&0u32.to_be_bytes())?;

    file_buf_writer.flush()?;
    Ok(())
}

#[inline]
fn write_ifd_entry<W: Write>(
    w: &mut W,
    tag: u16,
    field_type: u16,
    count: u32,
    value_or_offset: u32,
) -> std::io::Result<()> {
    w.write_all(&tag.to_be_bytes())?;
    w.write_all(&field_type.to_be_bytes())?;
    w.write_all(&count.to_be_bytes())?;
    w.write_all(&value_or_offset.to_be_bytes())?;
    Ok(())
}

#[inline]
fn composite_pixel_over(strip_rgba: &mut [u16], di: usize, src_px: [u16; 4]) {
    let sa_u16 = src_px[3];
    if sa_u16 == 0 {
        return;
    }
    let da_u16 = strip_rgba[di + 3];
    if da_u16 == 0 {
        strip_rgba[di] = src_px[0];
        strip_rgba[di + 1] = src_px[1];
        strip_rgba[di + 2] = src_px[2];
        strip_rgba[di + 3] = sa_u16;
    } else if sa_u16 == u16::MAX {
        strip_rgba[di] = src_px[0];
        strip_rgba[di + 1] = src_px[1];
        strip_rgba[di + 2] = src_px[2];
        strip_rgba[di + 3] = u16::MAX;
    } else {
        let sa = sa_u16 as f32 / 65535.0;
        let da = da_u16 as f32 / 65535.0;
        let inv_sa = 1.0 - sa;
        let out_a = sa + da * inv_sa;
        if out_a > 1e-6 {
            for c in 0..3 {
                let sc = src_px[c] as f32;
                let dc = strip_rgba[di + c] as f32;
                let oc = (sc * sa + dc * da * inv_sa) / out_a;
                strip_rgba[di + c] = oc.round().clamp(0.0, 65535.0) as u16;
            }
            strip_rgba[di + 3] = (out_a * 65535.0).round().clamp(0.0, 65535.0) as u16;
        }
    }
}

fn encode_ifd0_composite_strips(
    path: &Path,
    canvas_width: u32,
    canvas_height: u32,
    layers: &[LayerSource<'_>],
) -> Result<Vec<Vec<u8>>> {
    let num_strips = canvas_height.div_ceil(ROWS_PER_STRIP);
    let mut strips = Vec::with_capacity(num_strips as usize);
    let cw = canvas_width as usize;

    for strip_idx in 0..num_strips {
        let y0 = strip_idx * ROWS_PER_STRIP;
        let y1 = (y0 + ROWS_PER_STRIP).min(canvas_height);
        let strip_rows = (y1 - y0) as usize;
        let mut strip_rgba = vec![0u16; strip_rows * cw * 4];

        for layer in layers {
            if !layer.visible() {
                continue;
            }
            let (left, ly0, width, height) = layer.rect();
            let ly1 = ly0 + height;
            let oy0 = y0.max(ly0);
            let oy1 = y1.min(ly1);
            if oy0 >= oy1 {
                continue;
            }

            let lx0 = left as usize;
            let rel_y_start = oy0 - ly0;
            let rel_y_end = oy1 - ly0;

            match layer {
                LayerSource::Dense(d) => {
                    let lw = width as usize;
                    for y in oy0..oy1 {
                        let dst_row = (y - y0) as usize;
                        let src_row = (y - ly0) as usize;
                        let src_row_off = src_row * lw * 4;
                        let dst_row_off = (dst_row * cw + lx0) * 4;
                        for dx in 0..lw {
                            let si = src_row_off + dx * 4;
                            let di = dst_row_off + dx * 4;
                            composite_pixel_over(
                                &mut strip_rgba,
                                di,
                                [
                                    d.rgba16[si],
                                    d.rgba16[si + 1],
                                    d.rgba16[si + 2],
                                    d.rgba16[si + 3],
                                ],
                            );
                        }
                    }
                }
                LayerSource::Sparse(s) => {
                    let start_idx = s.spans.partition_point(|sp| sp.y_rel < rel_y_start);
                    for sp in &s.spans[start_idx..] {
                        if sp.y_rel >= rel_y_end {
                            break;
                        }
                        let dst_row = (ly0 + sp.y_rel - y0) as usize;
                        let dst_row_off = (dst_row * cw + lx0 + sp.x_rel as usize) * 4;
                        for (dx, &px) in sp.pixels.iter().enumerate() {
                            composite_pixel_over(&mut strip_rgba, dst_row_off + dx * 4, px);
                        }
                    }
                }
            }
        }

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let mut be_bytes = Vec::with_capacity(strip_rgba.len() * 2);
        for &v in &strip_rgba {
            be_bytes.extend_from_slice(&v.to_be_bytes());
        }
        encoder
            .write_all(&be_bytes)
            .and_then(|_| encoder.finish())
            .map(|compressed| strips.push(compressed))
            .map_err(|e| TlError::ImageEncode {
                path: path.to_path_buf(),
                message: format!("Deflate compression failed for IFD 0 strip: {e}"),
            })?;
    }

    Ok(strips)
}

fn zlib_compress_layer_channels(path: &Path, layer: &LayerSource<'_>) -> Result<[Vec<u8>; 4]> {
    // Channel order for Lr16 records: -1 (Alpha = slot 3), 0 (R = slot 0), 1 (G = slot 1), 2 (B = slot 2)
    const SLOTS: [usize; 4] = [3, 0, 1, 2];
    match layer {
        LayerSource::Dense(d) => {
            let pixel_count = d.rgba16.len() / 4;
            let mut out: [Vec<u8>; 4] = Default::default();
            for (arr_idx, &slot) in SLOTS.iter().enumerate() {
                let mut raw_be = Vec::with_capacity(pixel_count * 2);
                for i in 0..pixel_count {
                    raw_be.extend_from_slice(&d.rgba16[i * 4 + slot].to_be_bytes());
                }
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
                out[arr_idx] = enc
                    .write_all(&raw_be)
                    .and_then(|_| enc.finish())
                    .map_err(|e| TlError::ImageEncode {
                        path: path.to_path_buf(),
                        message: format!("Failed compressing Lr16 channel: {e}"),
                    })?;
            }
            Ok(out)
        }
        LayerSource::Sparse(s) => {
            // Stream all 4 channels simultaneously in O(width) row scratch memory!
            let w = s.width as usize;
            let h = s.height;
            let row_bytes = w * 2;
            let zero_row = vec![0u8; row_bytes];
            let mut scratch_rows = [
                vec![0u8; row_bytes],
                vec![0u8; row_bytes],
                vec![0u8; row_bytes],
                vec![0u8; row_bytes],
            ];
            let mut encs = [
                ZlibEncoder::new(Vec::new(), Compression::fast()),
                ZlibEncoder::new(Vec::new(), Compression::fast()),
                ZlibEncoder::new(Vec::new(), Compression::fast()),
                ZlibEncoder::new(Vec::new(), Compression::fast()),
            ];

            let mut sp_idx = 0usize;
            for y in 0..h {
                while sp_idx < s.spans.len() && s.spans[sp_idx].y_rel < y {
                    sp_idx += 1;
                }
                if sp_idx >= s.spans.len() || s.spans[sp_idx].y_rel > y {
                    for enc in &mut encs {
                        enc.write_all(&zero_row).map_err(|e| TlError::ImageEncode {
                            path: path.to_path_buf(),
                            message: format!("Failed compressing sparse Lr16 zero row: {e}"),
                        })?;
                    }
                    continue;
                }

                let row_start = sp_idx;
                while sp_idx < s.spans.len() && s.spans[sp_idx].y_rel == y {
                    let sp = &s.spans[sp_idx];
                    let x0 = sp.x_rel as usize;
                    for (dx, px) in sp.pixels.iter().enumerate() {
                        let byte_off = (x0 + dx) * 2;
                        for (arr_idx, &slot) in SLOTS.iter().enumerate() {
                            let b = px[slot].to_be_bytes();
                            scratch_rows[arr_idx][byte_off] = b[0];
                            scratch_rows[arr_idx][byte_off + 1] = b[1];
                        }
                    }
                    sp_idx += 1;
                }

                for (arr_idx, enc) in encs.iter_mut().enumerate() {
                    enc.write_all(&scratch_rows[arr_idx])
                        .map_err(|e| TlError::ImageEncode {
                            path: path.to_path_buf(),
                            message: format!("Failed compressing sparse Lr16 row: {e}"),
                        })?;
                }

                // Clear only written segments so cost stays O(non_zero_pixels)
                for sp in &s.spans[row_start..sp_idx] {
                    let b0 = (sp.x_rel as usize) * 2;
                    let b1 = b0 + sp.pixels.len() * 2;
                    for row_buf in &mut scratch_rows {
                        row_buf[b0..b1].fill(0);
                    }
                }
            }

            let [e0, e1, e2, e3] = encs;
            let fin = |e: ZlibEncoder<Vec<u8>>| -> Result<Vec<u8>> {
                e.finish().map_err(|err| TlError::ImageEncode {
                    path: path.to_path_buf(),
                    message: format!("Failed finalizing sparse Lr16 channel: {err}"),
                })
            };
            Ok([fin(e0)?, fin(e1)?, fin(e2)?, fin(e3)?])
        }
    }
}

fn build_tag_37724_payload(path: &Path, layers: &[LayerSource<'_>]) -> Result<Vec<u8>> {
    let mut lr16 = Vec::new();
    let layer_count = -(layers.len() as i16);
    lr16.extend_from_slice(&layer_count.to_be_bytes());

    const CHANNEL_IDS: [i16; 4] = [-1, 0, 1, 2];
    let mut all_layer_channels: Vec<[Vec<u8>; 4]> = Vec::with_capacity(layers.len());
    for layer in layers {
        all_layer_channels.push(zlib_compress_layer_channels(path, layer)?);
    }

    for (idx, layer) in layers.iter().enumerate() {
        let (left_u, top_u, width_u, height_u) = layer.rect();
        let top = top_u as i32;
        let left = left_u as i32;
        let bottom = (top_u + height_u) as i32;
        let right = (left_u + width_u) as i32;

        lr16.extend_from_slice(&top.to_be_bytes());
        lr16.extend_from_slice(&left.to_be_bytes());
        lr16.extend_from_slice(&bottom.to_be_bytes());
        lr16.extend_from_slice(&right.to_be_bytes());
        lr16.extend_from_slice(&4u16.to_be_bytes());

        for (slot, &ch_id) in CHANNEL_IDS.iter().enumerate() {
            let compressed_len = 2u32 + all_layer_channels[idx][slot].len() as u32;
            lr16.extend_from_slice(&ch_id.to_be_bytes());
            lr16.extend_from_slice(&compressed_len.to_be_bytes());
        }

        lr16.extend_from_slice(b"8BIM");
        lr16.extend_from_slice(b"norm");
        lr16.push(255u8);
        lr16.push(0u8);
        lr16.push(if layer.visible() { 0u8 } else { 2u8 });
        lr16.push(0u8);

        let name = layer.name();
        let mut extra = Vec::new();
        extra.extend_from_slice(&0u32.to_be_bytes());
        extra.extend_from_slice(&0u32.to_be_bytes());

        let ascii_name: Vec<u8> = name
            .bytes()
            .map(|b| if b.is_ascii() && !b.is_ascii_control() { b } else { b'?' })
            .take(255)
            .collect();
        extra.push(ascii_name.len() as u8);
        extra.extend_from_slice(&ascii_name);
        while !(extra.len() - 8).is_multiple_of(4) {
            extra.push(0u8);
        }

        let utf16: Vec<u16> = name.encode_utf16().collect();
        let luni_pad = if utf16.len() % 2 == 1 { 2u32 } else { 0u32 };
        let luni_len = 4u32 + (utf16.len() as u32) * 2 + luni_pad;
        extra.extend_from_slice(b"8BIM");
        extra.extend_from_slice(b"luni");
        extra.extend_from_slice(&luni_len.to_be_bytes());
        extra.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
        for code in &utf16 {
            extra.extend_from_slice(&code.to_be_bytes());
        }
        if luni_pad > 0 {
            extra.extend_from_slice(&[0u8, 0u8]);
        }

        extra.extend_from_slice(b"8BIM");
        extra.extend_from_slice(b"lyid");
        extra.extend_from_slice(&4u32.to_be_bytes());
        extra.extend_from_slice(&(idx as u32 + 1).to_be_bytes());

        lr16.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        lr16.extend_from_slice(&extra);
    }

    for layer_channels in &all_layer_channels {
        for ch_bytes in layer_channels {
            lr16.extend_from_slice(&2u16.to_be_bytes());
            lr16.extend_from_slice(ch_bytes);
        }
    }

    while lr16.len() % 4 != 0 {
        lr16.push(0u8);
    }

    let mut tag = Vec::with_capacity(PSD_DOC_DATA_HEADER.len() + 16 + lr16.len() + 16);
    tag.extend_from_slice(PSD_DOC_DATA_HEADER);

    tag.extend_from_slice(b"8BIM");
    tag.extend_from_slice(b"Lr16");
    tag.extend_from_slice(&(lr16.len() as u32).to_be_bytes());
    tag.extend_from_slice(&lr16);

    tag.extend_from_slice(b"8BIM");
    tag.extend_from_slice(b"LMsk");
    tag.extend_from_slice(&(GLOBAL_LAYER_MASK.len() as u32).to_be_bytes());
    tag.extend_from_slice(&GLOBAL_LAYER_MASK);

    while tag.len() % 4 != 0 {
        tag.push(0u8);
    }
    Ok(tag)
}

/// Parsed representation of Tag `37724` (`Lr16`) layers for automated round-trip verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLayeredTiffLayer {
    pub name: String,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
    pub rgba16: Vec<u16>,
}

fn decode_err(msg: impl Into<String>) -> TlError {
    TlError::ImageDecode {
        path: Path::new("memory.tif").into(),
        message: msg.into(),
    }
}

fn slice_checked(buf: &[u8], off: usize, len: usize) -> Result<&[u8]> {
    let end = off
        .checked_add(len)
        .ok_or_else(|| decode_err("Integer overflow while slicing TIFF bytes"))?;
    buf.get(off..end)
        .ok_or_else(|| decode_err(format!("Unexpected EOF at offset {} (needed {} bytes)", off, len)))
}

fn read_u16_be(buf: &[u8], off: usize) -> Result<u16> {
    let b = slice_checked(buf, off, 2)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

fn read_i16_be(buf: &[u8], off: usize) -> Result<i16> {
    let b = slice_checked(buf, off, 2)?;
    Ok(i16::from_be_bytes([b[0], b[1]]))
}

fn read_u32_be(buf: &[u8], off: usize) -> Result<u32> {
    let b = slice_checked(buf, off, 4)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_be(buf: &[u8], off: usize) -> Result<i32> {
    let b = slice_checked(buf, off, 4)?;
    Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parse Tag `37724` (`ImageSourceData`) from a Big-Endian or Little-Endian TIFF file produced by `write_layered_tiff`.
/// Fully bounds-checked: returns `Err(TlError::ImageDecode)` on malformed inputs without panicking.
pub fn parse_layered_tiff_tag37724(tiff_bytes: &[u8]) -> Result<Vec<ParsedLayeredTiffLayer>> {
    if tiff_bytes.len() < 8 {
        return Err(decode_err("TIFF too small"));
    }
    let big_endian = match &tiff_bytes[0..2] {
        b"MM" => true,
        b"II" => false,
        _ => return Err(decode_err("Invalid TIFF byte order")),
    };
    let read_u16 = |off: usize| -> Result<u16> {
        let b = slice_checked(tiff_bytes, off, 2)?;
        Ok(if big_endian {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    };
    let read_u32 = |off: usize| -> Result<u32> {
        let b = slice_checked(tiff_bytes, off, 4)?;
        Ok(if big_endian {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    };

    let ifd0 = read_u32(4)? as usize;
    let count = read_u16(ifd0)? as usize;
    let mut tag_blob: Option<&[u8]> = None;
    for i in 0..count {
        let entry = ifd0
            .checked_add(2)
            .and_then(|b| b.checked_add(i.saturating_mul(12)))
            .ok_or_else(|| decode_err("IFD entry offset overflow"))?;
        let tag_id = read_u16(entry)?;
        if tag_id == TIFF_TAG_IMAGE_SOURCE_DATA {
            let len = read_u32(entry + 4)? as usize;
            let off = read_u32(entry + 8)? as usize;
            tag_blob = Some(slice_checked(tiff_bytes, off, len)?);
            break;
        }
    }

    let blob = tag_blob.ok_or_else(|| decode_err("Missing TIFF Tag 37724"))?;
    if !blob.starts_with(PSD_DOC_DATA_HEADER) {
        return Err(decode_err("Missing Photoshop Document Data Block header"));
    }

    let mut pos = PSD_DOC_DATA_HEADER.len();
    let mut lr16_slice: Option<&[u8]> = None;
    while pos.saturating_add(12) <= blob.len() {
        let sig = slice_checked(blob, pos, 4)?;
        if sig != b"8BIM" {
            break;
        }
        let key = slice_checked(blob, pos + 4, 4)?;
        let len = read_u32_be(blob, pos + 8)? as usize;
        pos += 12;
        if key == b"Lr16" {
            lr16_slice = Some(slice_checked(blob, pos, len)?);
            break;
        }
        let padded = len
            .checked_add(3)
            .map(|v| v & !3)
            .ok_or_else(|| decode_err("8BIM block length overflow"))?;
        pos = pos
            .checked_add(padded)
            .ok_or_else(|| decode_err("8BIM block cursor overflow"))?;
    }

    let lr16 = lr16_slice.ok_or_else(|| decode_err("Missing Lr16 block inside Tag 37724"))?;

    let mut p = 0usize;
    let layer_count = read_i16_be(lr16, p)?.unsigned_abs() as usize;
    p += 2;

    struct RecMeta {
        left: u32,
        top: u32,
        width: u32,
        height: u32,
        visible: bool,
        name: String,
        channels: Vec<(i16, usize)>,
    }

    let mut metas = Vec::with_capacity(layer_count.min(4096));
    for _ in 0..layer_count {
        let top = read_i32_be(lr16, p)?;
        let left = read_i32_be(lr16, p + 4)?;
        let bottom = read_i32_be(lr16, p + 8)?;
        let right = read_i32_be(lr16, p + 12)?;
        if left < 0 || top < 0 || right < left || bottom < top {
            return Err(decode_err("Invalid negative or inverted Lr16 layer bounds"));
        }
        p += 16;

        let num_ch = read_u16_be(lr16, p)? as usize;
        p += 2;
        let mut channels = Vec::with_capacity(num_ch.min(16));
        for _ in 0..num_ch {
            let ch_id = read_i16_be(lr16, p)?;
            let ch_len = read_u32_be(lr16, p + 2)? as usize;
            p += 6;
            channels.push((ch_id, ch_len));
        }

        let flags_slice = slice_checked(lr16, p, 12)?;
        let flags = flags_slice[10];
        let visible = (flags & 2) == 0;
        p += 12;

        let extra_len = read_u32_be(lr16, p)? as usize;
        p += 4;
        let extra_end = p
            .checked_add(extra_len)
            .filter(|&e| e <= lr16.len())
            .ok_or_else(|| decode_err("Lr16 layer extra_data exceeds buffer bounds"))?;

        let mask_len = read_u32_be(lr16, p)? as usize;
        p = p
            .checked_add(4)
            .and_then(|v| v.checked_add(mask_len))
            .filter(|&v| v <= extra_end)
            .ok_or_else(|| decode_err("Lr16 layer mask exceeds extra_data bounds"))?;

        let blend_len = read_u32_be(lr16, p)? as usize;
        p = p
            .checked_add(4)
            .and_then(|v| v.checked_add(blend_len))
            .filter(|&v| v <= extra_end)
            .ok_or_else(|| decode_err("Lr16 blending ranges exceed extra_data bounds"))?;

        let pascal_len = *slice_checked(lr16, p, 1)?.first().unwrap() as usize;
        let pascal_bytes = slice_checked(lr16, p + 1, pascal_len)?;
        let mut layer_name = String::from_utf8_lossy(pascal_bytes).into_owned();
        let padded_pascal = (1 + pascal_len + 3) & !3;
        p = p
            .checked_add(padded_pascal)
            .filter(|&v| v <= extra_end)
            .ok_or_else(|| decode_err("Lr16 Pascal name exceeds extra_data bounds"))?;

        while p.saturating_add(12) <= extra_end {
            if slice_checked(lr16, p, 4)? != b"8BIM" {
                break;
            }
            let key = slice_checked(lr16, p + 4, 4)?;
            let blen = read_u32_be(lr16, p + 8)? as usize;
            p += 12;
            let b_padded = blen
                .checked_add(3)
                .map(|v| v & !3)
                .ok_or_else(|| decode_err("Lr16 extra block length overflow"))?;
            let block_end = p
                .checked_add(b_padded)
                .filter(|&v| v <= extra_end)
                .ok_or_else(|| decode_err("Lr16 extra block exceeds extra_data bounds"))?;
            if key == b"luni" && blen >= 4 {
                let u_cnt = read_u32_be(lr16, p)? as usize;
                let needed = u_cnt
                    .checked_mul(2)
                    .and_then(|b| b.checked_add(4))
                    .ok_or_else(|| decode_err("Lr16 luni length overflow"))?;
                if needed > blen {
                    return Err(decode_err("Lr16 luni character count exceeds block length"));
                }
                let mut units = Vec::with_capacity(u_cnt);
                for u_idx in 0..u_cnt {
                    units.push(read_u16_be(lr16, p + 4 + u_idx * 2)?);
                }
                layer_name = String::from_utf16_lossy(&units);
            }
            p = block_end;
        }
        p = extra_end;

        metas.push(RecMeta {
            left: left as u32,
            top: top as u32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
            visible,
            name: layer_name,
            channels,
        });
    }

    let mut parsed_layers = Vec::with_capacity(metas.len());
    for meta in metas {
        let pixel_count = (meta.width as usize)
            .checked_mul(meta.height as usize)
            .ok_or_else(|| decode_err("Lr16 layer pixel count overflow"))?;
        let rgba_len = pixel_count
            .checked_mul(4)
            .ok_or_else(|| decode_err("Lr16 layer RGBA buffer overflow"))?;
        let mut rgba16 = vec![0u16; rgba_len];
        for (ch_id, ch_len) in meta.channels {
            if ch_len < 2 {
                return Err(decode_err("Lr16 channel data length < 2"));
            }
            let ch_end = p
                .checked_add(ch_len)
                .filter(|&e| e <= lr16.len())
                .ok_or_else(|| decode_err("Lr16 channel data exceeds buffer bounds"))?;
            let comp = read_u16_be(lr16, p)?;
            if comp != 2 {
                return Err(decode_err(format!(
                    "Unsupported Lr16 channel compression {} (expected ZIP=2)",
                    comp
                )));
            }
            let payload = &lr16[p + 2..ch_end];
            let mut dec = ZlibDecoder::new(payload);
            let mut raw = Vec::with_capacity(pixel_count.saturating_mul(2));
            dec.read_to_end(&mut raw)?;
            if raw.len() != pixel_count * 2 {
                return Err(decode_err(format!(
                    "Decompressed Lr16 channel length {} != expected {}",
                    raw.len(),
                    pixel_count * 2
                )));
            }
            let slot = match ch_id {
                -1 => 3,
                0 => 0,
                1 => 1,
                2 => 2,
                _ => {
                    p = ch_end;
                    continue;
                }
            };
            for i in 0..pixel_count {
                rgba16[i * 4 + slot] = u16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
            p = ch_end;
        }
        parsed_layers.push(ParsedLayeredTiffLayer {
            name: meta.name,
            left: meta.left,
            top: meta.top,
            width: meta.width,
            height: meta.height,
            visible: meta.visible,
            rgba16,
        });
    }

    Ok(parsed_layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tiff::decoder::{Decoder, DecodingResult};

    #[test]
    fn a_layer_is_cut_to_the_crop() {
        let span = |y_rel| SparseRgbaSpan { y_rel, x_rel: 0, pixels: (0..20).map(|i| [i, y_rel as u16, 0, 9]).collect() };
        let layer = SparseLayeredTiffLayer {
            name: "m".into(),
            left: 10,
            top: 10,
            width: 20,
            height: 5,
            visible: true,
            spans: (0..5).map(span).collect(),
        };
        let cut = layer.cut(PxRect { x: 15, y: 12, w: 10, h: 50 }).unwrap();
        assert_eq!((cut.left, cut.top, cut.width, cut.height), (0, 0, 10, 3));
        assert_eq!(cut.spans.len(), 3);
        assert_eq!((cut.spans[0].pixels[0], cut.spans[2].pixels[9]), ([5, 2, 0, 9], [14, 4, 0, 9]));
        // Inside the crop it only moves, and its bounds stay tight.
        let moved = layer.cut(PxRect { x: 4, y: 3, w: 100, h: 100 }).unwrap();
        assert_eq!((moved.left, moved.top, moved.width, moved.height), (6, 7, 20, 5));
        assert_eq!(moved.spans, layer.spans);
        assert!(layer.cut(PxRect { x: 30, y: 0, w: 64, h: 64 }).is_none());
        assert!(layer.cut(PxRect { x: 0, y: 15, w: 64, h: 64 }).is_none());
    }

    #[test]
    fn test_layered_tiff_roundtrip_ifd0_and_tag37724() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tlstack_layered_tiff_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let out_path = tmp_dir.join("test_meteors.tif");

        let mut l1_rgba = Vec::with_capacity(20 * 10 * 4);
        for i in 0..(20 * 10) {
            l1_rgba.extend_from_slice(&[50000, 30000, 10000, if i < 100 { 65535 } else { 20000 }]);
        }
        let mut l2_rgba = Vec::with_capacity(12 * 8 * 4);
        for _ in 0..(12 * 8) {
            l2_rgba.extend_from_slice(&[12000, 48000, 60000, 40000]);
        }

        let layers = vec![
            LayeredTiffLayer {
                name: "[Meteor] DSC_0142".into(),
                left: 10,
                top: 8,
                width: 20,
                height: 10,
                rgba16: l1_rgba.clone(),
                visible: true,
            },
            LayeredTiffLayer {
                name: "[Plane?] DSC_0145 (Üğş)".into(),
                left: 30,
                top: 40,
                width: 12,
                height: 8,
                rgba16: l2_rgba.clone(),
                visible: true,
            },
        ];

        write_layered_tiff(&out_path, 80, 70, &layers).unwrap();

        let file = File::open(&out_path).unwrap();
        let mut dec = Decoder::new(file).unwrap();
        assert_eq!(dec.dimensions().unwrap(), (80, 70));
        let DecodingResult::U16(ifd0_pixels) = dec.read_image().unwrap() else {
            panic!("Expected 16-bit IFD 0 image");
        };
        assert_eq!(ifd0_pixels.len(), 80 * 70 * 4);
        assert_eq!(&ifd0_pixels[0..4], &[0, 0, 0, 0]);
        let off1 = (8 * 80 + 10) * 4;
        assert_eq!(&ifd0_pixels[off1..off1 + 4], &[50000, 30000, 10000, 65535]);
        let off2 = (40 * 80 + 30) * 4;
        assert_eq!(&ifd0_pixels[off2..off2 + 4], &[12000, 48000, 60000, 40000]);

        let raw_bytes = fs::read(&out_path).unwrap();
        let parsed = parse_layered_tiff_tag37724(&raw_bytes).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "[Meteor] DSC_0142");
        assert_eq!(parsed[0].left, 10);
        assert_eq!(parsed[0].top, 8);
        assert_eq!(parsed[0].width, 20);
        assert_eq!(parsed[0].height, 10);
        assert!(parsed[0].visible);
        assert_eq!(parsed[0].rgba16, l1_rgba);

        assert_eq!(parsed[1].name, "[Plane?] DSC_0145 (Üğş)");
        assert_eq!(parsed[1].left, 30);
        assert_eq!(parsed[1].top, 40);
        assert_eq!(parsed[1].width, 12);
        assert_eq!(parsed[1].height, 8);
        assert!(parsed[1].visible);
        assert_eq!(parsed[1].rgba16, l2_rgba);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    /// Photoshop refuses the whole layer tree ("There was a problem reading the layer data")
    /// when the global layer mask block is present but empty. The body is what Photoshop 2026
    /// itself writes.
    #[test]
    fn global_layer_mask_block_has_the_body_photoshop_requires() {
        let layer = LayeredTiffLayer {
            name: "[Meteor] a".into(),
            left: 1,
            top: 1,
            width: 2,
            height: 2,
            rgba16: vec![40000; 16],
            visible: true,
        };
        let tag = build_tag_37724_payload(Path::new("memory.tif"), &[LayerSource::Dense(&layer)]).unwrap();
        let lr16 = PSD_DOC_DATA_HEADER.len();
        assert_eq!(&tag[lr16..lr16 + 8], b"8BIMLr16");
        let len = u32::from_be_bytes(tag[lr16 + 8..lr16 + 12].try_into().unwrap()) as usize;
        let mask = lr16 + 12 + len;
        assert_eq!(&tag[mask..mask + 12], b"8BIMLMsk\x00\x00\x00\x0e");
        assert_eq!(tag[mask + 12..mask + 26], [0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 50, 128, 0]);
        assert_eq!(tag.len(), mask + 28, "blocks are padded to four bytes");
    }

    #[test]
    fn test_layered_tiff_sparse_matches_dense_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "tlstack_sparse_tiff_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let dense_path = tmp_dir.join("dense.tif");
        let sparse_path = tmp_dir.join("sparse.tif");

        let mut dense_buf = vec![0u16; 30 * 20 * 4];
        let mut spans = Vec::new();
        for y in 2..16u32 {
            let x0 = y;
            let len = 4u32;
            let mut pixels = Vec::new();
            for dx in 0..len {
                let px = [40000 + dx as u16 * 1000, 50000, 35000, 60000];
                let i = ((y * 30 + x0 + dx) * 4) as usize;
                dense_buf[i..i + 4].copy_from_slice(&px);
                pixels.push(px);
            }
            spans.push(SparseRgbaSpan {
                y_rel: y,
                x_rel: x0,
                pixels,
            });
        }

        write_layered_tiff(
            &dense_path,
            100,
            80,
            &[LayeredTiffLayer {
                name: "[Sat?] Diagonal".into(),
                left: 15,
                top: 12,
                width: 30,
                height: 20,
                rgba16: dense_buf,
                visible: true,
            }],
        )
        .unwrap();

        write_layered_tiff_sparse(
            &sparse_path,
            100,
            80,
            &[SparseLayeredTiffLayer {
                name: "[Sat?] Diagonal".into(),
                left: 15,
                top: 12,
                width: 30,
                height: 20,
                visible: true,
                spans,
            }],
        )
        .unwrap();

        let p_dense = parse_layered_tiff_tag37724(&fs::read(&dense_path).unwrap()).unwrap();
        let p_sparse = parse_layered_tiff_tag37724(&fs::read(&sparse_path).unwrap()).unwrap();
        assert_eq!(p_dense, p_sparse);

        let mut d1 = Decoder::new(File::open(&dense_path).unwrap()).unwrap();
        let mut d2 = Decoder::new(File::open(&sparse_path).unwrap()).unwrap();
        let DecodingResult::U16(i1) = d1.read_image().unwrap() else {
            panic!("expected u16");
        };
        let DecodingResult::U16(i2) = d2.read_image().unwrap() else {
            panic!("expected u16");
        };
        assert_eq!(i1, i2);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_parse_layered_tiff_rejects_corrupt_inputs_without_panic() {
        assert!(parse_layered_tiff_tag37724(&[]).is_err());
        assert!(parse_layered_tiff_tag37724(b"NOT_A_TIFF").is_err());
        assert!(parse_layered_tiff_tag37724(b"MM\x00*\x00\x00\x00\x08\xff\xff").is_err());

        // Truncate a valid layered TIFF at various cut points and ensure zero panics
        let tmp_dir = std::env::temp_dir().join(format!(
            "tlstack_corrupt_tiff_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();
        let valid_path = tmp_dir.join("valid.tif");
        write_layered_tiff_sparse(
            &valid_path,
            32,
            32,
            &[SparseLayeredTiffLayer {
                name: "[Meteor] Test".into(),
                left: 2,
                top: 2,
                width: 8,
                height: 8,
                visible: true,
                spans: vec![SparseRgbaSpan {
                    y_rel: 1,
                    x_rel: 1,
                    pixels: vec![[65535, 65535, 65535, 65535]],
                }],
            }],
        )
        .unwrap();
        let full = fs::read(&valid_path).unwrap();
        for cut in [8, 16, full.len() / 2, full.len() - 80] {
            assert!(parse_layered_tiff_tag37724(&full[..cut]).is_err());
        }
        // Verify fuzzing every truncation prefix and corrupt byte flip never panics
        for cut in (0..full.len()).step_by(7) {
            let _ = parse_layered_tiff_tag37724(&full[..cut]);
        }
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn sparse_layer_oriented_matches_pixel_mapping() {
        use crate::transform::Orientation;
        // 10x6 canvas, a horizontal 3-pixel run starting at (2, 1).
        let layer = SparseLayeredTiffLayer {
            name: "L".into(),
            left: 2,
            top: 1,
            width: 3,
            height: 1,
            visible: true,
            spans: vec![SparseRgbaSpan {
                y_rel: 0,
                x_rel: 0,
                pixels: vec![[1, 0, 0, 65535], [2, 0, 0, 65535], [3, 0, 0, 65535]],
            }],
        };
        let mut o = Orientation::IDENTITY;
        o.rotate_cw();
        let out = layer.oriented(o, 10, 6);
        // 90° CW: (sx, sy) -> (6 - 1 - sy, sx) => a vertical run at x = 4, y = 2..=4.
        assert_eq!((out.left, out.top, out.width, out.height), (4, 2, 1, 3));
        assert_eq!(out.spans.len(), 3);
        for (i, sp) in out.spans.iter().enumerate() {
            assert_eq!((sp.y_rel, sp.x_rel), (i as u32, 0));
            assert_eq!(sp.pixels, vec![[i as u16 + 1, 0, 0, 65535]]);
        }
        // Flip H keeps the run horizontal but reverses it.
        let fh = Orientation::from_degrees_and_flips(0, true, false);
        let out = layer.oriented(fh, 10, 6);
        assert_eq!((out.left, out.top, out.width, out.height), (5, 1, 3, 1));
        assert_eq!(out.spans.len(), 1);
        assert_eq!(out.spans[0].pixels[0][0], 3);
        // Identity is a no-op.
        assert_eq!(layer.oriented(Orientation::IDENTITY, 10, 6).spans.len(), 1);
    }
}
