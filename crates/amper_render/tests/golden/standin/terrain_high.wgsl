@group(1) @binding(6) var detail_map: texture_2d<f32>;

@fragment fn terrain(v: Fragment) -> @location(0) vec4<f32> {
    let detail = textureSample(detail_map, map_sampler, v.world.xz).rgb;
    let lighting = sample_sh(v.normal) + vec3(0.25 + shadow_visibility(v.world));
    return vec4(tinted(v).rgb * detail * lighting, 1.0);
}
