@fragment fn scene_multiply(v: Screen) -> @location(0) vec4<f32> {
    let focus = effects.scene_focus_rim;
    let tint = effects.scene_tint_strength;
    let center_weight = effects.scene_multiply_params.x;
    let aspect = effects.scene_multiply_params.y;
    let distance = length((v.uv - focus.xy) * vec2(aspect, 1.0));
    let rim = smoothstep(focus.z, focus.w, distance);
    let amount = tint.a * mix(center_weight, 1.0, rim);
    return vec4(mix(vec3(1.0), tint.rgb, amount), 1.0);
}
