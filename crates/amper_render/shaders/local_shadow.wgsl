@group(2) @binding(3) var local_depth: texture_depth_2d;

fn local_visibility(i: u32, to_light: vec3<f32>) -> f32 {
    let slots = u32(frame.point_color[i].w);
    if slots == 0u { return 1.0; }
    let radius = frame.point_geometry[i].w;
    if dot(to_light,to_light) >= radius * radius { return 1.0; }
    let cone = frame.cones[i];
    if any(cone.xyz != vec3(0.0)) && -dot(to_light,cone.xyz) <= cone.w * length(to_light) { return 1.0; }
    var face = 0u;
    if slots > 15u {
        let a = abs(to_light);
        let axis = select(select(2u, 1u, a.y >= a.z), 0u, a.x >= max(a.y,a.z));
        face = axis * 2u + u32(to_light[axis] > 0.0);
    }
    let tile = ((slots >> (face * 4u)) & 15u) - 1u;
    let p = frame.local_clip[tile] * vec4(frame.point_geometry[i].xyz - to_light, 1.0);
    if p.w <= 0.0 || p.z <= 0.0 || p.z >= p.w { return 1.0; }
    let size = vec2<f32>(textureDimensions(local_depth));
    let side = size.x * 0.25;
    let origin = vec2<f32>(f32(tile % 4u), f32(tile / 4u)) * side;
    let uv = (vec2(0.5) + vec2(0.5,-0.5) * p.xy / p.w) * side;
    let depth = p.z / p.w - 0.00005;
    var sum = 0.0;
    for (var j = 0u; j < 4u; j++) {
        let offset = vec2(f32(j & 1u), f32(j >> 1u)) - vec2(0.5);
        let tap = clamp(uv + offset, vec2(0.5), vec2(side - 0.5));
        sum += textureSampleCompareLevel(local_depth, shadow_sampler, (origin + tap) / size, depth);
    }
    return sum * 0.25;
}
