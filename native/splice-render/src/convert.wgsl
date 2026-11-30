// Decoded planes (integer samples) -> R'G'B'A signal and linear-light RGBA, both 16-bit float.
//
// Every plane is bound as an unsigned-integer texture so samples arrive exactly as decoded; no
// step goes through 8 bits or through a normalised-format filter.

struct Params {
    size: vec2<u32>,
    family: u32,          // 0 Y'CbCr, 1 R'G'B', 2 gray
    has_alpha: u32,
    comp_plane: vec4<u32>,   // per component (Y/R, Cb/G, Cr/B, A)
    comp_channel: vec4<u32>,
    comp_shift: vec4<u32>,
    comp_mask: vec4<u32>,
    plane_log2_w: vec4<u32>, // per plane
    plane_log2_h: vec4<u32>,
    offset: vec4<f32>,       // per component: normalised = (sample - offset) * scale
    scale: vec4<f32>,
    m_r: vec4<f32>,          // R' = dot(m_r.xyz, (Y', Cb, Cr))
    m_g: vec4<f32>,
    m_b: vec4<f32>,
    chroma_siting: vec2<f32>, // chroma sample offset (0 co-sited, 0.5 centred), in subsampled units
    transfer: u32,
    mode: u32,               // 0 scene-referred, 1 display-referred
    hlg_lw: f32,             // HLG nominal peak, cd/m^2 (display-referred)
    ref_white: f32,          // cd/m^2 that maps to 1.0 (display-referred HDR)
    write_signal: u32,       // 1: also store the R'G'B'A signal (tests, headless output)
    _pad: f32,
    plane_size: array<vec4<i32>, 4>, // per plane: width, height, -, -
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var plane0: texture_2d<u32>;
@group(0) @binding(2) var plane1: texture_2d<u32>;
@group(0) @binding(3) var plane2: texture_2d<u32>;
@group(0) @binding(4) var plane3: texture_2d<u32>;
@group(0) @binding(5) var out_linear: texture_storage_2d<rgba16float, write>;
@group(0) @binding(6) var out_signal: texture_storage_2d<rgba16float, write>;

fn load_plane(plane: u32, xy: vec2<i32>) -> vec4<u32> {
    switch plane {
        case 0u: { return textureLoad(plane0, xy, 0); }
        case 1u: { return textureLoad(plane1, xy, 0); }
        case 2u: { return textureLoad(plane2, xy, 0); }
        default: { return textureLoad(plane3, xy, 0); }
    }
}


// One component's sample at integer plane coordinates, normalised.
fn sample_at(c: u32, xy: vec2<i32>) -> f32 {
    let plane = p.comp_plane[c];
    let dims = p.plane_size[plane].xy;
    let q = clamp(xy, vec2<i32>(0), dims - vec2<i32>(1));
    let texel = load_plane(plane, q);
    let raw = (texel[p.comp_channel[c]] >> p.comp_shift[c]) & p.comp_mask[c];
    return (f32(raw) - p.offset[c]) * p.scale[c];
}

// One component at luma pixel `x`, interpolated bilinearly from its plane when subsampled,
// honouring the chroma siting.
fn component(c: u32, pix: vec2<i32>) -> f32 {
    let plane = p.comp_plane[c];
    let lw = p.plane_log2_w[plane];
    let lh = p.plane_log2_h[plane];
    if (lw == 0u && lh == 0u) {
        return sample_at(c, pix);
    }
    let f = vec2<f32>(f32(1u << lw), f32(1u << lh));
    let sited = vec2<f32>(select(0.0, p.chroma_siting.x, lw > 0u), select(0.0, p.chroma_siting.y, lh > 0u));
    let u = (vec2<f32>(pix) - sited * (f - vec2<f32>(1.0))) / f;
    let base = floor(u);
    let t = u - base;
    let i = vec2<i32>(base);
    // Only interpolate along subsampled axes (4:2:2 needs two taps, 4:2:0 four).
    if (lh == 0u) {
        return mix(sample_at(c, i), sample_at(c, i + vec2<i32>(1, 0)), t.x);
    }
    if (lw == 0u) {
        return mix(sample_at(c, i), sample_at(c, i + vec2<i32>(0, 1)), t.y);
    }
    let a = sample_at(c, i);
    let b = sample_at(c, i + vec2<i32>(1, 0));
    let cc = sample_at(c, i + vec2<i32>(0, 1));
    let d = sample_at(c, i + vec2<i32>(1, 1));
    return mix(mix(a, b, t.x), mix(cc, d, t.x), t.y);
}

// ---- transfer functions: signal E' -> linear

fn bt709_inverse_oetf(e: f32) -> f32 {
    if (e < 0.081) { return e / 4.5; }
    return pow((e + 0.099) / 1.099, 1.0 / 0.45);
}

fn srgb_eotf(e: f32) -> f32 {
    if (e <= 0.04045) { return e / 12.92; }
    return pow((e + 0.055) / 1.055, 2.4);
}

fn smpte240_inverse_oetf(e: f32) -> f32 {
    if (e < 0.0913) { return e / 4.0; }
    return pow((e + 0.1115) / 1.1115, 1.0 / 0.45);
}

// SMPTE ST 2084: signal -> absolute luminance in cd/m^2.
fn pq_eotf(e: f32) -> f32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;
    let ep = pow(max(e, 0.0), 1.0 / m2);
    return 10000.0 * pow(max(ep - c1, 0.0) / (c2 - c3 * ep), 1.0 / m1);
}

// ARIB STD-B67 inverse OETF: signal -> normalised scene light [0, 1].
fn hlg_inverse_oetf(e: f32) -> f32 {
    let a = 0.17883277;
    let b = 1.0 - 4.0 * a;
    let c = 0.5 - a * log(4.0 * a);
    if (e <= 0.5) { return e * e / 3.0; }
    return (exp((e - c) / a) + b) / 12.0;
}

fn sgn(x: f32) -> f32 { return select(1.0, -1.0, x < 0.0); }

// H.273 9 and 10: logarithmic curves, V = 1 + log10(L) / k (k = 2 or 2.5), 0 below the range.
fn log_inverse(e: f32, k: f32) -> f32 {
    if (e <= 0.0) { return 0.0; }
    return pow(10.0, (e - 1.0) * k);
}

fn linearize(e: f32) -> f32 {
    let s = sgn(e);
    let a = abs(e);
    switch p.transfer {
        // 0 BT.709/601/2020 camera curve: scene light (inverse OETF), or BT.1886 display light.
        case 0u: {
            if (p.mode == 1u) { return s * pow(a, 2.4); }
            return s * bt709_inverse_oetf(a);
        }
        case 1u: { return s * pow(a, 2.2); }
        case 2u: { return s * pow(a, 2.8); }
        case 3u: {
            if (p.mode == 1u) { return s * pow(a, 2.4); }
            return s * smpte240_inverse_oetf(a);
        }
        case 4u: { return e; }
        case 5u: { return s * srgb_eotf(a); }
        // PQ is display-referred by definition: 1.0 = ref_white cd/m^2 in both modes.
        case 6u: { return pq_eotf(e) / p.ref_white; }
        // HLG scene light; the OOTF is applied per pixel below in display mode.
        case 7u: { return hlg_inverse_oetf(max(e, 0.0)); }
        case 8u: { return log_inverse(e, 2.0); }
        case 9u: { return log_inverse(e, 2.5); }
        // SMPTE ST 428-1: L = 52.37 / 48 × E'^2.6 (1.0 = 48 cd/m^2 scaled to the DCDM white).
        default: { return s * (52.37 / 48.0) * pow(a, 2.6); }
    }
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= p.size.x || gid.y >= p.size.y) { return; }
    let pix = vec2<i32>(gid.xy);
    var rgb: vec3<f32>;
    if (p.family == 0u) {
        let ycc = vec3<f32>(component(0u, pix), component(1u, pix), component(2u, pix));
        rgb = vec3<f32>(dot(p.m_r.xyz, ycc), dot(p.m_g.xyz, ycc), dot(p.m_b.xyz, ycc));
    } else if (p.family == 1u) {
        rgb = vec3<f32>(component(0u, pix), component(1u, pix), component(2u, pix));
    } else {
        let y = component(0u, pix);
        rgb = vec3<f32>(y, y, y);
    }
    var alpha = 1.0;
    if (p.has_alpha != 0u) {
        alpha = component(3u, pix);
    }
    if (p.write_signal != 0u) {
        textureStore(out_signal, pix, vec4<f32>(rgb, alpha));
    }

    var lin = vec3<f32>(linearize(rgb.r), linearize(rgb.g), linearize(rgb.b));
    if (p.transfer == 7u && p.mode == 1u) {
        // BT.2100 HLG OOTF (gamma 1.2 at 1000 cd/m^2, extended for other peaks).
        let gamma = 1.2 + 0.42 * log(p.hlg_lw / 1000.0) / log(10.0);
        let ys = dot(vec3<f32>(0.2627, 0.6780, 0.0593), lin);
        lin = lin * (p.hlg_lw * pow(max(ys, 1e-12), gamma - 1.0) / p.ref_white);
    }
    textureStore(out_linear, pix, vec4<f32>(lin, alpha));
}
