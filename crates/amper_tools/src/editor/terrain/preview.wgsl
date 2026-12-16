@group(1) @binding(6) var tiles: texture_2d<f32>;

@fragment fn terrain_preview(v: Fragment) -> @location(0) vec4<f32> {
    let periods = array(PERIODS);
    let weights = v.payload_a / max(dot(v.payload_a, vec4(1.0)), 1.0);
    let dx = dpdx(v.world.xz);
    let dy = dpdy(v.world.xz);
    var color = vec3(0.0);
    for (var i = 0u; i < 4u; i++) {
        let layer = u32(v.payload_b[i]);
        let period = periods[layer];
        let cell = vec2<f32>(vec2(layer % 8u, layer / 8u));
        let footprint = max(length(dx), length(dy)) * 128.0 / period;
        let level = clamp(log2(max(footprint, 1.0)), 0.0, 6.0);
        let edge = exp2(ceil(level)) * 0.5 / 128.0;
        let uv = clamp(fract(v.world.xz / period), vec2(edge), vec2(1.0 - edge));
        color += weights[i] * textureSampleLevel(tiles, surface_sampler, (cell + uv) / vec2(8.0, 4.0), level).rgb;
    }
    let n = normalize(v.normal);
    let light = sample_sh(n) + frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0);
    return vec4(color * light, 1.0);
}
