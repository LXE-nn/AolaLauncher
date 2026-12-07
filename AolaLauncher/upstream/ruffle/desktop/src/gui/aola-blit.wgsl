// Pure-f32 GPU Super-Resolution Blit Shader for Aola Star (RTX 5060 / Vulkan safe)
// sr_mode:
//   0u = Off (native 1:1 blit)
//   1u = AMD FSR 1.0 RCAS (sharpness = 0.85, crisp 1px contrast recovery)
//   2u = Anime4K f32 GPU 超分 (ThinLines + DarkenLines + RCAS — ideal for 960x560 static/dynamic posters!)
//   3u = Anime4K f32 强力超分 (Strong ThinLines + DarkenLines + RCAS)

struct VertexOutput {
    @location(0) tex_coord: vec2<f32>,
    @builtin(position) position: vec4<f32>,
};

fn srgb_to_linear(srgb: vec4<f32>) -> vec4<f32> {
    var rgb: vec3<f32> = srgb.rgb;
    if (srgb.a > 0.0) {
        rgb = rgb / srgb.a;
    }
    let a = rgb / 12.92;
    let b = pow((rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    let c = step(vec3<f32>(0.04045), rgb);
    return vec4<f32>(mix(a, b, c) * srgb.a, srgb.a);
}

@vertex
fn vs_main(
    @location(0) a_pos: vec2<f32>,
    @location(1) a_tex_coord: vec2<f32>,
) -> VertexOutput {
    var out: VertexOutput;
    out.tex_coord = a_tex_coord;
    out.position = vec4<f32>(a_pos, 0.0, 1.0);
    return out;
}

@group(0) @binding(0) var r_tex_color: texture_2d<f32>;
@group(0) @binding(1) var r_tex_sampler: sampler;

override sr_mode: u32 = 0u;

fn rcp_pos(x: f32) -> f32 {
    return 1.0 / max(x, 1.0e-20);
}

fn rcp_signed(x: f32) -> f32 {
    let s = select(-1.0, 1.0, x >= 0.0);
    return 1.0 / (s * max(abs(x), 1.0e-6));
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

fn load_px(sp: vec2<i32>, dims: vec2<i32>) -> vec3<f32> {
    return textureLoad(r_tex_color, clamp(sp, vec2<i32>(0), dims - vec2<i32>(1)), 0).rgb;
}

// Official AMD FidelityFX FSR 1.0 RCAS (Robust Contrast-Adaptive Sharpening).
fn apply_fsr_rcas(sp: vec2<i32>, dims: vec2<i32>, sharpness: f32) -> vec4<f32> {
    let e_full = textureLoad(r_tex_color, clamp(sp, vec2<i32>(0), dims - vec2<i32>(1)), 0);
    let e = e_full.rgb;
    let b = load_px(sp + vec2<i32>(0, -1), dims);
    let d = load_px(sp + vec2<i32>(-1, 0), dims);
    let f = load_px(sp + vec2<i32>(1, 0), dims);
    let h = load_px(sp + vec2<i32>(0, 1), dims);

    let mn4 = min(min(min(b, d), f), h);
    let mx4 = max(max(max(b, d), f), h);

    let peakY = -4.0;
    let hitMin = min(mn4, e) * vec3<f32>(
        rcp_pos(4.0 * mx4.r),
        rcp_pos(4.0 * mx4.g),
        rcp_pos(4.0 * mx4.b),
    );
    let hitMax = (vec3<f32>(1.0) - max(mx4, e)) * vec3<f32>(
        rcp_signed(4.0 * mn4.r - 4.0),
        rcp_signed(4.0 * mn4.g - 4.0),
        rcp_signed(4.0 * mn4.b - 4.0),
    );
    let lobeRGB = max(-hitMin, hitMax);
    let lobe = max(-0.1875, min(max(lobeRGB.r, max(lobeRGB.g, lobeRGB.b)), 0.0)) * sharpness;
    let rcpL = 1.0 / (4.0 * lobe + 1.0);
    let out_rgb = clamp((lobe * (b + d + f + h) + e) * rcpL, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(out_rgb, e_full.a);
}

// Pure-f32 GPU Anime4K v4 ThinLines + DarkenLines + RCAS.
// Specifically targets 960x560 static & 60-frame dynamic posters upscaled to 1920x1120/2880x1680:
// pushes blurred 2px anime outlines along the Sobel gradient back into crisp 1px ink lines
// and deepens dark lineart without touching bright skin/hair tones.
fn apply_anime4k_f32(uv: vec2<f32>, sp: vec2<i32>, dims: vec2<i32>, strength: f32) -> vec4<f32> {
    let fdims = vec2<f32>(dims);
    let e_full = textureLoad(r_tex_color, clamp(sp, vec2<i32>(0), dims - vec2<i32>(1)), 0);

    // 3x3 neighborhood at exact 1-pixel stride for Sobel gradient
    let tl = load_px(sp + vec2<i32>(-1, -1), dims);
    let tc = load_px(sp + vec2<i32>(0, -1), dims);
    let tr = load_px(sp + vec2<i32>(1, -1), dims);
    let ml = load_px(sp + vec2<i32>(-1, 0), dims);
    let mc = e_full.rgb;
    let mr = load_px(sp + vec2<i32>(1, 0), dims);
    let bl = load_px(sp + vec2<i32>(-1, 1), dims);
    let bc = load_px(sp + vec2<i32>(0, 1), dims);
    let br = load_px(sp + vec2<i32>(1, 1), dims);

    let l_tl = luma(tl); let l_tc = luma(tc); let l_tr = luma(tr);
    let l_ml = luma(ml); let l_mc = luma(mc); let l_mr = luma(mr);
    let l_bl = luma(bl); let l_bc = luma(bc); let l_br = luma(br);

    // Sobel gradient (points toward brighter side of anime outline)
    let gx = (l_tr + 2.0 * l_mr + l_br) - (l_tl + 2.0 * l_ml + l_bl);
    let gy = (l_bl + 2.0 * l_bc + l_br) - (l_tl + 2.0 * l_tc + l_tr);
    let grad_mag = sqrt(gx * gx + gy * gy);

    // 1. Gentle Anime4K ThinLines: only on strong, clean anime edges (avoids wood/water grain)
    var base_rgb = mc;
    if (grad_mag > 0.14) {
        let dir = vec2<f32>(gx, gy) / grad_mag;
        let warp_px = clamp(grad_mag * 0.25 * strength, 0.0, 0.35);
        let warped_uv = clamp(uv + dir * (warp_px / fdims), vec2<f32>(0.0), vec2<f32>(1.0));
        let warped = textureSample(r_tex_color, r_tex_sampler, warped_uv).rgb;
        let mn3 = min(min(min(tc, bc), min(ml, mr)), mc);
        let mx3 = max(max(max(tc, bc), max(ml, mr)), mc);
        base_rgb = clamp(mix(mc, warped, 0.35), mn3, mx3);
    }

    // 2. Subtle Anime4K DarkenLines: gated so fine textures stay silky smooth
    let avg4 = (tc + bc + ml + mr) * 0.25;
    let avg_l = luma(avg4);
    let cur_l = luma(base_rgb);
    let dark_diff = max(0.0, avg_l - cur_l - 0.03);
    let dark_amount = clamp(dark_diff * 0.55 * strength, 0.0, 0.08);
    let darkened = max(vec3<f32>(0.0), base_rgb - vec3<f32>(dark_amount));

    // 3. Clean RCAS micro-contrast pass
    let mn4 = min(min(tc, bc), min(ml, mr));
    let mx4 = max(max(tc, bc), max(ml, mr));
    let detail = darkened - avg4;
    let edge_gate = smoothstep(0.05, 0.18, luma(mx4 - mn4));
    let sharpened = clamp(
        darkened + detail * (0.30 * strength * edge_gate),
        max(vec3<f32>(0.0), min(mn4, darkened) - vec3<f32>(0.015)),
        min(vec3<f32>(1.0), max(mx4, darkened) + vec3<f32>(0.015)),
    );

    return vec4<f32>(sharpened, e_full.a);
}

fn sample_color(tex_coord: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(r_tex_color));
    let sp = vec2<i32>(floor(tex_coord * vec2<f32>(dims)));
    if (sr_mode == 1u) {
        return apply_fsr_rcas(sp, dims, 0.65);
    }
    if (sr_mode == 2u) {
        return apply_anime4k_f32(tex_coord, sp, dims, 0.70);
    }
    if (sr_mode == 3u) {
        return apply_anime4k_f32(tex_coord, sp, dims, 1.05);
    }
    return textureSample(r_tex_color, r_tex_sampler, tex_coord);
}

@fragment
fn fs_main_linear_framebuffer(in: VertexOutput) -> @location(0) vec4<f32> {
    return sample_color(in.tex_coord);
}

@fragment
fn fs_main_srgb_framebuffer(in: VertexOutput) -> @location(0) vec4<f32> {
    return srgb_to_linear(sample_color(in.tex_coord));
}
