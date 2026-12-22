// Combines already warped u16 samples of any number of frames (Mean / Median / Kappa-Sigma).
// Whole numbers only: the result is identical to `combine_u16` in frame_store.rs.
// The median comes from a binary search over the value bits, which needs no sorting.
// MAX_FRAMES is defined in front of this source.

struct CombineUniforms {
    frames: u32,
    len: u32,           // samples per frame, also the number of output samples
    mode: u32,          // 0 = Mean, 1 = Median, 2 = KappaSigma
    bright_guard_n2: u32,
    factor: u32,        // kappa * 1.4826 / 2 in steps of 1/1024
    min_limit: u32,     // smallest rejection limit in half steps
    row_invocations: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> u: CombineUniforms;
@group(0) @binding(1) var<storage, read> samples: array<u32>;
@group(0) @binding(2) var<storage, read_write> out_packed: array<u32>;

var<private> v: array<u32, MAX_FRAMES>;

fn read_sample(i: u32) -> u32 {
    let w = samples[i >> 1u];
    return select(w >> 16u, w & 0xFFFFu, (i & 1u) == 0u);
}

// The k-th smallest of v[0..n]; all values are below 2^bits.
fn kth(k: u32, n: u32, bits: u32) -> u32 {
    var r = 0u;
    for (var b = bits; b > 0u; b = b - 1u) {
        let t = r | (1u << (b - 1u));
        var below = 0u;
        for (var i = 0u; i < n; i = i + 1u) {
            below = below + select(0u, 1u, v[i] < t);
        }
        if (below <= k) {
            r = t;
        }
    }
    return r;
}

// Sum of the two middle values (twice the median).
fn middle_sum(n: u32, bits: u32) -> u32 {
    let k = (n - 1u) / 2u;
    let lower = kth(k, n, bits);
    if ((n & 1u) == 1u) {
        return 2u * lower;
    }
    var up_to = 0u;
    var next = 0xFFFFFFFFu;
    for (var i = 0u; i < n; i = i + 1u) {
        if (v[i] <= lower) {
            up_to = up_to + 1u;
        } else {
            next = min(next, v[i]);
        }
    }
    return lower + select(next, lower, up_to > k + 1u);
}

fn rounded_mean(sum: u32, n: u32) -> u32 {
    return (2u * sum + n) / (2u * n);
}

fn deviation(value: u32, med2: u32) -> u32 {
    let d = 2u * value;
    return select(med2 - d, d - med2, d >= med2);
}

fn combine(col: u32) -> u32 {
    var n = 0u;
    var sum = 0u;
    for (var k = 0u; k < u.frames; k = k + 1u) {
        let s = read_sample(k * u.len + col);
        if (s != 0u) {
            v[n] = s;
            n = n + 1u;
            sum = sum + s;
        }
    }
    if (n == 0u) {
        return 0u;
    }
    if (n == 2u && u.bright_guard_n2 != 0u) {
        let lo = min(v[0], v[1]);
        let hi = max(v[0], v[1]);
        if (hi * 10u > lo * 22u + 22937u) {
            return lo;
        }
    }
    if (n <= 2u || u.mode == 0u) {
        return rounded_mean(sum, n);
    }

    let med2 = middle_sum(n, 16u);
    let median = (med2 + 1u) / 2u;
    if (u.mode == 1u) {
        return median;
    }
    for (var i = 0u; i < n; i = i + 1u) {
        v[i] = deviation(v[i], med2);
    }
    let mad4 = middle_sum(n, 17u);
    var scaled = 0xFFFFFFFFu;
    if (mad4 <= 0xFFFFFFFFu / u.factor) {
        scaled = mad4 * u.factor;
    }
    let limit = max(scaled >> 10u, u.min_limit);

    sum = 0u;
    var kept = 0u;
    for (var k = 0u; k < u.frames; k = k + 1u) {
        let s = read_sample(k * u.len + col);
        if (s != 0u && deviation(s, med2) <= limit) {
            sum = sum + s;
            kept = kept + 1u;
        }
    }
    if (kept == 0u) {
        return median;
    }
    return rounded_mean(sum, kept);
}

// Each invocation writes one output word of two samples.
@compute @workgroup_size(64)
fn combine_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let word = gid.y * u.row_invocations + gid.x;
    let col = word * 2u;
    if (col >= u.len) {
        return;
    }
    var packed = combine(col);
    if (col + 1u < u.len) {
        packed = packed | (combine(col + 1u) << 16u);
    }
    out_packed[word] = packed;
}
