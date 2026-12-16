@group(0) @binding(0) var atlas: texture_depth_2d;
@group(0) @binding(1) var nearest_compare: sampler_comparison;
@group(0) @binding(2) var<uniform> cascade: vec4<u32>; // tile x, edge, atlas width, unused

@fragment fn present(v: Screen) -> @location(0) vec4<f32> {
    let pixel = min(vec2<u32>(v.uv * f32(cascade.y)), vec2(cascade.y - 1u));
    // The atlas is `cascade.z` wide and one tile (`cascade.y`) high.
    let uv = (vec2<f32>(pixel + vec2(cascade.x, 0u)) + 0.5) / vec2(f32(cascade.z), f32(cascade.y));
    if textureSampleCompareLevel(atlas, nearest_compare, uv, 1.0) == 1.0 {
        return vec4(0.0, 0.0, 0.0, 1.0);
    }

    // GLSL ES cannot textureLoad a depth texture through Naga. Compare at the
    // texel center to recover eight depth bits from the real caster pass.
    var low = 0.0;
    var high = 1.0;
    for (var bit = 0; bit < 8; bit += 1) {
        let mid = (low + high) * 0.5;
        if textureSampleCompareLevel(atlas, nearest_compare, uv, mid) == 1.0 {
            low = mid;
        } else {
            high = mid;
        }
    }
    return vec4(vec3(0.15 + 0.85 * (1.0 - low)), 1.0);
}
