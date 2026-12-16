@vertex fn marker_vertex(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    out.outline_normal = vec3(v.root_x.w, v.root_y.w, v.root_z.w);
    return out;
}

@fragment fn marker(v: Fragment) -> @location(0) vec4<f32> {
    let depth = load_scene_depth(vec2<i32>(v.clip.xy));
    let world = reconstruct_world(v.clip.xy, depth);
    let distance = length(world.xz - v.outline_normal.xz);
    let ring = 1.0 - smoothstep(0.04, 0.08, abs(distance - globals.controls.z));
    if depth >= 1.0 {
        discard;
    }
    return vec4(globals.tint.rgb * ring, ring);
}
