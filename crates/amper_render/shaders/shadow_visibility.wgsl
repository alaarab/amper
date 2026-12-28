fn sample_cascade(world: vec3<f32>, index: u32) -> f32 {
    let projected = frame.shadow_clip[index] * vec4(world, 1.0);
    let clip = projected.xyz / projected.w;
    if any(abs(clip.xy) > vec2(1.0)) || clip.z < 0.0 || clip.z > 1.0 {
        return 1.0;
    }
    // The atlas is one row of square tiles: `count` tiles wide and one tile high.
    // Offsets and the texel size are in units of the atlas width, so their v scales by `count`.
    let tile = vec2(1.0 / frame.shadow_settings.w, 1.0);
    let across = vec2(1.0, frame.shadow_settings.w);
    let origin = vec2(tile.x * f32(index), 0.0);
    let uv = (clip.xy * vec2(0.5, -0.5) + 0.5) * tile + origin;
    let texel = frame.caster_bias.z * across;
    let min_uv = origin + texel * 0.5;
    let max_uv = origin + tile - texel * 0.5;
    return filter_cascade(uv, texel, min_uv, max_uv, clip.z, index);
}

fn sphere_distance2(world: vec3<f32>, index: u32) -> f32 {
    let sphere = frame.shadow_spheres[index];
    let delta = world - sphere.xyz;
    return dot(delta, delta) / max(1e-20, sphere.w * sphere.w);
}

fn shadow_visibility(world: vec3<f32>) -> f32 {
    let count = u32(frame.shadow_settings.w);
    var lit = 1.0;
    for (var i = 0u; i < count; i++) {
        let r2 = sphere_distance2(world, i);
        if frame.shadow_spheres[i].w <= 0.0 || r2 >= 1.0 { continue; }
        let start = frame.shadow_filter.x;
        // Share one filter call site so the forward shader only inlines it once.
        // Sample the next cascade only where the two spheres overlap.
        for (var layer = i; layer < count; layer++) {
            var blend = 0.0;
            if layer != i {
                if r2 <= start { break; }
                let next_r2 = sphere_distance2(world, layer);
                if frame.shadow_spheres[layer].w <= 0.0 || next_r2 >= 1.0 { break; }
                // If the second sphere starts inside the band, compress the
                // transition to the available overlap. Either edge has zero slope.
                let entering = (r2 - start) * min(1.0, (1.0 - next_r2) / (1.0 - start));
                blend = smoothstep(0.0, 1.0, entering / (entering + (1.0 - r2)));
            }
            let value = sample_cascade(world, layer);
            if layer == i { lit = value; }
            else { lit = mix(lit, value, blend); break; }
        }
        break;
    }
    let d2 = dot(world - frame.eye.xyz, world - frame.eye.xyz);
    let fade = clamp(d2 * frame.shadow_settings.y + frame.shadow_settings.z, 0.0, 1.0);
    return mix(1.0, lit, (1.0 - fade) * frame.shadow_settings.x);
}
