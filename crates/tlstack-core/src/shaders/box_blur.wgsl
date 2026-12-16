// Separable running-sum box blur (horizontal and vertical passes) on a single f32 plane.

struct BlurParams {
    width: u32,
    height: u32,
    radius: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> bparams: BlurParams;
@group(0) @binding(1) var<storage, read> plane_in: array<f32>;
@group(0) @binding(2) var<storage, read_write> plane_out: array<f32>;

@compute @workgroup_size(64)
fn blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let y = gid.x;
    if (y >= bparams.height) {
        return;
    }
    let w = i32(bparams.width);
    let r = i32(bparams.radius);
    let row_off = i32(y) * w;
    let norm = 1.0 / f32(2 * r + 1);

    var acc: f32 = 0.0;
    for (var dx: i32 = -r; dx <= r; dx = dx + 1) {
        let sx = clamp(dx, 0, w - 1);
        acc = acc + plane_in[u32(row_off + sx)];
    }
    for (var x: i32 = 0; x < w; x = x + 1) {
        plane_out[u32(row_off + x)] = acc * norm;
        let add_x = clamp(x + r + 1, 0, w - 1);
        let sub_x = clamp(x - r, 0, w - 1);
        acc = acc + (plane_in[u32(row_off + add_x)] - plane_in[u32(row_off + sub_x)]);
    }
}

@compute @workgroup_size(64)
fn blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    if (x >= bparams.width) {
        return;
    }
    let w = i32(bparams.width);
    let h = i32(bparams.height);
    let r = i32(bparams.radius);
    let xi = i32(x);
    let norm = 1.0 / f32(2 * r + 1);

    var acc: f32 = 0.0;
    for (var dy: i32 = -r; dy <= r; dy = dy + 1) {
        let sy = clamp(dy, 0, h - 1);
        acc = acc + plane_in[u32(sy * w + xi)];
    }
    for (var y: i32 = 0; y < h; y = y + 1) {
        plane_out[u32(y * w + xi)] = acc * norm;
        let add_y = clamp(y + r + 1, 0, h - 1);
        let sub_y = clamp(y - r, 0, h - 1);
        acc = acc + (plane_in[u32(add_y * w + xi)] - plane_in[u32(sub_y * w + xi)]);
    }
}
