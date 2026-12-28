
// A drawn line where one form lies over another. A pixel is inked if something close by in the
// picture stands above the plane of its own surface, by more than the gap and less than forty gaps,
// or where two forms meet in a sharp crease.
// The line lies on the form behind, so the outline of the figure gets none.
@vertex fn toon_ink_vertex(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    // Without a line nothing is left to rasterize.
    if surface.toon_ink.w <= 0.0 { out.clip = vec4(2.0, 2.0, 2.0, 1.0); }
    return out;
}

fn toon_ink_above(pixel: vec2<f32>, at: vec3<f32>, plane: vec3<f32>) -> f32 {
    let size = frame.size_time.xy;
    let p = clamp(pixel, vec2(0.0), size - 1.0);
    let uv = (floor(p) + 0.5) / size;
    let depth = load_scene_depth(vec2<i32>(p));
    let world = frame.inverse_view_projection * vec4(uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), depth, 1.0);
    let to = world.xyz / world.w - at;
    // The background beyond the edge of a form is not in front of it.
    if dot(to, frame.eye.xyz - at) <= 0.0 { return 0.0; }
    let rise = dot(to, plane);
    let slope = rise / max(length(to - plane * rise), 1e-5);
    let gap = max(surface.toon_shadow.w, 1e-4);
    return max(smoothstep(gap, 1.5 * gap, rise), smoothstep(0.7, 1.1, slope)) * (1.0 - smoothstep(30.0 * gap, 40.0 * gap, rise));
}

@fragment fn toon_ink(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let facet = cross(dpdx(v.world), dpdy(v.world));
    // A masked card cannot receive ink where its colour and depth were discarded.
    if surface.params.x >= 0.0 && pbr_base(v).a < surface.params.x { discard; }
    // Derivatives can turn over right at the edge of a form. The normal of the mesh does not.
    let outward = v.normal * select(-1.0, 1.0, front);
    let plane = facet * inverseSqrt(max(dot(facet, facet), 1e-20)) * select(-1.0, 1.0, dot(facet, outward) > 0.0);
    // Whole pixels, so that both sides of a form get the same line. The reach is a little over
    // its nominal value: a half must not round either way.
    var hits = 0.0;
    // Four samples on the diagonals for Medium and Mobile, eight for High.
    let count = select(8u, 4u, MEDIUM);
    let reach = surface.toon_ink.w * select(1.01, 1.43, MEDIUM);
    for (var i = 0u; i < count; i++) {
        let angle = (f32(i) + select(0.0, 0.5, MEDIUM)) * 6.2831853 / f32(count);
        hits += toon_ink_above(v.clip.xy + round(vec2(cos(angle), sin(angle)) * reach), v.world, plane);
    }
    let ink = min(1.0, 0.5 * hits);
    if ink < 0.02 { discard; }
    let radiance = surface.toon_ink.rgb;
    return vec4(linear_to_display(radiance), ink);
}
