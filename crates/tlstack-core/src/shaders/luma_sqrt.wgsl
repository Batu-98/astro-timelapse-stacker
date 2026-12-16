// Extract sqrt-encoded luminance plane (f32) from packed u16 RGB strip.

struct LumaParams {
    width: u32,
    height: u32,
    _pad0: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> params: LumaParams;
@group(0) @binding(1) var<storage, read> src_packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_luma: array<f32>;

fn read_u16_at(idx: u32) -> u32 {
    let w = src_packed[idx >> 1u];
    return select(w >> 16u, w & 0xFFFFu, (idx & 1u) == 0u);
}

@compute @workgroup_size(256)
fn extract_luma_sqrt(@builtin(global_invocation_id) gid: vec3<u32>) {
    let total = params.width * params.height;
    let p = gid.x;
    if (p >= total) {
        return;
    }
    let base = p * 3u;
    let r = f32(read_u16_at(base));
    let g = f32(read_u16_at(base + 1u));
    let b = f32(read_u16_at(base + 2u));
    let l = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 65535.0;
    dst_luma[p] = sqrt(max(l, 0.0));
}
