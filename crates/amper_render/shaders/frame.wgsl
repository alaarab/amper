
struct Frame {
    view_projection: mat4x4<f32>,
    inverse_view_projection: mat4x4<f32>,
    view: mat4x4<f32>,
    eye: vec4<f32>,
    size_time: vec4<f32>,
    sun_direction: vec4<f32>,
    sun_color: vec4<f32>,
    extra_direction: array<vec4<f32>, 4>,
    extra_color: array<vec4<f32>, 4>,
    sh: array<vec4<f32>, 9>,
    shadow_clip: array<mat4x4<f32>, 4>,
    shadow_spheres: array<vec4<f32>, 4>,
    shadow_filter: vec4<f32>, // squared blend start, round edges
    penumbra_scale: vec4<f32>,
    shadow_settings: vec4<f32>, // strength, fade scale, fade bias, cascade count
    caster_bias: vec4<f32>, // depth, normal, shadow atlas inverse width, soft
    point_meta: vec4<u32>, // active point light count, debug view, clock whole seconds, clock fraction in 2^-24 s
    point_geometry: array<vec4<f32>, 32>, // position and radius
    point_color: array<vec4<f32>, 32>, // RGB times intensity
    cones: array<vec4<f32>, 32>, // outward axis and outer cosine, zero axis for points
    shadow_offsets: array<vec4<f32>, 2>,
    decal_count: vec4<u32>,
    local_clip: array<mat4x4<f32>, 12>,
    cone_widths: array<vec4<f32>, 8>,
    local_bounds: array<vec4<f32>, 2>, // world min/max, min.w enables rejection
    gi: array<vec4<f32>,768>,
}

fn cone_weight(cone: vec4<f32>, to_light: vec3<f32>) -> f32 {
    return spot_cone_weight(cone, to_light, (1.0 - cone.w) * 0.1);
}

fn spot_cone_weight(cone: vec4<f32>, to_light: vec3<f32>, width: f32) -> f32 {
    if all(cone.xyz == vec3(0.0)) { return 1.0; }
    let cosine = -dot(cone.xyz, to_light) * inverseSqrt(max(dot(to_light, to_light), 1e-8));
    return smoothstep(cone.w, cone.w + max(0.0000001, width), cosine);
}
