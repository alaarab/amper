@fragment fn terrain(v: Fragment) -> @location(0) vec4<f32> {
    let stripe = smoothstep(0.3, 0.7, fract(v.world.x * globals.controls.y));
    return vec4(tinted(v).rgb * mix(0.65, 1.0, stripe), 1.0);
}
