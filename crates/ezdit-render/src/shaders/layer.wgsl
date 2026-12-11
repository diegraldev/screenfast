// SDF layer shader: rounded/circle/square masks with morph, soft shadow, crop/cover UVs,
// device frames and webcam matte. Ported from `LAYER_VERTEX` + `LAYER_FRAGMENT`.

struct LayerUniform {
    // x, y, width, height in device pixels.
    rect: vec4<f32>,
    // target width, height.
    resolution: vec4<f32>,
    // rotation radians, shadow/frame expansion px, corner radius px, opacity.
    settings: vec4<f32>,
    // shadow alpha, shadow blur px, shadow offset y px.
    shadow: vec4<f32>,
    // cover UV rect.
    uv_rect: vec4<f32>,
    // frame kind, frame pad px.
    frame: vec4<f32>,
    // rgb frame colour.
    frame_color: vec4<f32>,
    // mask kind, mask next kind, morph, mask radius.
    mask_a: vec4<f32>,
    // mask feather, border width px.
    mask_b: vec4<f32>,
    // rgb border colour.
    border_color: vec4<f32>,
    // matte enabled, matte softness, content width, content height.
    matte: vec4<f32>,
    // x = 1 when sampling NV12 planes (bindings 4/5) instead of the RGBA texture.
    yuv: vec4<f32>,
    // Webcam background blur: x = enabled, y = strength in 0..=1. The person
    // (matte alpha near 1) stays sharp; only the background is blurred.
    background_blur: vec4<f32>,
    // 3D zoom tilt: pitch rad, yaw rad, perspective distance px (0 = flat), reserved.
    tilt: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: LayerUniform;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var u_texture: texture_2d<f32>;
@group(0) @binding(3) var u_matte: texture_2d<f32>;
@group(0) @binding(4) var u_y_plane: texture_2d<f32>;
@group(0) @binding(5) var u_uv_plane: texture_2d<f32>;

// BT.709 limited-range NV12 -> straight RGBA, identical to the former convert pass.
fn nv12_sample(uv: vec2<f32>) -> vec4<f32> {
    let y = (textureSample(u_y_plane, u_sampler, uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    let uvv = textureSample(u_uv_plane, u_sampler, uv).rg;
    let cb = (uvv.r - 128.0 / 255.0) * (255.0 / 224.0);
    let cr = (uvv.g - 128.0 / 255.0) * (255.0 / 224.0);
    let r = y + 1.5748 * cr;
    let g = y - 0.187324 * cb - 0.468124 * cr;
    let b = y + 1.8556 * cb;
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

// Samples the layer content at an offset UV (RGBA texture or NV12 planes).
// Used only by the webcam background-blur taps; clamped sampler keeps edges safe.
fn sample_offset(uv: vec2<f32>, offset: vec2<f32>) -> vec4<f32> {
    let sampled_uv = clamp(uv + offset, vec2<f32>(0.0), vec2<f32>(1.0));
    if (u.yuv.x > 0.5) {
        return nv12_sample(sampled_uv);
    }
    return textureSample(u_texture, u_sampler, sampled_uv);
}

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    let a = corners[index];
    let content = u.rect.zw;
    let expand = u.settings.y;
    let size = content + vec2<f32>(expand * 2.0);
    let local = (a - vec2<f32>(0.5)) * size;
    let rotation = u.settings.x;
    let c = cos(rotation);
    let s = sin(rotation);
    let rotated = vec2<f32>(local.x * c - local.y * s, local.x * s + local.y * c);
    // 3D perspective tilt of the screen plane (zoom effects): yaw about the vertical axis,
    // then pitch about the horizontal axis, then the homography division w = 1 - z/persp.
    // Mirrored exactly by `ezdit_scene::project_tilt_point` for cursor placement. Feeding
    // the clip position as (ndc * w, w) makes the rasterizer perspective-correctly
    // interpolate `local`, so the SDF mask/texture stay glued to the tilted plane.
    var projected = rotated;
    var wgt = 1.0;
    let pitch = u.tilt.x;
    let yaw = u.tilt.y;
    let persp = u.tilt.z;
    if (persp > 0.0 && (pitch != 0.0 || yaw != 0.0)) {
        let cy = cos(yaw);
        let sy = sin(yaw);
        let cp = cos(pitch);
        let sp = sin(pitch);
        let x1 = rotated.x * cy;
        let z1 = -rotated.x * sy;
        let y2 = rotated.y * cp - z1 * sp;
        let z2 = rotated.y * sp + z1 * cp;
        wgt = max(1.0 - z2 / persp, 0.2);
        projected = vec2<f32>(x1 / wgt, y2 / wgt);
    }
    let center = u.rect.xy + content * 0.5;
    let px = center + projected;
    var out: VertexOut;
    out.position = vec4<f32>(
        (px.x / max(u.resolution.x, 1.0) * 2.0 - 1.0) * wgt,
        (1.0 - px.y / max(u.resolution.y, 1.0) * 2.0) * wgt,
        0.0,
        wgt,
    );
    out.local = local;
    return out;
}

fn rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(radius);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

// 0 rounded rect, 1 circle, 2 rounded square, 3 rectangle, 4 full.
fn shape_distance(p: vec2<f32>, size: vec2<f32>, radius: f32, kind: i32) -> f32 {
    let short_side = min(size.x, size.y);
    if (kind == 1) {
        return length(p) - short_side * 0.5;
    }
    if (kind == 2) {
        let r = select(short_side * 0.18, min(radius, short_side * 0.5), radius > 0.0);
        return rounded_box(p, size * 0.5, r);
    }
    if (kind == 3) {
        return rounded_box(p, size * 0.5, 0.0);
    }
    if (kind == 4) {
        return rounded_box(p, size * 0.5, 0.0);
    }
    return rounded_box(p, size * 0.5, min(radius, short_side * 0.5));
}

@fragment
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let p = input.local;
    let size = u.matte.zw;
    let radius = min(u.settings.z, min(size.x, size.y) * 0.5);
    let mask_kind = i32(u.mask_a.x);
    let mask_next = i32(u.mask_a.y);
    let mask_morph = u.mask_a.z;
    let mask_radius = u.mask_a.w;
    let mask_feather = u.mask_b.x;
    let border_width = u.mask_b.y;
    let opacity = u.settings.w;

    var distance_to_edge = shape_distance(p, size, mask_radius, mask_kind);
    if (mask_next != mask_kind && mask_morph > 0.0) {
        let next_distance = shape_distance(p, size, mask_radius, mask_next);
        distance_to_edge = mix(distance_to_edge, next_distance, mask_morph);
    }
    let feather = max(mask_feather, 0.75);
    let mask = 1.0 - smoothstep(-feather, 0.75, distance_to_edge);

    let content_uv = clamp(p / max(size, vec2<f32>(1.0)) + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0));
    let uv = u.uv_rect.xy + content_uv * u.uv_rect.zw;
    var texel = textureSample(u_texture, u_sampler, uv);
    if (u.yuv.x > 0.5) {
        texel = nv12_sample(uv);
    }
    let matte_sample = textureSample(u_matte, u_sampler, uv).r;

    var content_alpha = texel.a * mask * opacity;
    var content_color = texel.rgb;
    // Webcam background blur (the only matte mode): the person alpha selects
    // between the sharp texel and a cheap 9-tap blurred neighbourhood, so the
    // speaker stays perfectly sharp while everything behind them softens. The
    // matte uses the same crop/cover UVs as the colour, keeping the silhouette
    // aligned. Background pixels keep their alpha — nothing is cut out.
    if (u.background_blur.x > 0.5) {
        let edge = max(0.001, clamp(u.matte.y, 0.0, 1.0) * 0.5);
        let person = smoothstep(0.5 - edge, 0.5 + edge, matte_sample);
        if (person < 0.999) {
            let radius = clamp(u.background_blur.y, 0.0, 1.0) * 0.03;
            var blurred = texel.rgb * 2.0;
            blurred += sample_offset(uv, vec2<f32>(radius, 0.0)).rgb;
            blurred += sample_offset(uv, vec2<f32>(-radius, 0.0)).rgb;
            blurred += sample_offset(uv, vec2<f32>(0.0, radius)).rgb;
            blurred += sample_offset(uv, vec2<f32>(0.0, -radius)).rgb;
            let diagonal = radius * 0.7071;
            blurred += sample_offset(uv, vec2<f32>(diagonal, diagonal)).rgb;
            blurred += sample_offset(uv, vec2<f32>(-diagonal, diagonal)).rgb;
            blurred += sample_offset(uv, vec2<f32>(diagonal, -diagonal)).rgb;
            blurred += sample_offset(uv, vec2<f32>(-diagonal, -diagonal)).rgb;
            blurred += sample_offset(uv, vec2<f32>(radius * 2.0, 0.0)).rgb;
            blurred += sample_offset(uv, vec2<f32>(-radius * 2.0, 0.0)).rgb;
            blurred += sample_offset(uv, vec2<f32>(0.0, radius * 2.0)).rgb;
            blurred += sample_offset(uv, vec2<f32>(0.0, -radius * 2.0)).rgb;
            content_color = mix(blurred / 14.0, texel.rgb, person);
        }
    }
    let content_rgb = content_color * content_alpha;

    let frame_kind = i32(u.frame.x);
    let frame_pad = u.frame.y;
    var frame_mask = 0.0;
    var frame_rgb = u.frame_color.rgb;
    var frame_foreground = 0.0;
    var foreground_rgb = vec3<f32>(0.0);
    let outer_half = size * 0.5 + vec2<f32>(frame_pad);
    let outer_radius = min(radius + frame_pad, min(outer_half.x, outer_half.y));

    if (frame_kind > 0) {
        let frame_distance = rounded_box(p, outer_half, outer_radius);
        frame_mask = 1.0 - smoothstep(-0.75, 0.75, frame_distance);
        // Keep the bezel as a ring: the content area stays fully transparent so a
        // semi-transparent clip does not tint with the frame colour.
        let content_distance = rounded_box(p, size * 0.5, radius);
        frame_mask *= smoothstep(-0.75, 0.75, content_distance);
        let bar = max(frame_pad, 1.0);

        if (frame_kind == 1 || frame_kind == 2) {
            let light_radius = max(1.5, bar * 0.11);
            let base = vec2<f32>(-outer_half.x + bar * 0.6, -outer_half.y + bar * 0.5);
            for (var i = 0; i < 3; i += 1) {
                let light_distance = length(p - (base + vec2<f32>(f32(i) * light_radius * 2.8, 0.0))) - light_radius;
                let light_mask = 1.0 - smoothstep(-0.5, 0.5, light_distance);
                var light_color = vec3<f32>(0.23, 0.90, 0.36);
                if (i == 0) {
                    light_color = vec3<f32>(1.0, 0.37, 0.34);
                } else if (i == 1) {
                    light_color = vec3<f32>(1.0, 0.75, 0.18);
                }
                frame_rgb = mix(frame_rgb, light_color, light_mask);
            }
            if (frame_kind == 2) {
                let pill_center = vec2<f32>(0.0, -outer_half.y + bar * 0.5);
                let pill_distance = rounded_box(
                    p - pill_center,
                    vec2<f32>(outer_half.x * 0.55, max(2.0, bar * 0.2)),
                    bar * 0.2,
                );
                let pill_mask = 1.0 - smoothstep(-0.5, 0.5, pill_distance);
                frame_rgb = mix(frame_rgb, vec3<f32>(0.15, 0.18, 0.22), pill_mask * 0.9);
            }
        } else if (frame_kind == 3) {
            let base_center = vec2<f32>(0.0, size.y * 0.5 + frame_pad * 0.5);
            let base_distance = rounded_box(
                p - base_center,
                vec2<f32>(size.x * 0.5 + frame_pad * 1.1, max(2.0, frame_pad * 0.28)),
                frame_pad * 0.22,
            );
            let base_mask = 1.0 - smoothstep(-0.5, 0.5, base_distance);
            frame_rgb = mix(frame_rgb, vec3<f32>(0.18, 0.21, 0.26), base_mask);
        } else if (frame_kind == 4) {
            let notch_center = vec2<f32>(0.0, -size.y * 0.5 + frame_pad * 0.12);
            let notch_distance = rounded_box(
                p - notch_center,
                vec2<f32>(size.x * 0.16, max(2.0, frame_pad * 0.22)),
                frame_pad * 0.18,
            );
            frame_foreground = 1.0 - smoothstep(-0.75, 0.75, notch_distance);
            foreground_rgb = vec3<f32>(0.015, 0.02, 0.03);

            let home_center = vec2<f32>(0.0, size.y * 0.5 - frame_pad * 0.16);
            let home_distance = rounded_box(
                p - home_center,
                vec2<f32>(size.x * 0.18, max(1.0, frame_pad * 0.05)),
                frame_pad * 0.03,
            );
            let home_mask = 1.0 - smoothstep(-0.75, 0.75, home_distance);
            if (home_mask > frame_foreground) {
                frame_foreground = home_mask;
                foreground_rgb = vec3<f32>(0.70, 0.75, 0.80);
            }
        }
    }

    let shadow_offset = vec2<f32>(0.0, u.shadow.z);
    var shadow_distance = rounded_box(p - shadow_offset, size * 0.5, radius);
    if (frame_kind > 0) {
        shadow_distance = rounded_box(p - shadow_offset, outer_half, outer_radius);
    }
    var shadow = 0.0;
    if (u.shadow.x > 0.0) {
        shadow = (1.0 - smoothstep(-u.shadow.y * 0.5, u.shadow.y, shadow_distance))
            * u.shadow.x * (1.0 - max(mask, frame_mask));
    }

    let frame_alpha = frame_mask * opacity;
    var rgb = frame_rgb * frame_alpha;
    var alpha = frame_alpha;
    rgb = content_rgb + rgb * (1.0 - content_alpha);
    alpha = content_alpha + alpha * (1.0 - content_alpha);

    if (border_width > 0.0) {
        let border = 1.0 - smoothstep(
            border_width * 0.5,
            border_width * 0.5 + 1.0,
            abs(distance_to_edge),
        );
        let border_alpha = border * opacity;
        rgb = rgb * (1.0 - border_alpha) + u.border_color.rgb * border_alpha;
        alpha = alpha + border_alpha * (1.0 - alpha);
    }

    if (frame_foreground > 0.0) {
        let foreground = frame_foreground * opacity;
        rgb = rgb * (1.0 - foreground) + foreground_rgb * foreground;
    }

    alpha = alpha + shadow * (1.0 - alpha);
    return vec4<f32>(rgb, alpha);
}
