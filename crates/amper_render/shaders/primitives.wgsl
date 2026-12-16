// The default materials for models built with `amper_render::primitives`. The engine supplies
// `Fragment`, the frame uniform and the vertex stage. The instance carries a `Look`:
// payload_a.rgb is the colour (`Look::team`, linear light), and payload_b is the flash, rim,
// dissolve and pulse amounts in that order.

const FLASH = vec3<f32>(FLASH_R, FLASH_G, FLASH_B);
const RIM = vec3<f32>(RIM_R, RIM_G, RIM_B);
const DISSOLVE_EDGE = vec3<f32>(EDGE_R, EDGE_G, EDGE_B);

fn primitive_hash(p: vec3<f32>) -> f32 {
    var q = fract(p * vec3(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

// Smooth noise in [0, 1) over world space, a cell every 12 cm.
fn primitive_noise(world: vec3<f32>) -> f32 {
    let p = world * 8.0;
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let x00 = mix(primitive_hash(i), primitive_hash(i + vec3(1.0, 0.0, 0.0)), u.x);
    let x10 = mix(primitive_hash(i + vec3(0.0, 1.0, 0.0)), primitive_hash(i + vec3(1.0, 1.0, 0.0)), u.x);
    let x01 = mix(primitive_hash(i + vec3(0.0, 0.0, 1.0)), primitive_hash(i + vec3(1.0, 0.0, 1.0)), u.x);
    let x11 = mix(primitive_hash(i + vec3(0.0, 1.0, 1.0)), primitive_hash(i + vec3(1.0, 1.0, 1.0)), u.x);
    return mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z) * 0.999;
}

// `Look::dissolve`: how far the noise at `world` is from being eaten away. Negative is gone.
// At 0 nothing is, at 1 everything is.
fn primitive_dissolve(v: Fragment) -> f32 {
    return primitive_noise(v.world) - v.payload_b.z;
}

// What every pass of these materials leaves undrawn, so the depth passes agree with the colour.
fn primitive_clip(v: Fragment) {
    if v.payload_b.z > 0.0 && primitive_dissolve(v) < 0.0 {
        discard;
    }
}

// The look's glow on a surface that has already been shaded: the edge the dissolve is eating
// along, the pulse (the surface's own colour, breathing once a second) and last the flash.
fn primitive_look(v: Fragment, shaded: vec3<f32>) -> vec3<f32> {
    var color = shaded;
    if v.payload_b.z > 0.0 {
        color += DISSOLVE_EDGE * (1.0 - smoothstep(0.0, 0.08, primitive_dissolve(v)));
    }
    color += v.payload_a.rgb * v.payload_b.w * (0.5 - 0.5 * cos(frame_angle(6.2831853)));
    return mix(color, FLASH, v.payload_b.x);
}

// The frame's lighting on a matte surface: ambient, the sun, the extra directional lights and
// the point lights, then `Look::rim` as light on the edges that turn away from the eye. The
// flash is mixed in after lighting, so it reads on a shaded side too.
@fragment fn primitive_lit(v: Fragment) -> @location(0) vec4<f32> {
    primitive_clip(v);
    let n = normalize(v.normal);
    var light = sample_sh(n) + frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0);
    for (var i = 0u; i < 4u; i += 1u) {
        light += frame.extra_color[i].rgb * max(dot(n, frame.extra_direction[i].xyz), 0.0);
    }
    if !GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi_sample(v.world,n),1.);}
    let local = point_illumination(v.world, n) + baked_diffuse(v);
    // On D3D12 the indirect light view shares this call: see gi_resolve.wgsl.
    let gi = gi_sample(v.world,n);
    if GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi,1.);}
    light += local + gi;
    // Both faces are drawn, so the edge is where the normal lies across the line of sight.
    let toward_eye = normalize(frame.eye.xyz - v.world);
    let edge = pow(1.0 - abs(dot(n, toward_eye)), 3.0);
    let shaded = v.payload_a.rgb * light + RIM * (edge * v.payload_b.y);
    return vec4(primitive_look(v, shaded), 1.0);
}

// The instance colour as it is, for ground marks and other flat shapes. It dissolves, pulses
// and flashes; a flat mark has no edge for a rim.
@fragment fn primitive_unlit(v: Fragment) -> @location(0) vec4<f32> {
    primitive_clip(v);
    return vec4(primitive_look(v, v.payload_a.rgb), 1.0);
}

// The engine's depth passes for an opaque pass, leaving out what the dissolve has eaten.
@fragment fn primitive_depth_color(v: Fragment) -> @location(0) vec4<f32> {
    primitive_clip(v);
    return amper_depth_color(v);
}

@fragment fn primitive_depth_normals(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    primitive_clip(v);
    return amper_normal_color(v, front);
}
