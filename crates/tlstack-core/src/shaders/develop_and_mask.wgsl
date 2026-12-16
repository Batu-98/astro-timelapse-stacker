// Fused strip Develop + Layered Local Adjustment Masks compute shader.
// Processes pixel pairs (2 pixels = 6 u16 = 3 u32) per invocation so packed u16 writes are
// completely race-free with zero atomic overhead and 144 MB full-24MP footprint.

struct DevMaskParams {
    width: u32,
    strip_height: u32,
    full_height: u32,
    y_offset: u32,
    halo_top: u32,
    flags: u32,          // bit0=has_detail, bit1=has_fine, bit2=has_texture, bit3=has_clarity, bit4=has_dev_lut, bit5=has_colour
    orient_rot: u32,     // 0..3 quarter turns CW
    orient_flips: u32,   // bit0=flip_h, bit1=flip_v
    texture_gain: f32,
    clarity_gain: f32,
    deblur_gain: f32,
    saturation: f32,
    vibrance: f32,
    layer_count: u32,
    _pad0: u32,
    _pad1: u32,
}

struct MaskLayerGpu {
    kind: u32,           // 0 = Radial, 1 = Raster
    has_lut: u32,
    lut_offset_u16: u32, // offset in u16 elements inside `layer_luts` (3 * 65536 per LUT)
    raster_offset: u32,  // offset in bytes inside `layer_rasters`
    raster_w: u32,
    raster_h: u32,
    invert: u32,
    _pad: u32,
    opacity: f32,
    saturation: f32,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    inner: f32,
    cos_a: f32,
    sin_a: f32,
    sx: f32,
    sy: f32,
    _pad2: f32,
}

@group(0) @binding(0) var<uniform> p: DevMaskParams;
@group(0) @binding(1) var<storage, read> src_packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_packed: array<u32>;
@group(0) @binding(3) var<storage, read> dev_luts: array<u32>;
@group(0) @binding(4) var<storage, read> luma_plane: array<f32>;
@group(0) @binding(5) var<storage, read> fine_plane: array<f32>;
@group(0) @binding(6) var<storage, read> texture_plane: array<f32>;
@group(0) @binding(7) var<storage, read> clarity_plane: array<f32>;

@group(1) @binding(0) var<storage, read> layers: array<MaskLayerGpu>;
@group(1) @binding(1) var<storage, read> layer_luts: array<u32>;
@group(1) @binding(2) var<storage, read> layer_rasters: array<u32>;

fn read_src_u16(idx: u32) -> u32 {
    let w = src_packed[idx >> 1u];
    if ((idx & 1u) == 0u) {
        return w & 0xFFFFu;
    } else {
        return w >> 16u;
    }
}

fn read_dev_lut(ch: u32, val: u32) -> f32 {
    let idx = ch * 65536u + val;
    let w = dev_luts[idx >> 1u];
    let u = select(w >> 16u, w & 0xFFFFu, (idx & 1u) == 0u);
    return f32(u);
}

fn read_layer_lut(base_u16: u32, ch: u32, val: u32) -> f32 {
    let idx = base_u16 + ch * 65536u + val;
    let w = layer_luts[idx >> 1u];
    let u = select(w >> 16u, w & 0xFFFFu, (idx & 1u) == 0u);
    return f32(u);
}

fn read_raster_u8(byte_idx: u32) -> f32 {
    let w = layer_rasters[byte_idx >> 2u];
    let shift = (byte_idx & 3u) * 8u;
    return f32((w >> shift) & 0xFFu);
}

fn soft_limit(d: f32, lim: f32) -> f32 {
    return d / (1.0 + abs(d / lim));
}

fn smoothstep_clamped(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 <= edge0) {
        return select(1.0, 0.0, x < edge0);
    }
    let t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn unmap_norm_point(nx: f32, ny: f32) -> vec2<f32> {
    var rx = nx;
    var ry = ny;
    if ((p.orient_flips & 1u) != 0u) {
        rx = 1.0 - rx;
    }
    if ((p.orient_flips & 2u) != 0u) {
        ry = 1.0 - ry;
    }
    let rot = p.orient_rot & 3u;
    if (rot == 1u) {
        return vec2<f32>(ry, 1.0 - rx);
    } else if (rot == 2u) {
        return vec2<f32>(1.0 - rx, 1.0 - ry);
    } else if (rot == 3u) {
        return vec2<f32>(1.0 - ry, rx);
    }
    return vec2<f32>(rx, ry);
}

fn sample_layer_alpha(layer: MaskLayerGpu, u: f32, v: f32) -> f32 {
    if (layer.kind == 0u) {
        let dx = (u - layer.cx) * layer.sx;
        let dy = (v - layer.cy) * layer.sy;
        let xr = dx * layer.cos_a + dy * layer.sin_a;
        let yr = -dx * layer.sin_a + dy * layer.cos_a;
        let d = length(vec2<f32>(xr / max(layer.rx, 1e-4), yr / max(layer.ry, 1e-4)));
        let a = 1.0 - smoothstep_clamped(layer.inner, 1.0, d);
        return select(a, 1.0 - a, layer.invert != 0u);
    } else {
        let rw = layer.raster_w;
        let rh = layer.raster_h;
        let fx = clamp(u * f32(rw) - 0.5, 0.0, f32(rw - 1u));
        let fy = clamp(v * f32(rh) - 0.5, 0.0, f32(rh - 1u));
        let x0 = u32(fx);
        let y0 = u32(fy);
        let x1 = min(x0 + 1u, rw - 1u);
        let y1 = min(y0 + 1u, rh - 1u);
        let tx = fx - f32(x0);
        let ty = fy - f32(y0);
        let base = layer.raster_offset;
        let p00 = read_raster_u8(base + y0 * rw + x0);
        let p10 = read_raster_u8(base + y0 * rw + x1);
        let p01 = read_raster_u8(base + y1 * rw + x0);
        let p11 = read_raster_u8(base + y1 * rw + x1);
        let top = p00 + (p10 - p00) * tx;
        let bot = p01 + (p11 - p01) * tx;
        return (top + (bot - top) * ty) * (1.0 / 255.0);
    }
}

fn process_pixel(pix: u32) -> vec3<u32> {
    let y_local = pix / p.width;
    let x = pix - y_local * p.width;
    let p_idx = (y_local + p.halo_top) * p.width + x;
    let base = p_idx * 3u;
    var rgb = vec3<f32>(
        f32(read_src_u16(base)),
        f32(read_src_u16(base + 1u)),
        f32(read_src_u16(base + 2u)),
    );

    // 1. DetailBase local contrast (Texture / Clarity / Deblur)
    if ((p.flags & 1u) != 0u) {
        let l = luma_plane[p_idx];
        if (l > 1e-3) {
            var l_target = l;
            if ((p.flags & 2u) != 0u) {
                l_target = l_target + p.deblur_gain * soft_limit(l - fine_plane[p_idx], 0.04);
            }
            if ((p.flags & 4u) != 0u) {
                l_target = l_target + p.texture_gain * soft_limit(l - texture_plane[p_idx], 0.06);
            }
            if ((p.flags & 8u) != 0u) {
                let mid = clamp(4.0 * l * (1.0 - l), 0.0, 1.0);
                l_target = l_target + p.clarity_gain * mid * soft_limit(l - clarity_plane[p_idx], 0.20);
            }
            let ratio = clamp(max(l_target, 0.0) / l, 0.5, 2.0);
            let gain = ratio * ratio;
            rgb = rgb * gain;
        }
    }

    // 2. Global develop LUT (WB, Exposure, Tone, Curves)
    if ((p.flags & 16u) != 0u) {
        let ir = u32(clamp(rgb.x + 0.5, 0.0, 65535.0));
        let ig = u32(clamp(rgb.y + 0.5, 0.0, 65535.0));
        let ib = u32(clamp(rgb.z + 0.5, 0.0, 65535.0));
        rgb = vec3<f32>(read_dev_lut(0u, ir), read_dev_lut(1u, ig), read_dev_lut(2u, ib));
    }

    // 3. Global Vibrance & Saturation
    if ((p.flags & 32u) != 0u) {
        let l = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
        let mx = max(rgb.x, max(rgb.y, rgb.z));
        let mn = min(rgb.x, min(rgb.y, rgb.z));
        let satness = select(0.0, (mx - mn) / mx, mx > 1.0);
        let k = max(p.saturation * (1.0 + p.vibrance * (1.0 - satness)), 0.0);
        rgb = vec3<f32>(l) + (rgb - vec3<f32>(l)) * k;
    }

    // Quantize between Develop and Masks to match CPU sequential stage boundary exactly
    if ((p.flags & 63u) != 0u) {
        rgb = vec3<f32>(
            f32(u32(clamp(rgb.x + 0.5, 0.0, 65535.0))),
            f32(u32(clamp(rgb.y + 0.5, 0.0, 65535.0))),
            f32(u32(clamp(rgb.z + 0.5, 0.0, 65535.0))),
        );
    }

    // 4. Layered Local Adjustment Masks (fused in same GPU pass — zero extra PCIe!)
    if (p.layer_count > 0u) {
        let nx = (f32(x) + 0.5) / f32(p.width);
        let ny = (f32(p.y_offset + y_local) + 0.5) / f32(p.full_height);
        let uv = unmap_norm_point(nx, ny);
        for (var li: u32 = 0u; li < p.layer_count; li = li + 1u) {
            let layer = layers[li];
            let a = sample_layer_alpha(layer, uv.x, uv.y) * layer.opacity;
            if (a < (1.0 / 512.0)) {
                continue;
            }
            var adj = rgb;
            if (layer.has_lut != 0u) {
                let ir = u32(clamp(adj.x + 0.5, 0.0, 65535.0));
                let ig = u32(clamp(adj.y + 0.5, 0.0, 65535.0));
                let ib = u32(clamp(adj.z + 0.5, 0.0, 65535.0));
                adj = vec3<f32>(
                    read_layer_lut(layer.lut_offset_u16, 0u, ir),
                    read_layer_lut(layer.lut_offset_u16, 1u, ig),
                    read_layer_lut(layer.lut_offset_u16, 2u, ib),
                );
            }
            if (abs(layer.saturation - 1.0) > 1e-4) {
                let l = 0.2126 * adj.x + 0.7152 * adj.y + 0.0722 * adj.z;
                adj = vec3<f32>(l) + (adj - vec3<f32>(l)) * layer.saturation;
            }
            rgb = rgb + (adj - rgb) * a;
        }
    }

    return vec3<u32>(
        u32(clamp(rgb.x + 0.5, 0.0, 65535.0)),
        u32(clamp(rgb.y + 0.5, 0.0, 65535.0)),
        u32(clamp(rgb.z + 0.5, 0.0, 65535.0)),
    );
}

@compute @workgroup_size(256)
fn develop_and_mask_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let total_pixels = p.width * p.strip_height;
    let pair_idx = gid.x;
    let pix0 = pair_idx * 2u;
    if (pix0 >= total_pixels) {
        return;
    }
    let c0 = process_pixel(pix0);
    let w_base = pair_idx * 3u;
    if (pix0 + 1u < total_pixels) {
        let c1 = process_pixel(pix0 + 1u);
        dst_packed[w_base] = c0.x | (c0.y << 16u);
        dst_packed[w_base + 1u] = c0.z | (c1.x << 16u);
        dst_packed[w_base + 2u] = c1.y | (c1.z << 16u);
    } else {
        // Odd trailing pixel in strip (odd width * odd height): last pixel uses 2 words.
        dst_packed[w_base] = c0.x | (c0.y << 16u);
        dst_packed[w_base + 1u] = c0.z;
    }
}
