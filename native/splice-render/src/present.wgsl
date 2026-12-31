// Draws the linear-light frame (and a text overlay) into the window's surface.

struct Present {
    // Destination rectangle of the picture in normalised device coordinates: x0, y0, x1, y1.
    rect: vec4<f32>,
    // 1: the surface is not an sRGB format, so encode here; 0: the surface (or none) encodes.
    encode_srgb: u32,
    exposure: f32,
    overlay: u32,
    // 1: the picture is a premultiplied composite; 0: straight alpha.
    premultiplied: u32,
    // Where the text overlay goes, in screen UV (0..1, y down): x0, y0, x1, y1.
    text_rect: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: Present;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var picture_sampler: sampler;
@group(0) @binding(3) var text: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) screen: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    // One triangle that covers the screen.
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - vec2<f32>(1.0);
    var o: VsOut;
    o.pos = vec4<f32>(xy, 0.0, 1.0);
    o.screen = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);
    let r = u.rect;
    o.uv = vec2<f32>((xy.x - r.x) / (r.z - r.x), 1.0 - (xy.y - r.y) / (r.w - r.y));
    return o;
}

fn srgb_oetf(l: f32) -> f32 {
    let x = clamp(l, 0.0, 1.0);
    if (x <= 0.0031308) { return 12.92 * x; }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    var c = vec3<f32>(0.0);
    if (all(in.uv >= vec2<f32>(0.0)) && all(in.uv <= vec2<f32>(1.0))) {
        let s = textureSampleLevel(picture, picture_sampler, in.uv, 0.0);
        // Over black: a composite is already premultiplied; a straight-alpha frame is not.
        c = select(s.rgb * s.a, s.rgb, u.premultiplied != 0u) * u.exposure;
    }
    let tr = u.text_rect;
    if (u.overlay != 0u && all(in.screen >= tr.xy) && all(in.screen < tr.zw)) {
        let dims = vec2<f32>(textureDimensions(text));
        let at = (in.screen - tr.xy) / (tr.zw - tr.xy) * dims;
        let t = textureLoad(text, vec2<i32>(at), 0).r;
        c = mix(c * 0.3, vec3<f32>(1.0), t);
    }
    if (u.encode_srgb != 0u) {
        c = vec3<f32>(srgb_oetf(c.r), srgb_oetf(c.g), srgb_oetf(c.b));
    }
    return vec4<f32>(c, 1.0);
}
