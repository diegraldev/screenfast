// Dual-Kawase downsample and upsample, ported from `DOWNSAMPLE_FRAGMENT`/`UPSAMPLE_FRAGMENT`.

struct BlurUniform {
    // 1 / source width, 1 / source height.
    texel: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: BlurUniform;
@group(0) @binding(1) var u_sampler: sampler;
@group(0) @binding(2) var u_texture: texture_2d<f32>;
@group(0) @binding(3) var u_texture_blend: texture_2d<f32>;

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
    out.uv = a;
    out.position = vec4<f32>(a * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

// Flipped variant used by the blend pass, whose sources already sit in scene
// orientation (the down/up chain flips twice and cancels itself out).
@vertex
fn vs_main_flip(@builtin(vertex_index) index: u32) -> VertexOut {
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

@fragment
fn fs_downsample(input: VertexOut) -> @location(0) vec4<f32> {
    let uv = input.uv;
    let t = u.texel.xy;
    var sum = textureSample(u_texture, u_sampler, uv) * 4.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(-t.x, -t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(t.x, -t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(-t.x, t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(t.x, t.y));
    return sum / 8.0;
}

@fragment
fn fs_upsample(input: VertexOut) -> @location(0) vec4<f32> {
    let uv = input.uv;
    let t = u.texel.xy;
    var sum = textureSample(u_texture, u_sampler, uv) * 4.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(-t.x, 0.0)) * 2.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(t.x, 0.0)) * 2.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(0.0, -t.y)) * 2.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(0.0, t.y)) * 2.0;
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(-t.x, -t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(t.x, -t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(-t.x, t.y));
    sum += textureSample(u_texture, u_sampler, uv + vec2<f32>(t.x, t.y));
    return sum / 16.0;
}

// Fractional-depth blend between the two surrounding integer-depth results;
// texel.z carries the blend factor.
@fragment
fn fs_blend(input: VertexOut) -> @location(0) vec4<f32> {
    let shallower = textureSample(u_texture, u_sampler, input.uv);
    let deeper = textureSample(u_texture_blend, u_sampler, input.uv);
    return mix(shallower, deeper, clamp(u.texel.z, 0.0, 1.0));
}
