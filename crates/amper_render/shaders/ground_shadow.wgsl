@fragment fn ground_shadow(v: Fragment) -> @location(0) vec4<f32> {
    let radius = length(v.uv * 2.0 - vec2(1.0));
    let coverage = 1.0 - smoothstep(0.1, 1.0, radius);
    return vec4(0.0, 0.0, 0.0, coverage * v.payload_a.w);
}
