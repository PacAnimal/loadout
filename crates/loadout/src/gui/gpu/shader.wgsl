// The GUI's GPU renderer: the same layers as gui/paint.rs, in the same order. Every colour is a
// byte value / 255; fills and images draw into the frame as bytes, glyphs through its sRGB view so
// they blend in linear light, as the CPU canvas's text() does (and kitty does).

struct View {
    size: vec2<f32>,
    pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var atlas: texture_2d<f32>;

// one of the two triangles of a quad
fn corner(i: u32) -> vec2<f32> {
    var c = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    return c[i];
}

// device px (top left origin) to clip space
fn to_clip(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p.x / view.size.x * 2.0 - 1.0, 1.0 - p.y / view.size.y * 2.0, 0.0, 1.0);
}

// --- fills and coverage masks (cell backgrounds, glyphs, underlines, sized text) -------------

struct QuadIn {
    // x, y, w, h in device px
    @location(0) rect: vec4<f32>,
    // the mask's top left in the atlas
    @location(1) uv: vec2<f32>,
    // 0: a fill (colour and opacity); 1: a glyph; 2: a glyph with macOS kitty's composition
    @location(2) kind: f32,
    @location(3) color: vec4<f32>,
    // a glyph's background
    @location(4) under: vec4<f32>,
};

struct QuadOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) uv: vec2<f32>,
    @location(2) @interpolate(flat) kind: f32,
    @location(3) @interpolate(flat) color: vec4<f32>,
    @location(4) @interpolate(flat) under: vec4<f32>,
};

@vertex
fn vs_quad(@builtin(vertex_index) vi: u32, q: QuadIn) -> QuadOut {
    var o: QuadOut;
    o.pos = to_clip(q.rect.xy + corner(vi) * q.rect.zw);
    o.rect = q.rect;
    o.uv = q.uv;
    o.kind = q.kind;
    o.color = q.color;
    o.under = q.under;
    return o;
}

// a fill: its colour and opacity replace what is there
@fragment
fn fs_fill(o: QuadOut) -> @location(0) vec4<f32> {
    return o.color;
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn lin3(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(linear(c.r), linear(c.g), linear(c.b));
}

// paint.rs text_coverage: kitty's text_composition_strategy (macOS: gamma 1.7, contrast 30 %)
fn coverage(a: f32, fg: vec3<f32>, under: vec3<f32>, coretext: bool) -> f32 {
    if !coretext {
        return a;
    }
    let y = vec3<f32>(0.2126, 0.7152, 0.0722);
    let weight = (1.0 - dot(lin3(fg), y) + dot(lin3(under), y)) * 0.5;
    return clamp((a + (pow(a, 1.7) - a) * weight) * 1.3, 0.0, 1.0);
}

// a glyph, into the frame's sRGB view: linear colour, blended in linear light
@fragment
fn fs_text(o: QuadOut) -> @location(0) vec4<f32> {
    // the exact texel under this pixel: masks are drawn 1:1 at whole-pixel origins
    let t = vec2<i32>(o.uv + floor(o.pos.xy - o.rect.xy));
    let a = textureLoad(atlas, t, 0).r;
    return vec4<f32>(lin3(o.color.rgb), coverage(a, o.color.rgb, o.under.rgb, o.kind > 1.5));
}

// --- slot images: the raster warped per column (gfx.rs ColumnMap / blend_packed) ------------

@group(1) @binding(0) var raster: texture_2d<u32>;
// per destination column: (source column << 8) | weight of the next column, or 0xffffffff for
// nothing; COLUMN_ROW columns per texture row
@group(1) @binding(1) var columns: texture_2d<u32>;
// gfx.rs `LinearLut`, LUT_ROW entries per row: row 0 sRGB byte -> linear light, rows 1.. linear -> sRGB
@group(1) @binding(2) var lut: texture_2d<u32>;

const COLUMN_ROW: u32 = 1024u;
const LUT_ROW: u32 = 256u;
const NONE: u32 = 0xffffffffu;

fn to_linear(c: vec3<u32>) -> vec3<u32> {
    return vec3<u32>(
        textureLoad(lut, vec2<i32>(i32(c.r), 0), 0).r,
        textureLoad(lut, vec2<i32>(i32(c.g), 0), 0).r,
        textureLoad(lut, vec2<i32>(i32(c.b), 0), 0).r,
    );
}

fn srgb_at(l: u32) -> u32 {
    return textureLoad(lut, vec2<i32>(i32(l % LUT_ROW), i32(1u + l / LUT_ROW)), 0).r;
}

fn to_srgb(l: vec3<u32>) -> vec3<u32> {
    return vec3<u32>(srgb_at(l.r), srgb_at(l.g), srgb_at(l.b));
}

struct ImageOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
};

@vertex
fn vs_image(@builtin(vertex_index) vi: u32, @location(0) rect: vec4<f32>) -> ImageOut {
    var o: ImageOut;
    o.pos = to_clip(rect.xy + corner(vi) * rect.zw);
    o.rect = rect;
    return o;
}

// gfx.rs `blend_packed` in the same integer arithmetic: straight-alpha pixel `a` toward `b` by w/256
// in linear light, colours weighted by alpha where the alphas differ
fn blend(a: vec4<u32>, b: vec4<u32>, w: u32) -> vec4<u32> {
    if w == 0u || all(a == b) {
        return a;
    }
    var wa = 256u - w;
    var wb = w;
    var alpha = a.a;
    if a.a != b.a {
        wa = a.a * (256u - w);
        wb = b.a * w;
        alpha = min((wa + wb + 128u) >> 8u, 255u);
    }
    let sum = wa + wb;
    if sum == 0u {
        return vec4<u32>(0u);
    }
    let l = (to_linear(a.rgb) * wa + to_linear(b.rgb) * wb + vec3<u32>(sum / 2u)) / vec3<u32>(sum);
    return vec4<u32>(to_srgb(l), alpha);
}

@fragment
fn fs_image(o: ImageOut) -> @location(0) vec4<f32> {
    let d = vec2<u32>(o.pos.xy - o.rect.xy);
    let code = textureLoad(columns, vec2<i32>(i32(d.x % COLUMN_ROW), i32(d.x / COLUMN_ROW)), 0).r;
    if code == NONE {
        discard;
    }
    let x0 = i32(code >> 8u);
    let w = code & 255u;
    let y = i32(d.y);
    let a = textureLoad(raster, vec2<i32>(x0, y), 0);
    var b = vec4<u32>(0u);
    if w != 0u {
        b = textureLoad(raster, vec2<i32>(x0 + 1, y), 0);
    }
    let p = blend(a, b, w);
    return vec4<f32>(vec3<f32>(p.rgb) / 255.0, f32(p.a) / 255.0);
}
