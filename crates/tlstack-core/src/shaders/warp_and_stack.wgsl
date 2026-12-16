// Strip-based GPU star warp (centered homography + LocalMesh + Catmull-Rom bicubic)
// and Kappa-Sigma / Median / Mean stacking with Freeze Ground & Sky Mask support.
// Processes pixel pairs (2 pixels = 3 u32) per thread for lock-free packed u16 output.

struct StackUniforms {
    width: u32,
    height: u32,
    y_offset: u32,
    strip_height: u32,
    num_frames: u32,
    ref_idx: u32,
    stack_mode: u32,     // 0 = Mean, 1 = Median, 2 = KappaSigma
    ground_mode: u32,    // 0 = WindowStack, 1 = ReferenceOnly, 2 = AllSky
    bright_guard_n2: u32,
    has_mask: u32,
    kappa: f32,
    cx: f32,             // image center x (for precision-centered homography)
    cy: f32,             // image center y
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

struct FrameDesc {
    // Centered homography rows: maps (x - cx, y - cy, 1) -> (hx, hy, hz)
    h0: vec4<f32>,
    h1: vec4<f32>,
    h2: vec4<f32>,
    // Additive sky brightness normalization offset (RGB)
    offset_rgb: vec4<f32>,
    // Packed u16 base offset inside `frames_packed` (in u16 units!)
    data_offset_u16: u32,
    // First row of the source image stored in this strip slice
    src_y0: u32,
    // Number of rows stored for this frame in this strip slice
    src_rows: u32,
    // LocalMesh metadata (mesh_cols == 0 means no local mesh)
    mesh_cols: u32,
    mesh_rows: u32,
    mesh_offset: u32,
    mesh_w: f32,
    mesh_h: f32,
}

@group(0) @binding(0) var<uniform> u: StackUniforms;
@group(0) @binding(1) var<storage, read> frames: array<FrameDesc>;
@group(0) @binding(2) var<storage, read> frames_packed: array<u32>;
@group(0) @binding(3) var<storage, read> meshes: array<vec2<f32>>;
@group(0) @binding(4) var<storage, read> mask_u16: array<u32>;
@group(0) @binding(5) var<storage, read_write> out_packed: array<u32>;

fn read_frame_u16(idx: u32) -> u32 {
    let w = frames_packed[idx >> 1u];
    return select(w >> 16u, w & 0xFFFFu, (idx & 1u) == 0u);
}

fn read_mask_u16(idx: u32) -> f32 {
    let w = mask_u16[idx >> 1u];
    let v = select(w >> 16u, w & 0xFFFFu, (idx & 1u) == 0u);
    return f32(v) * (1.0 / 65535.0);
}

fn mask_at(x: u32, y: u32) -> f32 {
    if (u.has_mask == 0u) {
        return 1.0;
    }
    return read_mask_u16(y * u.width + x);
}

fn mask_sample_bilinear(x: f32, y: f32) -> f32 {
    if (u.has_mask == 0u) {
        return 1.0;
    }
    let wf = f32(u.width - 1u);
    let hf = f32(u.height - 1u);
    let xc = clamp(x, 0.0, wf);
    let yc = clamp(y, 0.0, hf);
    let x0 = u32(floor(xc));
    let y0 = u32(floor(yc));
    let x1 = min(x0 + 1u, u.width - 1u);
    let y1 = min(y0 + 1u, u.height - 1u);
    let fx = xc - f32(x0);
    let fy = yc - f32(y0);
    let a00 = mask_at(x0, y0);
    let a10 = mask_at(x1, y0);
    let a01 = mask_at(x0, y1);
    let a11 = mask_at(x1, y1);
    let top = a00 + (a10 - a00) * fx;
    let bot = a01 + (a11 - a01) * fx;
    return top + (bot - top) * fy;
}

fn read_pixel_rgb(f: FrameDesc, sx: u32, sy: u32) -> vec3<f32> {
    let ly = clamp(i32(sy) - i32(f.src_y0), 0, i32(f.src_rows) - 1);
    let base = f.data_offset_u16 + (u32(ly) * u.width + sx) * 3u;
    let inv = 1.0 / 65535.0;
    return vec3<f32>(
        f32(read_frame_u16(base)) * inv,
        f32(read_frame_u16(base + 1u)) * inv,
        f32(read_frame_u16(base + 2u)) * inv,
    );
}

fn catmull_rom_weights(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>(
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    );
}

fn sample_catmull_rom(f: FrameDesc, x: f32, y: f32) -> vec4<f32> {
    let wi = i32(u.width);
    let hi = i32(u.height);
    if (x < 0.0 || y < 0.0 || x > f32(wi - 1) || y > f32(hi - 1)) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let ix = i32(floor(x));
    let iy = i32(floor(y));
    let wx = catmull_rom_weights(x - f32(ix));
    let wy = catmull_rom_weights(y - f32(iy));

    var acc = vec3<f32>(0.0, 0.0, 0.0);
    for (var dy: i32 = -1; dy <= 2; dy = dy + 1) {
        let sy = u32(clamp(iy + dy, 0, hi - 1));
        var ky: f32 = wy.w;
        if (dy == -1) { ky = wy.x; }
        else if (dy == 0) { ky = wy.y; }
        else if (dy == 1) { ky = wy.z; }

        var row_rgb = vec3<f32>(0.0, 0.0, 0.0);
        for (var dx: i32 = -1; dx <= 2; dx = dx + 1) {
            let sx = u32(clamp(ix + dx, 0, wi - 1));
            var kx: f32 = wx.w;
            if (dx == -1) { kx = wx.x; }
            else if (dx == 0) { kx = wx.y; }
            else if (dx == 1) { kx = wx.z; }
            row_rgb = row_rgb + read_pixel_rgb(f, sx, sy) * kx;
        }
        acc = acc + row_rgb * ky;
    }
    return vec4<f32>(clamp(acc, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

fn map_point(f: FrameDesc, x: f32, y: f32) -> vec2<f32> {
    let dx = x - u.cx;
    let dy = y - u.cy;
    let vx = f.h0.x * dx + f.h0.y * dy + f.h0.z;
    let vy = f.h1.x * dx + f.h1.y * dy + f.h1.z;
    let vz = f.h2.x * dx + f.h2.y * dy + f.h2.z;
    let w = select(1e-12, vz, abs(vz) > 1e-12);
    var sx = vx / w;
    var sy = vy / w;
    if (f.mesh_cols >= 2u && f.mesh_rows >= 2u) {
        let mu = clamp(x / max(f.mesh_w, 1.0), 0.0, 1.0) * f32(f.mesh_cols - 1u);
        let mv = clamp(y / max(f.mesh_h, 1.0), 0.0, 1.0) * f32(f.mesh_rows - 1u);
        let x0 = min(u32(floor(mu)), f.mesh_cols - 2u);
        let y0 = min(u32(floor(mv)), f.mesh_rows - 2u);
        let wx = mu - f32(x0);
        let wy = mv - f32(y0);
        let p00 = meshes[f.mesh_offset + y0 * f.mesh_cols + x0];
        let p10 = meshes[f.mesh_offset + y0 * f.mesh_cols + x0 + 1u];
        let p01 = meshes[f.mesh_offset + (y0 + 1u) * f.mesh_cols + x0];
        let p11 = meshes[f.mesh_offset + (y0 + 1u) * f.mesh_cols + x0 + 1u];
        let top = p00 + (p10 - p00) * wx;
        let bot = p01 + (p11 - p01) * wx;
        let d = top + (bot - top) * wy;
        sx = sx + d.x;
        sy = sy + d.y;
    }
    return vec2<f32>(sx, sy);
}

fn median_of_sorted(arr: ptr<function, array<f32, 32>>, n: u32) -> f32 {
    if ((n & 1u) == 1u) {
        return (*arr)[n >> 1u];
    } else {
        return 0.5 * ((*arr)[(n >> 1u) - 1u] + (*arr)[n >> 1u]);
    }
}

fn sort_prefix(arr: ptr<function, array<f32, 32>>, n: u32) {
    for (var i: u32 = 1u; i < n; i = i + 1u) {
        let key = (*arr)[i];
        var j: i32 = i32(i) - 1;
        while (j >= 0 && (*arr)[u32(j)] > key) {
            (*arr)[u32(j + 1)] = (*arr)[u32(j)];
            j = j - 1;
        }
        (*arr)[u32(j + 1)] = key;
    }
}

fn combine_samples(vals: ptr<function, array<f32, 32>>, n: u32) -> f32 {
    if (n == 0u) {
        return 0.0;
    }
    if (n == 1u) {
        return (*vals)[0u];
    }
    if (n == 2u) {
        let a = (*vals)[0u];
        let b = (*vals)[1u];
        if (u.bright_guard_n2 != 0u && u.stack_mode != 0u) {
            let lo = min(a, b);
            let hi = max(a, b);
            if (hi > lo * 2.2 + 0.035) {
                return lo;
            }
        }
        return 0.5 * (a + b);
    }
    if (u.stack_mode == 0u) {
        var s: f32 = 0.0;
        for (var i: u32 = 0u; i < n; i = i + 1u) {
            s = s + (*vals)[i];
        }
        return s / f32(n);
    }
    sort_prefix(vals, n);
    let med = median_of_sorted(vals, n);
    if (u.stack_mode == 1u) {
        return med;
    }
    // Kappa-Sigma clipping with MAD
    var devs: array<f32, 32>;
    for (var i: u32 = 0u; i < n; i = i + 1u) {
        devs[i] = abs((*vals)[i] - med);
    }
    sort_prefix(&devs, n);
    let mad = median_of_sorted(&devs, n);
    let sigma = max(1.4826 * mad, 0.002);
    let limit = max(u.kappa, 1.0) * sigma;
    var sum: f32 = 0.0;
    var kept: u32 = 0u;
    for (var i: u32 = 0u; i < n; i = i + 1u) {
        let v = (*vals)[i];
        if (abs(v - med) <= limit) {
            sum = sum + v;
            kept = kept + 1u;
        }
    }
    if (kept > 0u) {
        return sum / f32(kept);
    }
    return med;
}

fn stack_pixel(x: u32, y: u32) -> vec3<u32> {
    let mask_a = mask_at(x, y);
    let ref_f = frames[u.ref_idx];
    let n = u.num_frames;

    var r_buf: array<f32, 32>;
    var g_buf: array<f32, 32>;
    var b_buf: array<f32, 32>;

    var sky_rgb = vec3<f32>(0.0, 0.0, 0.0);
    if (mask_a > 0.001) {
        var count: u32 = 0u;
        for (var k: u32 = 0u; k < n; k = k + 1u) {
            let f = frames[k];
            var valid = false;
            var rgb = vec3<f32>(0.0);
            if (k == u.ref_idx) {
                rgb = read_pixel_rgb(f, x, y);
                valid = true;
            } else {
                let sp = map_point(f, f32(x), f32(y));
                let sky_ok = (u.has_mask == 0u) || (mask_sample_bilinear(sp.x, sp.y) >= 0.45);
                if (sky_ok) {
                    let s = sample_catmull_rom(f, sp.x, sp.y);
                    if (s.w > 0.5) {
                        rgb = s.xyz;
                        valid = true;
                    }
                }
            }
            if (valid) {
                let adj = clamp(rgb + f.offset_rgb.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
                r_buf[count] = adj.x;
                g_buf[count] = adj.y;
                b_buf[count] = adj.z;
                count = count + 1u;
            }
        }
        if (count == 0u) {
            sky_rgb = read_pixel_rgb(ref_f, x, y);
        } else {
            sky_rgb = vec3<f32>(
                combine_samples(&r_buf, count),
                combine_samples(&g_buf, count),
                combine_samples(&b_buf, count),
            );
        }
    }

    var final_rgb = sky_rgb;
    if (mask_a < 0.999) {
        var ground_rgb = vec3<f32>(0.0);
        if (u.ground_mode == 1u) {
            ground_rgb = read_pixel_rgb(ref_f, x, y);
        } else {
            for (var k: u32 = 0u; k < n; k = k + 1u) {
                let rgb = read_pixel_rgb(frames[k], x, y);
                r_buf[k] = rgb.x;
                g_buf[k] = rgb.y;
                b_buf[k] = rgb.z;
            }
            ground_rgb = vec3<f32>(
                combine_samples(&r_buf, n),
                combine_samples(&g_buf, n),
                combine_samples(&b_buf, n),
            );
        }
        if (mask_a <= 0.001) {
            final_rgb = ground_rgb;
        } else {
            final_rgb = sky_rgb * mask_a + ground_rgb * (1.0 - mask_a);
        }
    }

    return vec3<u32>(
        u32(clamp(final_rgb.x, 0.0, 1.0) * 65535.0 + 0.5),
        u32(clamp(final_rgb.y, 0.0, 1.0) * 65535.0 + 0.5),
        u32(clamp(final_rgb.z, 0.0, 1.0) * 65535.0 + 0.5),
    );
}

@compute @workgroup_size(256)
fn warp_and_stack_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let total_pixels = u.width * u.strip_height;
    let pair_idx = gid.x;
    let pix0 = pair_idx * 2u;
    if (pix0 >= total_pixels) {
        return;
    }
    let y0_local = pix0 / u.width;
    let x0 = pix0 - y0_local * u.width;
    let c0 = stack_pixel(x0, u.y_offset + y0_local);

    let w_base = pair_idx * 3u;
    if (pix0 + 1u < total_pixels) {
        let pix1 = pix0 + 1u;
        let y1_local = pix1 / u.width;
        let x1 = pix1 - y1_local * u.width;
        let c1 = stack_pixel(x1, u.y_offset + y1_local);
        out_packed[w_base] = c0.x | (c0.y << 16u);
        out_packed[w_base + 1u] = c0.z | (c1.x << 16u);
        out_packed[w_base + 2u] = c1.y | (c1.z << 16u);
    } else {
        out_packed[w_base] = c0.x | (c0.y << 16u);
        out_packed[w_base + 1u] = c0.z;
    }
}
