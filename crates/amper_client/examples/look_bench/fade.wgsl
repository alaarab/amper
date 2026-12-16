// Hold the shading fixed across both coverage methods.
fn stone(v: Fragment) -> vec3f {
    let n = normalize(v.normal);
    return v.payload_a.rgb * (sample_sh(n) + frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0));
}

@fragment fn stipple(v: Fragment) -> @location(0) vec4f {
    let pixel = floor(v.clip.xy);
    let threshold = fract(52.9829189 * fract(dot(pixel, vec2f(0.06711056, 0.00583715))));
    if v.payload_a.a < threshold + 0.00001 { discard; }
    return vec4f(stone(v), 1.);
}

@fragment fn soft(v: Fragment) -> @location(0) vec4f {
    return vec4f(stone(v), v.payload_a.a);
}

@fragment fn haze(v: Fragment) -> @location(0) vec4f {
    return v.payload_a;
}

// Opaque HDR alpha is the extraction weight. No blending with the scene.
@fragment fn weighted_core(v: Fragment) -> @location(0) vec4f {
    return v.payload_a;
}
