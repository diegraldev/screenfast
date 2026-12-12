// SDF layer shader: rounded/circle/square masks with morph, soft shadow, crop/cover UVs,
// device frames and webcam matte. Ported from `LAYER_VERTEX` + `LAYER_FRAGMENT`.

struct LayerUniform {
    // x, y, width, height in device pixels.
    rect: vec4<f32>,
    // target width, height.
    resolution: vec4<f32>,
    // rotation radians, shadow/frame expansion px, corner radius px, opacity.
    settings: vec4<f32>,
    // shadow alpha, shadow blur px, shadow offset y px, shadow offset x px.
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
    // 3D zoom tilt: pitch rad, yaw rad, perspective distance px (0 = flat), Z-roll rad.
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
    // Clip rotation plus the zoom-effect Z-roll (Dolly lean, Float sway): both are
    // in-plane rotations about the layer centre, so they compose by addition here
    // and by `project_tilt_point_with_roll` on the CPU.
    let rotation = u.settings.x + u.tilt.w;
    let c = cos(rotation);
    let s = sin(rotation);
    let rotated = vec2<f32>(local.x * c - local.y * s, local.x * s + local.y * c);
    // 3D perspective tilt of the screen plane (zoom effects): yaw about the vertical axis,
    // then pitch about the horizontal axis, then the homography division w = 1 - z/persp.
    // Mirrored exactly by `ezdit_scene::project_tilt_point_with_roll` for cursor placement. Feeding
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

// Rounded box with different top/bottom corner radii (the radius follows the
// half the point is in; side distances are unaffected). Lets a window have
// rounded top corners over a square titlebar/content seam.
fn rounded_box_asym(p: vec2<f32>, half_size: vec2<f32>, r_top: f32, r_bottom: f32) -> f32 {
    let r = select(r_bottom, r_top, p.y < 0.0);
    let q = abs(p) - half_size + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Pixel-crisp coverage from an SDF: `w` is the analytic pixel footprint
// (`fwidth`, computed once per fragment in fs_main), so edges stay exactly
// 1px-anti-aliased at 1080p, 4K and under perspective tilt alike.
fn cov(dist: f32, w: f32) -> f32 {
    return 1.0 - smoothstep(-w, w, dist);
}

// Coverage of the band just inside a shape's edge (dist in [-width, 0]):
// the 1px specular rims and hairlines around the frames.
fn edge_band(dist: f32, width: f32, w: f32) -> f32 {
    return cov(dist, w) * (1.0 - cov(dist + width, w));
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
    // Analytic pixel footprint for all SDF coverage below (frame edges, rims).
    let pxw = clamp(max(fwidth(p.x), fwidth(p.y)), 0.5, 2.0);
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
    var content_rgb = content_color * content_alpha;

    let frame_kind = i32(u.frame.x);
    let frame_pad = u.frame.y;
    var frame_mask = 0.0;
    var frame_rgb = u.frame_color.rgb;
    var frame_foreground = 0.0;
    var foreground_rgb = vec3<f32>(0.0);
    // Elevated depth shadow: shifted opposite the tilt/lean (x from the zoom
    // lift channels, y the authored drop), so the window floats off its shadow.
    let shadow_offset = vec2<f32>(u.shadow.w, u.shadow.z);
    var shadow_distance = rounded_box(p - shadow_offset, size * 0.5, radius);

    // Device frames (kinds 1..4). `frame_pad` is the dominant allocation from
    // `frame_pad_for` (titlebar height / laptop chin+base / phone bezel); each
    // kind derives its own asymmetric insets, concentric radii and materials
    // from it below. The frame colour selects the chrome: dark (<0.35
    // luminance), light (>0.65) or neutral in between.
    if (frame_kind > 0) {
        let pad = max(frame_pad, 1.0);
        let short_side = min(size.x, size.y);
        let base_rgb = u.frame_color.rgb;
        let lum = dot(base_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        let chrome_dark = lum < 0.35;
        let chrome_light = lum > 0.65;
        var inset_top = pad;
        var inset_side = pad;
        var inset_bottom = pad;
        var screen_r_top = radius;
        var screen_r_bottom = radius;
        var outer_r_top = radius + pad;
        var outer_r_bottom = radius + pad;
        var chrome_rgb = base_rgb;
        var border_rgb = base_rgb;
        var rim_rgb = vec3<f32>(1.0);
        var rim_alpha = 0.14;
        if (chrome_light) {
            rim_rgb = vec3<f32>(0.0);
            rim_alpha = 0.10;
        } else if (!chrome_dark) {
            rim_alpha = 0.10;
        }

        if (frame_kind == 1 || frame_kind == 2) {
            // Window: the pad is the titlebar; sides/bottom are a hairline.
            inset_side = clamp(pad * 0.05, 1.0, 2.5);
            inset_bottom = inset_side;
            let inner_bottom = clamp(
                max(radius * 0.6, short_side * 0.011),
                short_side * 0.011,
                short_side * 0.018,
            );
            screen_r_top = 0.0;
            screen_r_bottom = inner_bottom;
            outer_r_top = max(inner_bottom + inset_side, short_side * 0.011);
            outer_r_bottom = inner_bottom + inset_bottom;
            if (chrome_dark) {
                chrome_rgb = mix(base_rgb, vec3<f32>(1.0), 0.10);
                border_rgb = mix(base_rgb, vec3<f32>(1.0), 0.16);
            } else if (chrome_light) {
                chrome_rgb = mix(base_rgb, vec3<f32>(0.0), 0.04);
                border_rgb = mix(base_rgb, vec3<f32>(0.0), 0.14);
            } else {
                border_rgb = mix(base_rgb, vec3<f32>(0.0), 0.12);
            }
        } else if (frame_kind == 3) {
            // Laptop lid: thin uniform bezel, shorter chin below the screen;
            // the remaining pad is the aluminium base lip (painted below).
            let bezel = pad * 0.30;
            inset_top = bezel;
            inset_side = bezel;
            inset_bottom = pad * 0.28;
            let sr = clamp(max(radius * 0.25, short_side * 0.004), 1.5, 10.0);
            screen_r_top = sr;
            screen_r_bottom = sr;
            outer_r_top = sr + inset_top;
            outer_r_bottom = sr + inset_bottom * 0.6;
            chrome_rgb = mix(base_rgb, vec3<f32>(0.008, 0.009, 0.011), 0.88);
        } else if (frame_kind == 4) {
            // Phone: uniform bezel, generous concentric corner radii.
            let sr = clamp(
                max(radius, short_side * 0.115),
                short_side * 0.10,
                short_side * 0.17,
            );
            screen_r_top = sr;
            screen_r_bottom = sr;
            outer_r_top = sr + pad;
            outer_r_bottom = sr + pad;
            chrome_rgb = mix(base_rgb, vec3<f32>(0.004, 0.005, 0.006), 0.92);
        }

        let outer_center = vec2<f32>(0.0, (inset_bottom - inset_top) * 0.5);
        let outer_half = vec2<f32>(
            size.x * 0.5 + inset_side,
            size.y * 0.5 + (inset_top + inset_bottom) * 0.5,
        );
        let r_cap = min(outer_half.x, outer_half.y);
        let outer_dist = rounded_box_asym(
            p - outer_center,
            outer_half,
            min(outer_r_top, r_cap),
            min(outer_r_bottom, r_cap),
        );
        let screen_dist = rounded_box_asym(
            p,
            size * 0.5,
            min(screen_r_top, short_side * 0.5),
            min(screen_r_bottom, short_side * 0.5),
        );
        shadow_distance = rounded_box_asym(
            p - shadow_offset - outer_center,
            outer_half,
            min(outer_r_top, r_cap),
            min(outer_r_bottom, r_cap),
        );
        // The frame defines the screen aperture: clip the content to it (and
        // to the outer silhouette) so square screen corners never poke past
        // rounded frame corners, and keep the frame a ring outside it.
        let aperture = cov(screen_dist, pxw) * cov(outer_dist, pxw);
        // The frame aperture replaces the clip mask: a window's content is
        // square under the titlebar and a phone's screen follows its bezel,
        // whatever corner radius the clip itself carries.
        content_alpha = texel.a * aperture * opacity;
        content_rgb = content_color * content_alpha;
        frame_mask = cov(outer_dist, pxw) * (1.0 - cov(screen_dist, pxw));
        frame_rgb = chrome_rgb;

        if (frame_kind == 1 || frame_kind == 2) {
            let bar = inset_top;
            let bar_cy = outer_center.y - outer_half.y + bar * 0.5;
            let in_title = 1.0 - smoothstep(-pxw, pxw, p.y + size.y * 0.5);
            frame_rgb = mix(border_rgb, chrome_rgb, in_title);
            // Hairline divider along the titlebar's bottom edge.
            var divider_rgb = mix(chrome_rgb, vec3<f32>(0.0), 0.28);
            if (chrome_light) {
                divider_rgb = mix(chrome_rgb, vec3<f32>(0.0), 0.16);
            }
            let div_line = abs(p.y + size.y * 0.5 + 0.5) - 0.5;
            let div_gate = 1.0 - smoothstep(-pxw, pxw, abs(p.x) - size.x * 0.5);
            let divider = (1.0 - smoothstep(-pxw, pxw, div_line)) * in_title * div_gate;
            frame_rgb = mix(frame_rgb, divider_rgb, divider);
            // 1px specular hairline just inside the outer edge.
            let rim = edge_band(outer_dist, 1.25, pxw);
            frame_rgb = mix(frame_rgb, rim_rgb, rim * rim_alpha);

            // Authentic traffic lights: #FF5F56 / #FFBD2E / #27C93F with a
            // darker inner rim and a faint top specular.
            let dot_r = clamp(bar * 0.21, 1.0, bar * 0.30);
            var lights = array<vec3<f32>, 3>(
                vec3<f32>(1.0, 0.3725, 0.3373),
                vec3<f32>(1.0, 0.7412, 0.1804),
                vec3<f32>(0.1529, 0.7882, 0.2471),
            );
            let dot_base = vec2<f32>(-outer_half.x + bar * 0.64, bar_cy);
            for (var i = 0; i < 3; i += 1) {
                let c = dot_base + vec2<f32>(f32(i) * dot_r * 3.6, 0.0);
                let col = lights[i];
                let rim_d = length(p - c) - dot_r * 1.18;
                frame_rgb = mix(frame_rgb, mix(col, vec3<f32>(0.0), 0.20), cov(rim_d, pxw));
                let fill_d = length(p - c) - dot_r;
                frame_rgb = mix(frame_rgb, col, cov(fill_d, pxw));
                let spec_d = length(p - (c + vec2<f32>(-dot_r * 0.32, -dot_r * 0.32))) - dot_r * 0.42;
                frame_rgb = mix(
                    frame_rgb,
                    vec3<f32>(1.0),
                    cov(spec_d, pxw) * cov(fill_d, pxw) * 0.22,
                );
            }

            if (frame_kind == 2) {
                // Browser: centred recessed URL pill with a hairline border.
                let pill_h = bar * 0.60;
                let pill_half = vec2<f32>(
                    min(outer_half.x * 0.52, size.x * 0.27),
                    pill_h * 0.5,
                );
                let pill_d = rounded_box(p - vec2<f32>(0.0, bar_cy), pill_half, pill_h * 0.5);
                var pill_rgb = mix(chrome_rgb, vec3<f32>(1.0), 0.10);
                if (chrome_light) {
                    pill_rgb = mix(chrome_rgb, vec3<f32>(0.0), 0.06);
                } else if (!chrome_dark) {
                    pill_rgb = mix(chrome_rgb, vec3<f32>(1.0), 0.05);
                }
                frame_rgb = mix(frame_rgb, pill_rgb, cov(pill_d, pxw));
                let pill_rim = edge_band(pill_d, 1.0, pxw);
                frame_rgb = mix(frame_rgb, rim_rgb, pill_rim * rim_alpha * 0.9);
            }
        } else if (frame_kind == 3) {
            // Laptop: black glass bezel, metallic aluminium rim and base lip
            // (the frame colour is the aluminium), webcam dot in the top bezel.
            var alu_rgb = mix(base_rgb, vec3<f32>(1.0), 0.08);
            if (chrome_dark) {
                alu_rgb = mix(base_rgb, vec3<f32>(1.0), 0.20);
            } else if (chrome_light) {
                alu_rgb = mix(base_rgb, vec3<f32>(0.0), 0.10);
            }
            let lid_rim = edge_band(outer_dist, clamp(inset_side * 0.16, 1.0, 2.0), pxw);
            var alu_rim_rgb = mix(alu_rgb, vec3<f32>(1.0), 0.25);
            if (chrome_light) {
                alu_rim_rgb = mix(alu_rgb, vec3<f32>(0.0), 0.05);
            }
            frame_rgb = mix(frame_rgb, alu_rim_rgb, lid_rim);

            let cam_r = clamp(inset_top * 0.17, 1.0, inset_top * 0.30);
            let cam_c = vec2<f32>(0.0, outer_center.y - outer_half.y + inset_top * 0.5);
            let cam_d = length(p - cam_c) - cam_r;
            frame_rgb = mix(frame_rgb, vec3<f32>(0.05, 0.07, 0.10), cov(cam_d, pxw));
            let glint_d = length(p - (cam_c + vec2<f32>(-cam_r * 0.3, -cam_r * 0.3))) - cam_r * 0.38;
            frame_rgb = mix(
                frame_rgb,
                vec3<f32>(0.35, 0.45, 0.55),
                cov(glint_d, pxw) * cov(cam_d, pxw) * 0.6,
            );

            // Base lip below the lid: slightly wider aluminium slab with a
            // snapped top-edge highlight and a centred thumb groove.
            let base_h = pad * 0.42;
            let base_half = vec2<f32>(outer_half.x + pad * 0.30, base_h * 0.5);
            let base_center = vec2<f32>(0.0, size.y * 0.5 + inset_bottom + base_h * 0.5);
            let base_d = rounded_box(p - base_center, base_half, base_h * 0.45);
            let base_mask = cov(base_d, pxw);
            frame_mask = max(frame_mask, base_mask);
            frame_rgb = mix(frame_rgb, alu_rgb, base_mask);
            var base_hi_rgb = mix(alu_rgb, vec3<f32>(1.0), 0.30);
            if (chrome_light) {
                base_hi_rgb = mix(alu_rgb, vec3<f32>(1.0), 0.10);
            }
            let base_rim = edge_band(base_d, 1.25, pxw);
            frame_rgb = mix(frame_rgb, base_hi_rgb, base_rim * 0.5);
            let groove_c = vec2<f32>(0.0, base_center.y - base_h * 0.18);
            let groove_half = vec2<f32>(short_side * 0.09, base_h * 0.16);
            let groove_d = rounded_box(p - groove_c, groove_half, base_h * 0.16);
            frame_rgb = mix(
                frame_rgb,
                mix(alu_rgb, vec3<f32>(0.0), 0.28),
                cov(groove_d, pxw) * base_mask * 0.8,
            );
            let groove_hi_d = rounded_box(
                p - (groove_c + vec2<f32>(0.0, 1.25)),
                groove_half,
                base_h * 0.16,
            );
            frame_rgb = mix(
                frame_rgb,
                mix(alu_rgb, vec3<f32>(1.0), 0.25),
                edge_band(groove_hi_d, 1.0, pxw) * base_mask * 0.35,
            );
        } else if (frame_kind == 4) {
            // Phone: titanium outer rim (the frame colour) around a thin
            // black inner bezel, with a specular sweep fading around the rim.
            var ti_rgb = mix(base_rgb, vec3<f32>(1.0), 0.10);
            if (chrome_dark) {
                ti_rgb = mix(base_rgb, vec3<f32>(0.55, 0.57, 0.60), 0.35);
            } else if (chrome_light) {
                ti_rgb = mix(base_rgb, vec3<f32>(0.0), 0.08);
            }
            let rim_w = clamp(pad * 0.30, 1.0, pad * 0.5);
            let ti_mask = edge_band(outer_dist, rim_w, pxw);
            frame_rgb = mix(frame_rgb, ti_rgb, ti_mask);
            let dir = normalize(p + vec2<f32>(0.001, 0.0));
            let spec = pow(max(dot(dir, normalize(vec2<f32>(-0.45, -1.0))), 0.0), 3.0);
            frame_rgb = mix(
                frame_rgb,
                mix(ti_rgb, vec3<f32>(1.0), 0.35),
                ti_mask * spec * 0.5,
            );
            // Dark seam between the titanium rim and the glass bezel.
            let seam = 1.0 - smoothstep(-pxw, pxw, abs(outer_dist + rim_w) - 0.5);
            frame_rgb = mix(frame_rgb, vec3<f32>(0.0), seam * 0.35);
            // Faint glass-edge highlight just outside the screen.
            let glass = 1.0 - smoothstep(-pxw, pxw, abs(screen_dist - 0.75) - 0.5);
            frame_rgb = mix(frame_rgb, vec3<f32>(1.0), glass * 0.10);

            // Dynamic Island pill floating over the screen, with its camera
            // lens, plus the iOS home indicator. Composed as one foreground
            // layer (lens over island, home disjoint from both).
            let island_h = clamp(short_side * 0.034, 3.0, short_side * 0.06);
            let island_w = short_side * 0.30;
            let island_c = vec2<f32>(0.0, -size.y * 0.5 + island_h * 0.5 + short_side * 0.045);
            let island_d = rounded_box(
                p - island_c,
                vec2<f32>(island_w * 0.5, island_h * 0.5),
                island_h * 0.5,
            );
            let island_mask = cov(island_d, pxw);
            var fg_rgb = vec3<f32>(0.008, 0.009, 0.010);
            let lens_c = island_c + vec2<f32>(island_w * 0.33, 0.0);
            let lens_d = length(p - lens_c) - island_h * 0.20;
            fg_rgb = mix(fg_rgb, vec3<f32>(0.10, 0.13, 0.18), cov(lens_d, pxw));
            let home_h = clamp(short_side * 0.007, 2.0, 6.0);
            let home_w = short_side * 0.36;
            let home_c = vec2<f32>(0.0, size.y * 0.5 - short_side * 0.035);
            let home_d = rounded_box(
                p - home_c,
                vec2<f32>(home_w * 0.5, home_h * 0.5),
                home_h * 0.5,
            );
            let home_mask = cov(home_d, pxw);
            fg_rgb = mix(fg_rgb, vec3<f32>(1.0), home_mask * 0.85);
            frame_foreground = max(max(island_mask, cov(lens_d, pxw)), home_mask);
            foreground_rgb = fg_rgb;
        }
    }

    // `shadow_distance` was resolved above (outer frame silhouette when framed).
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
