// BT.709 limited-range NV12 planes -> straight RGBA8.
//
// The vertex stage draws a fullscreen triangle. Texture coordinates are flipped vertically
// because wgpu's NDC has +Y up while a texture's first row is its top.

@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var uv_plane: texture_2d<f32>;
@group(0) @binding(2) var plane_sampler: sampler;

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
  let y = (textureSample(y_plane, plane_sampler, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
  let uv = textureSample(uv_plane, plane_sampler, in.uv).rg;
  let cb = (uv.r - 128.0 / 255.0) * (255.0 / 224.0);
  let cr = (uv.g - 128.0 / 255.0) * (255.0 / 224.0);
  let r = y + 1.5748 * cr;
  let g = y - 0.187324 * cb - 0.468124 * cr;
  let b = y + 1.8556 * cb;
  return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
