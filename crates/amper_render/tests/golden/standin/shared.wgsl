struct Globals {
    tint: vec4<f32>,
    controls: vec4<f32>,
}
@group(0) @binding(2) var<uniform> globals: Globals;

fn tinted(v: Fragment) -> vec4<f32> {
    return textureSample(base_map, surface_sampler, v.uv) * surface.color * globals.tint;
}
