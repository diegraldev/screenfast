// Post pass: camera motion blur and the zoom spotlight, ported from `POST_FRAGMENT`.
//
// The quad is drawn without a vertical flip so the output keeps the scene texture's y-down
// orientation; the final present pass performs the same flip it always has.

struct PostUniform {
    // xy = motion-blur UV offset at half a frame, zw = output resolution.
    velocity: vec4<f32>,
    // xy = spotlight centre in device pixels, z = radius px, w = feather px.
    spotlight: vec4<f32>,
    // x = dim 0..1, y = enabled flag.
    spot: vec4<f32>,
    // Lens effect: x = barrel distortion, y = vignette strength, zw = centre px.
    lens: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: PostUniform;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var u_texture: texture_2d<f32>;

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
    // y-down: uv (0, 0) is the top-left texel.
    out.uv = vec2<f32>(a.x, 1.0 - a.y);
    out.position = vec4<f32>(a * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

fn motion_blurred(uv: vec2<f32>) -> vec4<f32> {
    let velocity = u.velocity.xy;
    if (dot(velocity, velocity) < 1e-12) {
        return textureSample(u_texture, u_sampler, uv);
    }
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = 0; i < 8; i = i + 1) {
        let t = (f32(i) + 0.5) / 8.0 * 2.0 - 1.0;
        let weight = exp(-2.0 * t * t);
        sum = sum + textureSample(u_texture, u_sampler, uv + velocity * t) * weight;
        total = total + weight;
    }
    return sum / total;
}

// Optical lens warp (Lens zoom effect): pulls the sampling position radially
// around the lens centre so the zoomed area bulges like a macro lens, then
// splits R/B a hair further out for a faint chromatic fringe. At zero
// distortion this is the identity — `lens_uv` is bit-exact `uv`.
fn lens_uv(uv: vec2<f32>) -> vec2<f32> {
    let distortion = u.lens.x;
    if (distortion == 0.0) {
        return uv;
    }
    let resolution = max(u.velocity.zw, vec2<f32>(1.0));
    let centre = u.lens.zw / resolution;
    let offset = uv - centre;
    let aspect_offset = offset * vec2<f32>(resolution.x / resolution.y, 1.0);
    let r2 = dot(aspect_offset, aspect_offset);
    let factor = 1.0 + distortion * r2 * 1.5;
    return centre + offset * factor;
}

@fragment
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let resolution = u.velocity.zw;
    let warped = lens_uv(input.uv);
    var base = motion_blurred(warped);

    // Chromatic fringe + soft focus vignette (Lens effect only; at zero vignette
    // and distortion both terms vanish and base is returned untouched below).
    if (u.lens.x != 0.0 || u.lens.y > 0.0) {
        let centre = u.lens.zw / max(resolution, vec2<f32>(1.0));
        let offset = warped - centre;
        let aspect_offset = offset * vec2<f32>(resolution.x / resolution.y, 1.0);
        let r2 = dot(aspect_offset, aspect_offset);
        let ca = offset * (u.lens.x * r2 * 0.35);
        base.r = textureSample(u_texture, u_sampler, warped + ca).r;
        base.b = textureSample(u_texture, u_sampler, warped - ca).b;
        let rim = smoothstep(0.18, 0.85, sqrt(r2));
        let focus = 1.0 - clamp(u.lens.y, 0.0, 1.0) * 0.38 * rim;
        base = vec4<f32>(base.rgb * focus, base.a);
    }

    if (u.spot.y < 0.5) {
        return base;
    }

    let distance_to_focus = length(input.uv * resolution - u.spotlight.xy) - u.spotlight.z;
    let feather = max(u.spotlight.w, 0.5);
    let mask = 1.0 - smoothstep(-feather, 0.0, distance_to_focus);
    if (mask > 0.999) {
        return base;
    }

    let blur_radius = max(4.0, feather * 0.5);
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 8; i = i + 1) {
        let angle = (f32(i) + 0.5) / 8.0 * 6.2831853;
        let offset = vec2<f32>(cos(angle), sin(angle)) * blur_radius / resolution;
        sum = sum + textureSample(u_texture, u_sampler, warped + offset);
    }
    let blurred = sum / 8.0;
    let dimmed = blurred.rgb * (1.0 - clamp(u.spot.x, 0.0, 1.0));
    return vec4<f32>(mix(dimmed, base.rgb, mask), 1.0);
}
