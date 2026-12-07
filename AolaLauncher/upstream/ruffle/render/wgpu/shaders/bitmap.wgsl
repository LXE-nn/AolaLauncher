/// Shader used for drawing bitmap fills, with premultiplied Catmull-Rom Bicubic
/// upscaling + Texel-Space Anime4K/RCAS directional lineart sharpening when bitmaps
/// are drawn larger than their native resolution.
/// NOTE: The `common.wgsl` source is prepended to this before compilation.

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) mult_color: vec4<f32>,
    @location(2) add_color: vec4<f32>,
};

@group(1) @binding(0) var<uniform> transforms: array<common__Transforms, max_transforms>;
@group(2) @binding(0) var texture: texture_2d<f32>;
@group(2) @binding(1) var texture_sampler: sampler;
override late_saturate: bool = false;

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

fn luma_rgb(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

fn unpremul(c: vec4<f32>) -> vec3<f32> {
    return select(vec3<f32>(0.0), c.rgb / max(c.a, 1.0e-4), c.a > 1.0e-4);
}

/// Premultiplied Catmull-Rom bicubic filter + Texel-Space Contrast-Adaptive Sharpening
/// and Anime lineart tightening. Runs directly on the source bitmap's native texel grid
/// (1/dims), so 60x60 icons, 193x172 battle sprites, and posters sharpen cleanly at 2x-3x
/// without ever affecting vector art or MSAA fonts.
fn sample_superres_bitmap(uv: vec2<f32>, dims_i: vec2<i32>, mag_factor: f32) -> vec4<f32> {
    let fdims = vec2<f32>(dims_i);
    let pixel = uv * fdims - vec2<f32>(0.5);
    let base = vec2<i32>(floor(pixel));
    let f = fract(pixel);

    let wx = catmull_rom_weights(f.x);
    let wy = catmull_rom_weights(f.y);
    let max_coord = dims_i - vec2<i32>(1);

    var accum = vec4<f32>(0.0);
    var darkest = vec4<f32>(1.0);
    var brightest = vec4<f32>(0.0);

    for (var y = 0; y < 4; y++) {
        let cy = clamp(base.y + y - 1, 0, max_coord.y);
        var row = vec4<f32>(0.0);
        for (var x = 0; x < 4; x++) {
            let cx = clamp(base.x + x - 1, 0, max_coord.x);
            let s = textureLoad(texture, vec2<i32>(cx, cy), 0);
            row += s * wx[x];
            if (x >= 1 && x <= 2 && y >= 1 && y <= 2) {
                darkest = min(darkest, s);
                brightest = max(brightest, s);
            }
        }
        accum += row * wy[y];
    }

    let clamped = clamp(accum, darkest, brightest);
    let a = clamp(clamped.a, 0.0, 1.0);
    if (a <= 1.0e-4) {
        return vec4<f32>(0.0);
    }

    let bicubic_rgb = clamp(clamped.rgb / a, vec3<f32>(0.0), vec3<f32>(1.0));

    // Texel-space 4-neighbor cross around the nearest source texel.
    let center_coord = clamp(vec2<i32>(round(pixel)), vec2<i32>(0), max_coord);
    let s_n = textureLoad(texture, clamp(center_coord + vec2<i32>(0, -1), vec2<i32>(0), max_coord), 0);
    let s_s = textureLoad(texture, clamp(center_coord + vec2<i32>(0, 1), vec2<i32>(0), max_coord), 0);
    let s_w = textureLoad(texture, clamp(center_coord + vec2<i32>(-1, 0), vec2<i32>(0), max_coord), 0);
    let s_e = textureLoad(texture, clamp(center_coord + vec2<i32>(1, 0), vec2<i32>(0), max_coord), 0);

    // Alpha-weighted cardinal average prevents dark fringing at transparent edges.
    let w_sum = s_n.a + s_s.a + s_w.a + s_e.a;
    if (w_sum <= 0.25) {
        return vec4<f32>(bicubic_rgb * a, a);
    }

    let n_rgb = unpremul(s_n);
    let s_rgb = unpremul(s_s);
    let w_rgb = unpremul(s_w);
    let e_rgb = unpremul(s_e);
    let avg4 = (n_rgb * s_n.a + s_rgb * s_s.a + w_rgb * s_w.a + e_rgb * s_e.a) / w_sum;

    var mn = bicubic_rgb;
    var mx = bicubic_rgb;
    if (s_n.a > 0.2) { mn = min(mn, n_rgb); mx = max(mx, n_rgb); }
    if (s_s.a > 0.2) { mn = min(mn, s_rgb); mx = max(mx, s_rgb); }
    if (s_w.a > 0.2) { mn = min(mn, w_rgb); mx = max(mx, w_rgb); }
    if (s_e.a > 0.2) { mn = min(mn, e_rgb); mx = max(mx, e_rgb); }

    let local_range = mx - mn;
    let luma_range = luma_rgb(local_range);
    let edge_gate = smoothstep(0.025, 0.12, luma_range);

    // Texel-space contrast-adaptive sharpening + subtle anime dark-line tightening.
    let detail = bicubic_rgb - avg4;
    let dark_line_boost = select(0.0, 0.25, luma_rgb(bicubic_rgb) < luma_rgb(avg4));
    let gain = (0.72 + dark_line_boost) * mag_factor * edge_gate;
    let sharpened = clamp(
        bicubic_rgb + detail * gain,
        max(vec3<f32>(0.0), mn - local_range * 0.10),
        min(vec3<f32>(1.0), mx + local_range * 0.10),
    );

    return vec4<f32>(sharpened * a, a);
}

@vertex
fn main_vertex(in: common__VertexInputUv, @builtin(instance_index) instanceIndex: u32) -> VertexOutput {
    let pos = common__globals.global_matrix * (transforms[instanceIndex].world_matrix * vec4<f32>(in.position.x, in.position.y, 0.0, 1.0));
    return VertexOutput(pos, in.uv.xy / in.uv.z, transforms[instanceIndex].mult_color, transforms[instanceIndex].add_color);
}

@fragment
fn main_fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let base_sample: vec4<f32> = textureSample(texture, texture_sampler, in.uv);
    let dims_i = vec2<i32>(textureDimensions(texture));
    let dims = vec2<f32>(dims_i);
    let dx = dpdx(in.uv);
    let dy = dpdy(in.uv);
    let step = (abs(dx) + abs(dy)) * dims;
    let max_step = max(step.x, step.y);

    var color: vec4<f32> = base_sample;
    if (max_step > 1.35
        && in.uv.x >= 0.0 && in.uv.x <= 1.0
        && in.uv.y >= 0.0 && in.uv.y <= 1.0) {
        // 4-tap rotated-grid supersampling (RGSS) eliminates minification shimmer/jitter
        // when 250x250 H5 portraits or 2048px Spine atlases are downscaled onto small UI icons.
        let s0 = textureSample(texture, texture_sampler, clamp(in.uv + dx * 0.375 + dy * 0.125, vec2<f32>(0.0), vec2<f32>(1.0)));
        let s1 = textureSample(texture, texture_sampler, clamp(in.uv - dx * 0.375 - dy * 0.125, vec2<f32>(0.0), vec2<f32>(1.0)));
        let s2 = textureSample(texture, texture_sampler, clamp(in.uv - dx * 0.125 + dy * 0.375, vec2<f32>(0.0), vec2<f32>(1.0)));
        let s3 = textureSample(texture, texture_sampler, clamp(in.uv + dx * 0.125 - dy * 0.375, vec2<f32>(0.0), vec2<f32>(1.0)));
        color = (s0 + s1 + s2 + s3) * 0.25;
    } else if (max_step > 0.001
        && max_step < 0.85
        && max(dims.x, dims.y) >= 16.0
        && in.uv.x >= 0.0 && in.uv.x <= 1.0
        && in.uv.y >= 0.0 && in.uv.y <= 1.0) {
        let mag_factor = clamp((0.85 - max_step) / 0.40, 0.0, 1.0);
        color = sample_superres_bitmap(in.uv, dims_i, mag_factor);
    }

    if (color.a > 0.0) {
        color = vec4<f32>(color.rgb / color.a, color.a);
        color = color * in.mult_color + in.add_color;
        if (!late_saturate) {
            color = saturate(color);
        }
        color = vec4<f32>(color.rgb * color.a, color.a);
        if (late_saturate) {
            color = saturate(color);
        }
    }
    return color;
}
