// Half-resolution history stores linear reflected radiance and visibility.
// Previous device depth stays at full precision for reprojection.
@group(0) @binding(4) var history: texture_2d<f32>;
@group(0) @binding(5) var old_depth: texture_2d<f32>;
@group(0) @binding(6) var opaque: texture_2d<f32>;

const CLEAR_AO = vec4(0.0, 0.0, 0.0, 1.0);
const PI_AO = 3.14159265;

// Integral of sin(t) * cos(t - tilt) from the view ray to the horizon.
// The projected normal components include its length in this slice.
fn arc(t: f32, nv: f32, nt: f32) -> f32 {
    let s = sin(t);
    return 0.5 * (nv * s * s + nt * (t - s * cos(t)));
}

fn accumulate(center: vec3<f32>, current: vec4<f32>, radius: f32) -> vec4<f32> {
    if effects.ao_flags.z == 0u { return current; }
    let clip = effects.previous_vp * vec4(center, 1.0);
    if clip.w <= 0.0 || clip.z < 0.0 || clip.z > clip.w || any(abs(clip.xy) >= vec2(clip.w)) { return current; }
    let uv = clip.xy / clip.w * vec2(0.5, -0.5) + 0.5;
    let dims = vec2<i32>(textureDimensions(history));
    let coord = depth_pixel(uv, dims);
    let full = vec2<i32>(textureDimensions(old_depth));
    let pixel = depth_pixel((vec2<f32>(coord) + 0.5) / vec2<f32>(dims), full);
    let raw = textureLoad(old_depth, pixel, 0).rgb;
    let z = unpack_depth(raw);
    if z >= 1.0 { return current; }
    let xy = (vec2<f32>(pixel) + 0.5) / vec2<f32>(full) * vec2(2.0, -2.0) + vec2(-1.0, 1.0);
    let old = effects.previous_inverse * vec4(xy, z, 1.0);
    if distance(old.xyz / old.w, center) > radius * 0.2 { return current; }
    let prior = textureLoad(history, coord, 0);
    // Negative alpha marks a contact-limited pixel. Its caster can move
    // even when the receiver passes the depth test.
    if prior.a < 0.0 { return current; }
    return mix(current, clamp(prior, current - 0.25, current + 0.25), 0.8);
}

fn apply_contact(light: vec4<f32>, contact: f32) -> vec4<f32> {
    let visibility = 1.0 - contact;
    if visibility < light.a { return vec4(light.rgb, -1.0 - visibility); }
    return light;
}

fn horizons(v: Screen, pixel: vec2<i32>, dims: vec2<i32>, z: f32, normal: vec3<f32>) -> vec4<f32> {
    if z >= 1.0 || !(dot(normal, normal) > 1e-16 && dot(normal, normal) < 1e30) { return CLEAR_AO; }
    let center = pixel_world(pixel, dims, z);
    let n = normalize(normal);
    let contact = contact_shadow(center, n, dims);
    let radius = effects.ao_settings.x;
    let view = normalize(pixel_world(pixel, dims, 0.0) - pixel_world(pixel, dims, 0.5));
    // Perspective clip w is axial distance. Orthographic clip w is constant.
    let orthographic = all(transpose(effects.view_projection)[3].xyz == vec3(0.0));
    let axial = select(view_depth(center), dot(effects.eye.xyz - center, view), orthographic);
    let fade = saturate(1.0 - axial / effects.ao_settings.z);
    if fade == 0.0 { return apply_contact(CLEAR_AO, contact); }
    let nv = max(dot(n, view), 0.0001);
    let seed = fract(52.9829189 * fract(dot(v.position.xy, vec2(0.06711056, 0.00583715)))
                     + f32(effects.ao_flags.z % 16u) * 0.618034);
    let steps = clamp(u32(effects.ao_settings.w) / 4u, 2u, 8u);
    var blocked = 0.0;
    var total = 0.0;
    var bounce = vec3(0.0);
    for (var slice = 0u; slice < 2u; slice++) {
        let angle = (f32(slice) + seed) * (PI_AO * 0.5);
        let axis = vec2(cos(angle), sin(angle));
        let uv = (vec2<f32>(pixel) + 0.5 + axis) / vec2<f32>(dims);
        let dx = world_at(uv, z) - center;
        let tangent = dx - view * dot(dx, view);
        let span = max(1.0, radius / max(length(tangent), 1e-6));
        for (var side = -1; side <= 1; side += 2) {
            let nt = dot(n, normalize(tangent)) * f32(side);
            let limit = PI_AO * 0.5 + atan2(nt, nv);
            let full = arc(limit, nv, nt);
            total += full;
            var obscured = 0.0;
            for (var i = 1u; i <= steps; i++) {
                let f = (f32(i) - 0.25) / f32(steps);
                let q = pixel + vec2<i32>(round(axis * f32(side) * max(1.0, span * f * f)));
                if any(q < vec2(0)) || any(q >= dims) { break; }
                let depth_q = depth_at(q);
                if depth_q >= 1.0 { continue; }
                let delta = pixel_world(q, dims, depth_q) - center;
                let d = length(delta);
                if d >= radius || dot(n, delta) <= 0.01 * d { continue; }
                let horizon = min(limit, acos(clamp(dot(view, delta) / d, -1.0, 1.0)));
                let amount = (full - arc(horizon, nv, nt)) * (1.0 - smoothstep(0.5 * radius, radius, d));
                // Only newly covered solid angle contributes incident colour.
                if effects.ao_flags.w != 0u && amount > obscured {
                    bounce += textureLoad(opaque, q, 0).rgb * (amount - obscured);
                }
                obscured = max(amount, obscured);
            }
            blocked += obscured;
        }
    }
    let weight = fade * fade / max(total, 0.001);
    let visibility = 1.0 - saturate(blocked * weight * effects.ao_settings.y);
    let light = accumulate(center, vec4(bounce * (0.35 * weight), visibility), radius);
    return apply_contact(light, contact);
}

@fragment fn gtao_depth(v: Screen) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth));
    let p = depth_pixel(v.uv, dims);
    let z = depth_at(p);
    let center = pixel_world(p, dims, z);
    if effects.ao_flags.x == 1u {
        return horizons(v, p, dims, z, cross(dpdy(center), dpdx(center)));
    }
    let dx = depth_tangent(p, vec2(1, 0), dims, z, center);
    let dy = depth_tangent(p, vec2(0, 1), dims, z, center);
    return horizons(v, p, dims, z, cross(dy, dx));
}

@fragment fn gtao_normals(v: Screen) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth));
    let p = depth_pixel(v.uv, dims);
    let n = textureLoad(normals, p, 0);
    if n.a == 0.0 { return CLEAR_AO; }
    return horizons(v, p, dims, depth_at(p), n.xyz * 2.0 - 1.0);
}

@fragment fn gtao_smooth(v: Screen) -> @location(0) vec4<f32> {
    return smooth_light(v, true);
}

@fragment fn gtao_composite(v: Screen) -> @location(0) vec4<f32> {
    return lit_receiver(v, bilateral(v, true));
}

@fragment fn gtao_composite_smooth(v: Screen) -> @location(0) vec4<f32> {
    return lit_receiver(v, upsample_light(v, true, false));
}

fn lit_receiver(v: Screen, light: vec4<f32>) -> vec4<f32> {
    if effects.ao_flags.w == 0u { return light; }
    // No albedo G-buffer. Use the full-resolution opaque receiver colour
    // as a reflectance proxy after filtering the incident light.
    let p = depth_pixel(v.uv, vec2<i32>(textureDimensions(opaque)));
    return vec4(light.rgb * saturate(textureLoad(opaque, p, 0).rgb), light.a);
}
