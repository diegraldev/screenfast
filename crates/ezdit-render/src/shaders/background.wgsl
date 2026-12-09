// Procedural and image/video backgrounds, ported start `BACKGROUND_FRAGMENT`.

struct BackgroundUniform {
    // rgb = start colour, a = kind (0 solid, 1 gradient, 2 media).
    from_color: vec4<f32>,
    // rgb = end colour.
    to_color: vec4<f32>,
    // x = angle radians, y = time seconds, z = preset (-1 none), w = radial flag.
    params: vec4<f32>,
    // x, y, width, height of the cover region in the source texture.
    uv_rect: vec4<f32>,
    // x = 1 when the media texture is NV12 (bindings 3/4) instead of RGBA.
    yuv: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: BackgroundUniform;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var u_texture: texture_2d<f32>;
@group(0) @binding(3) var u_y_plane: texture_2d<f32>;
@group(0) @binding(4) var u_uv_plane: texture_2d<f32>;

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

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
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
    var out: VertexOut;
    out.uv = vec2<f32>(a.x, 1.0 - a.y);
    out.position = vec4<f32>(a * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

fn hash21(p_in: vec2<f32>) -> f32 {
    var p = fract(p_in * vec2<f32>(123.34, 456.21));
    p += dot(p, p + vec2<f32>(45.32));
    return fract(p.x * p.y);
}

fn noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn fbm(p_in: vec2<f32>) -> f32 {
    var p = p_in;
    var value = 0.0;
    var amplitude = 0.5;
    for (var i = 0; i < 4; i += 1) {
        value += amplitude * noise(p);
        p *= 2.03;
        amplitude *= 0.5;
    }
    return value;
}

fn accent_color(start: vec3<f32>, end: vec3<f32>) -> vec3<f32> {
    return mix(start, end, 0.5) * 1.35 + vec3<f32>(0.02, 0.04, 0.05);
}

fn preset_color(index: i32, uv: vec2<f32>, start: vec3<f32>, end: vec3<f32>, time: f32) -> vec3<f32> {
    let accent = accent_color(start, end);
    let p = uv * vec2<f32>(1.7, 1.0);

    if (index == 0) {
        // Aurora: slow vertical curtains with a soft horizon glow.
        let n = fbm(p * 1.4 + vec2<f32>(time * 0.045, -time * 0.03));
        let band = smoothstep(0.15, 0.85, uv.y + 0.55 * (n - 0.5) + 0.12 * sin(uv.x * 3.0 + time * 0.2));
        let color = mix(start * 0.62, end, band);
        let ribbon = smoothstep(0.28, 0.0, abs(uv.y - (0.58 + 0.16 * sin(uv.x * 2.4 + time * 0.14))));
        return color + accent * ribbon * 0.42;
    }

    if (index == 1) {
        // Mesh: four drifting radial blobs.
        var color = start * 0.68;
        for (var i = 0; i < 4; i += 1) {
            let fi = f32(i);
            let center = vec2<f32>(
                0.5 + 0.34 * sin(time * 0.11 + fi * 1.7),
                0.5 + 0.30 * cos(time * 0.09 + fi * 2.3),
            );
            let d = distance(p, center);
            let tint = mix(accent, end, fi / 3.0);
            color += tint * smoothstep(0.62, 0.0, d) * 0.34;
        }
        return color;
    }

    if (index == 2) {
        // Waves: layered horizontal bands.
        let wave = sin(uv.x * 5.0 + time * 0.35) * 0.05
            + sin(uv.x * 2.2 - time * 0.22) * 0.07;
        let bands = smoothstep(0.0, 1.0, uv.y + wave + 0.1 * sin(uv.x * 3.5 - time * 0.18));
        let color = mix(start * 0.7, end, bands);
        let crest = smoothstep(0.06, 0.0, abs(uv.y + wave - 0.55));
        return color + accent * crest * 0.22;
    }

    if (index == 3) {
        // Plasma: interference of three waves.
        let v = sin(p.x * 4.0 + time * 0.3)
            + sin(p.y * 5.0 - time * 0.22)
            + sin((p.x + p.y) * 3.2 + time * 0.17);
        let t = clamp(v / 6.0 + 0.5, 0.0, 1.0);
        let color = mix(start, end, smoothstep(0.1, 0.9, t));
        return color + accent * smoothstep(0.75, 1.0, t) * 0.18;
    }

    if (index == 4) {
        // Sunset: deep vertical gradient with a slow sun.
        let horizon = smoothstep(1.0, 0.15, uv.y);
        let color = mix(start * 0.35, end, horizon);
        let sun = vec2<f32>(0.62 + 0.06 * sin(time * 0.07), 0.28 + 0.02 * cos(time * 0.05));
        let glow = smoothstep(0.55, 0.0, distance(uv, sun));
        let haze = smoothstep(0.08, 0.0, abs(uv.y - 0.52));
        return color + accent * glow * 0.55 + accent * haze * 0.16;
    }

    // Silk: domain-warped fbm.
    let warp = vec2<f32>(
        fbm(p * 1.1 + time * 0.03),
        fbm(p * 1.1 + vec2<f32>(5.2, 1.3) - time * 0.025),
    );
    let silk = fbm(p * 1.8 + warp * 2.4 + time * 0.04);
    let folds = smoothstep(0.18, 0.82, silk);
    let color = mix(start * 0.6, end, folds);
    return color + accent * pow(folds, 3.0) * 0.2;
}

@fragment
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let uv = input.uv;
    let start = u.from_color.rgb;
    let kind = i32(u.from_color.a);
    let end = u.to_color.rgb;

    let media_uv = u.uv_rect.xy + clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)) * u.uv_rect.zw;
    var media = textureSample(u_texture, u_sampler, media_uv);
    if (u.yuv.x > 0.5) {
        media = nv12_sample(media_uv);
    }

    if (kind == 2) {
        return vec4<f32>(media.rgb, 1.0);
    }

    let angle = u.params.x;
    let time = u.params.y;
    let preset = i32(u.params.z);
    let radial = u.params.w > 0.5;

    var color: vec3<f32>;
    if (kind == 0) {
        color = start;
    } else if (preset >= 0) {
        color = preset_color(preset, uv, start, end, time);
    } else {
        var t: f32;
        if (radial) {
            let d = length((uv - vec2<f32>(0.5)) * vec2<f32>(1.35, 1.0));
            t = clamp(d * 1.5, 0.0, 1.0);
        } else {
            // CSS angles: 0deg points up, 90deg right. uv has a top-left origin.
            let dir = vec2<f32>(sin(angle), -cos(angle));
            t = clamp(dot(uv - vec2<f32>(0.5), dir) + 0.5, 0.0, 1.0);
        }
        color = mix(start, end, smoothstep(0.0, 1.0, t));
    }

    // Subtle vignette keeps the frame grounded without a texture fetch.
    let vignette = smoothstep(1.08, 0.22, length((uv - vec2<f32>(0.5)) * vec2<f32>(1.1, 1.0)));
    color *= 0.84 + 0.16 * vignette;
    return vec4<f32>(color, 1.0);
}
