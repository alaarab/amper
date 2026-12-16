// Only the selected term reaches the scene color attachment. Compress HDR
// contributions before writing to the Medium preset's sRGB attachment.
fn debug_radiance(value: vec3<f32>) -> vec3<f32> {
    let linear = max(value, vec3(0.0));
    return linear / (1.0 + max(max(linear.r, linear.g), linear.b));
}

fn debug_color(terms: DebugTerms) -> vec4<f32> {
    var color = vec3(0.0);
    switch frame.point_meta.y {
        case 1u: { color = terms.albedo; }
        case 2u: { color = terms.world_normal * 0.5 + 0.5; }
        case 3u: { color = vec3(terms.shadow_factor); }
        case 4u: { color = debug_radiance(terms.direct_diffuse); }
        case 5u: { color = debug_radiance(terms.direct_specular); }
        case 6u: { color = debug_radiance(terms.ambient); }
        case 7u: { color = debug_radiance(terms.emission); }
        case 8u: { color = vec3(terms.ao); }
        default: {}
    }
    // Not `saturate`: this text is appended to the game's module, and a game may declare its own
    // scalar `saturate`, which then shadows the builtin here too.
    return vec4(clamp(color, vec3(0.0), vec3(1.0)), 1.0);
}

@fragment fn amper_debug_unsupported(v: Fragment) -> @location(0) vec4<f32> {
    if frame.point_meta.y == 13u { return vec4(v.capture_class.rgb, 1.0); }
    return vec4(1.0, 0.0, 1.0, 1.0);
}
