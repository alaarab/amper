@vertex fn vfx_vertex(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    out.outline_normal = v.weights.rgb;
    out.tangent.w = v.weights.a;
    return out;
}

fn vfx_tint(v: Fragment) -> vec4<f32> {
    let texel = textureSample(base_map, surface_sampler, v.uv);
    var rgb = mix(BASE.rgb, v.payload_a.rgb, clamp(TINTABLE * v.payload_a.a, 0.0, 1.0)) * texel.rgb * v.outline_normal;
    if !ALPHA_OVER && max(rgb.r, max(rgb.g, rgb.b)) < 0.024 {
        rgb = v.payload_a.rgb;
        if max(rgb.r, max(rgb.g, rgb.b)) < 0.024 {
            rgb = vec3(1.0, 0.52, 0.17);
        }
    }
    return vec4(rgb, BASE.a * texel.a * v.tangent.w);
}

fn vfx_coverage(v: Fragment, tint: vec4<f32>) -> f32 {
    let alignment = clamp(abs(dot(normalize(v.normal), normalize(frame.eye.xyz - v.world))), 0.0, 1.0);
    var facing = 1.0;
    if FALLOFF > 0.0 {
        facing = pow(alignment, FALLOFF);
    } else if RIM > 0.0 {
        facing = pow(1.0 - alignment, RIM);
    }
    return clamp(tint.a * OPACITY * v.payload_a.a, 0.0, 1.0) * facing * v.payload_b.x;
}

// MEDIUM includes all LDR presets, even when the renderer falls back at runtime.
const CUSTOM_LIMIT: bool = !MEDIUM && EMISSION_LIMIT > 0.0;

@fragment fn vfx_opaque(v: Fragment) -> @location(0) vec4<f32> {
    let tint = vfx_tint(v);
    if vfx_coverage(v, tint) < 0.35 { discard; }
    return vec4(tint.rgb * min(select(1.28, EMISSION_LIMIT, CUSTOM_LIMIT), 1.0 + EMISSION + v.payload_b.y), 1.0);
}

fn transparent_coverage(v: Fragment, tint: vec4<f32>) -> f32 {
    var coverage = vfx_coverage(v, tint);
    if v.payload_b.z > 0.0 {
        let scene = reconstruct_world(v.clip.xy, load_scene_depth(vec2<i32>(v.clip.xy)));
        let separation = (frame.view * vec4(v.world - scene, 0.0)).z;
        coverage *= clamp(separation / v.payload_b.z, 0.0, 1.0);
    }
    if v.payload_b.w > 0.0 {
        coverage = min(coverage, v.payload_b.w);
    }
    return coverage;
}

fn vfx_surface(v: Fragment) -> vec4<f32> {
    let tint = vfx_tint(v);
    let coverage = transparent_coverage(v, tint);
    return vec4(tint.rgb * coverage, coverage);
}

@fragment fn vfx_alpha_over(v: Fragment) -> @location(0) vec4<f32> {
    return vfx_surface(v);
}

fn vfx_emission(v: Fragment) -> vec3<f32> {
    let tint = vfx_tint(v);
    let coverage = transparent_coverage(v, tint);
    var rgb = tint.rgb * (EMISSION + v.payload_b.y);
    if CUSTOM_LIMIT || v.payload_b.w > 0.0 {
        let peak = select(1.02 + 0.20 * v.payload_b.w, EMISSION_LIMIT, CUSTOM_LIMIT);
        rgb *= min(1.0, peak / max(0.001, max(rgb.r, max(rgb.g, rgb.b))));
    }
    return max(rgb * coverage, vec3(0.0));
}

@fragment fn vfx_additive(v: Fragment) -> @location(0) vec4<f32> {
    return vec4(vfx_emission(v), 0.0);
}

@fragment fn vfx_capture(v: Fragment) -> @location(0) vec4<f32> {
    if ALPHA_OVER {
        if vfx_surface(v).a <= 0.0 { discard; }
    } else if !any(vfx_emission(v) > vec3(0.0)) { discard; }
    return vec4(0.0, 1.0, 0.0, 1.0);
}

@fragment fn vfx_depth(v: Fragment) -> @location(0) vec4<f32> {
    if vfx_coverage(v, vfx_tint(v)) < 0.35 { discard; }
    let n = u32(round(clamp(v.clip.z, 0.0, 1.0) * 16777215.0));
    return vec4(vec3<f32>(vec3<u32>(n >> 16u, (n >> 8u) & 255u, n & 255u)) / 255.0, 1.0);
}

@fragment fn vfx_normals(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if vfx_coverage(v, vfx_tint(v)) < 0.35 { discard; }
    return vec4(normalize(select(-v.normal, v.normal, front)) * 0.5 + 0.5, 1.0);
}
