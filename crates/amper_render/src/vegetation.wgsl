// Shared XZ direction, speed and gust amplitude in the first game uniform.
@group(0) @binding(2) var<uniform> vegetation_wind: vec4f;

fn vegetation_world(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    let dir = vegetation_wind.xy/max(length(vegetation_wind.xy),0.001);
    let h = clamp(v.position.y/max(v.payload_b.x,0.001),0.,1.);
    let phase = dot(vec2f(v.root_x.w,v.root_z.w),dir)*0.6 + v.payload_b.y;
    let speed = vegetation_wind.z;
    let gust = 1. + vegetation_wind.w*sin(frame_angle(speed*0.7)-phase);
    var bend = h*h*v.payload_b.z*gust*(0.55+0.45*sin(frame_angle(speed)-phase));
    if !MEDIUM {
        bend += v.payload_b.w*h*h*h*sin(frame_angle(9.*speed)+phase+dot(v.position,vec3f(5.,3.,2.)));
    }
    out.world += vec3f(dir.x,0.,dir.y)*bend;
    out.clip = frame.view_projection*vec4f(out.world,1.);
    return out;
}
@vertex fn vegetation_vertex(v:Vertex) -> Fragment {
    return vegetation_world(v);
}
@vertex fn vegetation_shadow(v:Vertex) -> Fragment {
    var out = vegetation_world(v);
    let scale = 1.-clamp(dot(out.normal,frame.sun_direction.xyz),0.,1.);
    let p = out.world + frame.sun_direction.xyz*frame.caster_bias.x
        + out.normal*(scale*frame.caster_bias.y);
    out.clip = frame.view_projection*vec4f(p,1.);
    out.clip.z = max(out.clip.z,0.);
    return out;
}
