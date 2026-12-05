// Copies the offscreen editor preview into Rune's effect-slot viewport.

@group(0) @binding(0) var preview_texture: texture_2d<f32>;
@group(0) @binding(1) var preview_sampler: sampler;

struct VertexOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
  var positions = array<vec2<f32>, 3>(
    vec2<f32>(-1.0, -1.0),
    vec2<f32>(3.0, -1.0),
    vec2<f32>(-1.0, 3.0),
  );
  let p = positions[index];
  var out: VertexOut;
  out.position = vec4<f32>(p, 0.0, 1.0);
  out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
  return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
  return textureSample(preview_texture, preview_sampler, in.uv);
}

@fragment
fn fs_srgb(in: VertexOut) -> @location(0) vec4<f32> {
  let colour = textureSample(preview_texture, preview_sampler, in.uv);
  // The compositor works in display-encoded values; linearise when the target encodes on write.
  return vec4<f32>(pow(clamp(colour.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2)), colour.a);
}
