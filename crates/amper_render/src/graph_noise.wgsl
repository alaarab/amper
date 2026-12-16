fn graph_hash(p: vec2<f32>) -> f32 {
    let q = fract(vec3(p.xyx) * 0.1031);
    let r = q + vec3(dot(q, q.yzx + vec3(33.33)));
    return fract((r.x + r.y) * r.z);
}

fn graph_noise(uv: vec2<f32>) -> vec3<f32> {
    let p = uv * 10.0;
    let i = floor(p);
    let f = smoothstep(vec2(0.0), vec2(1.0), fract(p));
    return vec3(mix(mix(graph_hash(i), graph_hash(i + vec2(1.0, 0.0)), f.x),
                    mix(graph_hash(i + vec2(0.0, 1.0)), graph_hash(i + vec2(1.0)), f.x), f.y));
}

// Graph normal maps store tangent X and Y, including two-channel BC5 maps.
// The stock material's texture format has no bearing on these samples.
fn graph_unpack(encoded: vec3<f32>) -> vec3<f32> {
    let xy = encoded.xy * 2.0 - vec2(1.0);
    return vec3(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

fn graph_normal(v: Fragment, front: bool, local: vec3<f32>) -> vec3<f32> {
    let n = normalize(v.normal);
    let t = normalize(v.tangent.xyz - n * dot(v.tangent.xyz, n));
    let b = cross(n, t) * v.tangent.w;
    let mapped = t * local.x + b * local.y + n * local.z;
    let result = select(n, mapped * inverseSqrt(max(dot(mapped, mapped), 1e-10)),
                        dot(mapped, mapped) > 1e-10);
    return select(-result, result, front);
}

fn graph_rotate(uv: vec3<f32>, angle: f32) -> vec3<f32> {
    let c = cos(angle);
    let s = sin(angle);
    let p = uv.xy - vec2(0.5);
    return vec3(vec2(c * p.x - s * p.y, s * p.x + c * p.y) + vec2(0.5), uv.z);
}

fn graph_parameter(v: Fragment, slot: u32, fallback: vec3<f32>) -> vec3<f32> {
    if v.payload_b.w != -2.0 { return fallback; }
    let index = u32(v.payload_a.w) + slot;
    let width = max(textureDimensions(decal_rows, 0).x - 10u, 1u);
    return textureLoad(decal_rows, vec2(10u + index % width, index / width), 0).rgb;
}

fn graph_debug_terms(v: Fragment, front: bool) -> DebugTerms {
    return pbr_terms(v, front, pbr_base(v));
}
