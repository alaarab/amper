@fragment fn actor(v: Fragment) -> @location(0) vec4<f32> {
    let color = tinted(v);
    return vec4(color.rgb * (0.5 + 0.5 * abs(v.normal.y)), color.a);
}

@vertex fn outline_vertex(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    out.clip.x += globals.controls.x * out.outline_normal.x * out.clip.w;
    return out;
}

@fragment fn outline(v: Fragment) -> @location(0) vec4<f32> {
    return vec4(tinted(v).rgb * 0.25, 1.0);
}

@fragment fn occluded(v: Fragment) -> @location(0) vec4<f32> {
    return vec4(v.payload_a.rgb * globals.tint.rgb, 0.5);
}

@fragment fn depth_only(v: Fragment) {
    if tinted(v).a < surface.params.x {
        discard;
    }
}
