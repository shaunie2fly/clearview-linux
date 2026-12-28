struct OpticalParams {
    texel_size: vec2<f32>,
    axis_dir: vec2<f32>,        // (cos(theta), sin(theta)) along ghosting axis
    uv_rect: vec4<f32>,         // (u_min, v_min, u_max, v_max) crop for scrolling
    strength: f32,              // 0.0 .. 1.0 (0.0 = truly unfiltered raw)
    halo_clamp: f32,            // 0.05 .. 0.35
    smart_dark_amount: f32,     // 0.0 .. 1.0
    bg_luma_floor: f32,         // sRGB luma e.g. 0.094 (#16181D)
    fg_luma_ceil: f32,          // sRGB luma e.g. 0.854 (#D6DAE2)
    output_is_srgb: u32,        // 1 if swapchain expects linear input (sRGB surface)
    _pad: vec2<u32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_samp: sampler;
@group(0) @binding(2) var<uniform> params: OpticalParams;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Fullscreen triangle covering clip space [-1, 1] x [-1, 1] with v=0 at top.
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = mix(params.uv_rect.xy, params.uv_rect.zw, uvs[idx]);
    return out;
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn smart_polarity(rgb: vec3<f32>, amount: f32) -> vec3<f32> {
    if (amount <= 0.001) { return rgb; }
    let y = luma(rgb);
    let inv_y = mix(params.bg_luma_floor, params.fg_luma_ceil, 1.0 - y);
    let chroma = rgb - vec3<f32>(y);
    let remapped = clamp(vec3<f32>(inv_y) + chroma * 0.85, vec3<f32>(0.0), vec3<f32>(1.0));
    return mix(rgb, remapped, amount);
}

fn srgb_to_linear_ch(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_ch(c.r),
        srgb_to_linear_ch(c.g),
        srgb_to_linear_ch(c.b),
    );
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c0 = smart_polarity(textureSample(src_tex, src_samp, uv).rgb, params.smart_dark_amount);
    let step_uv = params.axis_dir * params.texel_size;
    let ortho = vec2<f32>(-params.axis_dir.y, params.axis_dir.x) * params.texel_size;

    let c_pos = smart_polarity(textureSample(src_tex, src_samp, uv + step_uv).rgb, params.smart_dark_amount);
    let c_neg = smart_polarity(textureSample(src_tex, src_samp, uv - step_uv).rgb, params.smart_dark_amount);
    let c_o1  = smart_polarity(textureSample(src_tex, src_samp, uv + ortho).rgb, params.smart_dark_amount);
    let c_o2  = smart_polarity(textureSample(src_tex, src_samp, uv - ortho).rgb, params.smart_dark_amount);

    let local_blur = 0.375 * (c_pos + c_neg) + 0.125 * (c_o1 + c_o2);
    let detail = c0 - local_blur;

    // Luminance-based halation guard: cap positive overshoot on already-bright pixels
    let pos_limit = params.halo_clamp * (1.0 - 0.55 * luma(c0));
    let clamped_detail = clamp(
        detail * (params.strength * 2.4),
        vec3<f32>(-params.halo_clamp),
        vec3<f32>(pos_limit),
    );

    // Sample unconditionally for naga uniformity, then guarantee exact c0 when strength == 0.0.
    let sharpened = clamp(c0 + clamped_detail, vec3<f32>(0.0), vec3<f32>(1.0));
    var out_rgb = mix(c0, sharpened, select(0.0, 1.0, params.strength > 0.001));
    if (params.output_is_srgb != 0u) {
        out_rgb = srgb_to_linear(out_rgb);
    }
    return vec4<f32>(out_rgb, 1.0);
}
