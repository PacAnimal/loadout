// Presents the GUI frame texture on the window surface, byte for byte, with its opacity as the
// surface composites it.

@group(0) @binding(0) var frame: texture_2d<f32>;

// 0: an opaque surface; 1: premultiplied alpha; 2: straight alpha
override ALPHA: u32 = 0u;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}

// the frame keeps straight colour and its opacity apart
fn out(rgb: vec3<f32>, a: f32) -> vec4<f32> {
    if ALPHA == 1u {
        return vec4<f32>(rgb * a, a);
    }
    if ALPHA == 2u {
        return vec4<f32>(rgb, a);
    }
    return vec4<f32>(rgb, 1.0);
}

@fragment
fn fs_blit(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(frame, vec2<i32>(pos.xy), 0);
    return out(c.rgb, c.a);
}

fn decode(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

// for an sRGB surface, which encodes what it is given: decoded here so the bytes on screen are
// the frame's bytes
@fragment
fn fs_blit_srgb(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(frame, vec2<i32>(pos.xy), 0);
    return out(vec3<f32>(decode(c.r), decode(c.g), decode(c.b)), c.a);
}
