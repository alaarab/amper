@group(0) @binding(0) var normals: texture_2d<f32>;
@group(0) @binding(2) var ao_input: texture_2d<f32>;

@fragment fn estimate_depth(v: Screen) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth));
    let pixel = depth_pixel(v.uv, dims);
    let z = depth_at(pixel);
    let center = pixel_world(pixel, dims, z);
    var normal: vec3<f32>;
    if effects.ao_flags.x == 1u {
        // Derivatives execute across the whole quad, including background texels.
        normal = cross(dpdy(center), dpdx(center));
    } else {
        let dx = depth_tangent(pixel, vec2(1, 0), dims, z, center);
        let dy = depth_tangent(pixel, vec2(0, 1), dims, z, center);
        normal = cross(dy, dx);
    }
    return estimate(v, dims, z, center, normal);
}

@fragment fn estimate_normals(v: Screen) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth));
    let pixel = depth_pixel(v.uv, dims);
    let z = depth_at(pixel);
    let normal = textureLoad(normals, pixel, 0);
    if normal.a == 0.0 { return vec4(1.0); }
    return estimate(v, dims, z, pixel_world(pixel, dims, z), normal.xyz * 2.0 - 1.0);
}

// URP 17.3 ShaderLibrary/SSAO.hlsl SSAO(): Morgan 2011 obscurance with URP's sample picker (interleaved gradient),
// radius test, kBeta 0.004, RADIUS normalisation, (1 - depth / falloff)^2 and the 0.6 contrast power.
const AO_RANDOM = array<f32, 40>(
    0.00000000, 0.33984375, 0.75390625, 0.56640625, 0.98437500, 0.07421875, 0.23828125, 0.64062500, 0.35937500, 0.50781250,
    0.38281250, 0.98437500, 0.17578125, 0.53906250, 0.28515625, 0.23137260, 0.45882360, 0.54117650, 0.12941180, 0.64313730,
    0.92968750, 0.76171875, 0.13333330, 0.01562500, 0.00000000, 0.10546875, 0.64062500, 0.74609375, 0.67968750, 0.35156250,
    0.49218750, 0.12500000, 0.26562500, 0.62500000, 0.44531250, 0.17647060, 0.44705890, 0.93333340, 0.87058830, 0.56862750);

fn view_depth(world: vec3<f32>) -> f32 {
    return (effects.view_projection * vec4(world, 1.0)).w;
}

// Test a short sunward ray against visible surfaces only. Reconstructing
// the gap in metres keeps the thickness test valid for orthographic views.
fn contact_shadow(center: vec3<f32>, n: vec3<f32>, dims: vec2<i32>) -> f32 {
    let ray = effects.contact;
    if ray.w <= 0.0 || dot(n, ray.xyz) <= 0.0 { return 0.0; }
    let fade = effects.contact_fade;
    let delta = center - effects.eye.xyz;
    let strength = fade.x * (1.0 - saturate(dot(delta, delta) * fade.y + fade.z));
    if strength <= 0.0 { return 0.0; }
    let step_length = ray.w / 6.0;
    let origin = center + n * (0.2 * step_length);
    for (var i = 1; i <= 6; i++) {
        let point = origin + ray.xyz * (step_length * f32(i));
        let clip = effects.view_projection * vec4(point, 1.0);
        if clip.w <= 0.0 || clip.z <= 0.0 || clip.z >= clip.w || any(abs(clip.xy) >= vec2(clip.w)) { break; }
        let uv = (clip.xy / clip.w) * vec2(0.5, -0.5) + 0.5;
        let pixel = depth_pixel(uv, dims);
        let z = depth_at(pixel);
        if z >= clip.z / clip.w { continue; }
        let surface = pixel_world(pixel, dims, z);
        if dot(surface - center, n) > 0.1 * step_length && distance(surface, point) < 2.0 * step_length {
            if fade.w > 0.0 {
                let gap = distance(surface, point) / step_length;
                return strength * 0.38 * (1. - smoothstep(1., 2., gap)) * (1. - f32(i) / 7.);
            }
            return strength * 0.55 * (1.0 - f32(i) / 7.0);
        }
    }
    return 0.0;
}

// Fixed world-space spokes avoid frame jitter and screen-space noise.
fn base_occlusion(center: vec3<f32>, n: vec3<f32>, dims: vec2<i32>) -> f32 {
    let ao = effects.ao_settings;
    if ao.y <= 0.0 { return 0.0; }
    let axis = select(vec3(0., 1., 0.), vec3(1., 0., 0.), abs(n.y) > 0.9);
    let tangent = normalize(cross(n, axis));
    let bitangent = cross(n, tangent);
    let spokes = array<vec2<f32>, 8>(
        vec2(0.32,0.), vec2(-0.32,0.), vec2(0.,0.32), vec2(0.,-0.32),
        vec2(0.41,0.41), vec2(-0.41,0.41), vec2(0.41,-0.41), vec2(-0.41,-0.41));
    var blocked = 0.0;
    for (var i = 0u; i < min(8u, u32(ao.w)); i++) {
        let point = center + ao.x * (tangent * spokes[i].x + bitangent * spokes[i].y);
        let clip = effects.view_projection * vec4(point, 1.);
        if clip.w <= 0. || any(abs(clip.xy) >= vec2(clip.w)) { continue; }
        let q = depth_pixel(clip.xy / clip.w * vec2(0.5,-0.5) + 0.5, dims);
        let z = depth_at(q);
        if z >= 1.0 { continue; }
        let delta = (pixel_world(q, dims, z) - center) / ao.x;
        let d = length(delta);
        blocked += max(dot(n, delta) - 0.035, 0.) / max(d, 0.035)
                   * (1. - smoothstep(0.25, 1., d));
    }
    return blocked * ao.y / ao.w;
}

fn estimate(v: Screen, dims: vec2<i32>, z: f32, center: vec3<f32>, normal: vec3<f32>) -> vec4<f32> {
    let normal_sq = dot(normal, normal);
    if z >= 1.0 || !(normal_sq > 1e-16 && normal_sq < 1e30) { return vec4(1.0); }
    let n = normal * inverseSqrt(normal_sq);
    let contact = contact_shadow(center, n, dims);
    let cap = effects.contact_fade.w;
    if cap > 0.0 {
        let edge = min(v.uv, vec2(1.) - v.uv);
        let border = smoothstep(0., 0.045, min(edge.x, edge.y));
        let far = effects.ao_settings.z;
        let fade = 1. - smoothstep(0.65 * far, far, distance(center, effects.eye.xyz));
        // Preserve the existing sky tint even when every tap is blocked.
        let loss = min(cap, max(contact, base_occlusion(center, n, dims)));
        return vec4(vec3(1. - loss * border * fade), 1.);
    }
    if effects.ao_settings.w == 0.0 { return vec4(vec3(1.0 - contact), 1.0); }
    let radius = effects.ao_settings.x;
    let falloff_distance = effects.ao_settings.z;
    let depth_o = view_depth(center);
    if depth_o > falloff_distance { return vec4(vec3(1.0 - contact), 1.0); }
    let count = min(u32(effects.ao_settings.w), 20u);
    let rcp_count = 1.0 / f32(count);
    // The noise takes uv * half-resolution size, the texel centre.
    let position_ss = v.position.xy;
    var ao = 0.0;
    for (var s = 0u; s < count; s += 1u) {
        let pixel_ss = position_ss + f32(s) * vec2(2.083, 4.867);
        let noise = fract(52.9829189 * fract(dot(pixel_ss, vec2(0.06711056, 0.00583715))));
        let u = fract(AO_RANDOM[s] + noise) * 2.0 - 1.0;
        let theta = (AO_RANDOM[20u + s] + noise) * 6.2831853;
        let u2 = sqrt(max(0.0, 1.0 - u * u));
        var offset = vec3(u2 * cos(theta), u2 * sin(theta), u) * sqrt((f32(s) + 1.0) * rcp_count);
        if dot(offset, n) < 0.0 { offset = -offset; }
        let point = center + offset * radius;
        let clip = effects.view_projection * vec4(point, 1.0);
        let z_dist = clip.w;
        let uv = saturate((clip.xy / clip.w) * vec2(0.5, -0.5) + 0.5);
        let pixel = depth_pixel(uv, dims);
        let other_depth = depth_at(pixel);
        let other = pixel_world(pixel, dims, other_depth);
        let inside = select(0.0, 1.0, abs(z_dist - view_depth(other)) < radius && other_depth < 1.0);
        let delta = other - center;
        let a1 = max(dot(delta, n) - 0.004 * depth_o, 0.0);
        let a2 = dot(delta, delta) + 0.0001;
        ao += a1 / a2 * inside;
    }
    ao *= radius;
    var falloff = 1.0 - depth_o / falloff_distance;
    falloff *= falloff;
    ao = pow(saturate(ao * effects.ao_settings.y * falloff * rcp_count), 0.6);
    return vec4(vec3(1.0 - max(ao, contact)), 1.0);
}

@fragment fn composite(v: Screen) -> @location(0) vec4<f32> {
    let result = bilateral(v, false);
    return vec4(vec3(result.r), 1.0);
}

// Average the estimate over its noise pattern, at the estimate's own resolution. A sample
// counts by how near it lies to the plane of the surface, so a crease keeps its full depth
// and nothing leaks round a silhouette.
fn smooth_light(v: Screen, gtao: bool) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(ao_input));
    let depth_dims = vec2<i32>(textureDimensions(depth));
    let coord = vec2<i32>(v.position.xy);
    var sum = decode_light(coord, gtao);
    let pixel = depth_pixel(v.uv, depth_dims);
    let z = depth_at(pixel);
    if z >= 1.0 { return sum; }
    let center = pixel_world(pixel, depth_dims, z);
    let normal = cross(depth_tangent(pixel, vec2(0, 1), depth_dims, z, center),
        depth_tangent(pixel, vec2(1, 0), depth_dims, z, center));
    let normal_sq = dot(normal, normal);
    if !(normal_sq > 1e-16 && normal_sq < 1e30) { return sum; }
    let n = normal * inverseSqrt(normal_sq);
    let radius = effects.ao_settings.x;
    var norm = 1.0;
    for (var y = -2; y <= 2; y += 1) {
        for (var x = -2; x <= 2; x += 1) {
            let tap = coord + vec2(x, y);
            // Every other neighbour, like the dark squares of a chessboard, spans the pattern.
            if (x == 0 && y == 0) || ((x + y) & 1) != 0 { continue; }
            if any(tap < vec2(0)) || any(tap >= dims) { continue; }
            let tap_pixel = depth_pixel((vec2<f32>(tap) + 0.5) / vec2<f32>(dims), depth_dims);
            let tap_z = depth_at(tap_pixel);
            if tap_z >= 1.0 { continue; }
            let delta = pixel_world(tap_pixel, depth_dims, tap_z) - center;
            let near = 1.0 - smoothstep(0.5 * radius, radius, length(delta));
            let flat_part = 1.0 - smoothstep(0.02 * radius, 0.12 * radius, abs(dot(delta, n)));
            // The outer ring counts half, which makes the kernel a tent one sample wide.
            let ring = select(1.0, 0.5, abs(x) == 2) * select(1.0, 0.5, abs(y) == 2);
            let w = near * flat_part * ring;
            sum += decode_light(tap, gtao) * w;
            norm += w;
        }
    }
    return sum / norm;
}

// Negative alpha marks contact-limited history. The picture wants its plain visibility.
fn decode_light(coord: vec2<i32>, gtao: bool) -> vec4<f32> {
    var light = textureLoad(ao_input, coord, 0);
    if gtao && light.a < 0.0 { light.a = -1.0 - light.a; }
    return light;
}

@fragment fn smooth_estimate(v: Screen) -> @location(0) vec4<f32> {
    return smooth_light(v, false);
}

fn bilateral(v: Screen, gtao: bool) -> vec4<f32> {
    return upsample_light(v, gtao, gtao);
}

// `wide` covers the noise of a raw estimate. A smoothed one needs its four neighbours only.
fn upsample_light(v: Screen, gtao: bool, wide: bool) -> vec4<f32> {
    let neutral = select(vec4(1.0), vec4(0.0, 0.0, 0.0, 1.0), gtao);
    let dims = vec2<i32>(textureDimensions(ao_input));
    let depth_dims = vec2<i32>(textureDimensions(depth));
    let p = v.uv * vec2<f32>(dims) - 0.5;
    let base = vec2<i32>(floor(p));
    let blend = fract(p);
    let pixel = depth_pixel(v.uv, depth_dims);
    let z = depth_at(pixel);
    if z >= 1.0 { return neutral; }
    let center = pixel_world(pixel, depth_dims, z);
    var sum = vec4(0.0);
    var norm = 0.0;
    let start = select(vec2(0), vec2<i32>(round(blend)) - 1, wide);
    let end = start + select(1, 2, wide);
    for (var y = start.y; y <= end.y; y += 1) {
        for (var x = start.x; x <= end.x; x += 1) {
            let offset = vec2(x, y);
            let coord = clamp(base + offset, vec2(0), dims - 1);
            let uv = (vec2<f32>(coord) + 0.5) / vec2<f32>(dims);
            let neighbor_pixel = depth_pixel(uv, depth_dims);
            let neighbor_z = depth_at(neighbor_pixel);
            if neighbor_z >= 1.0 { continue; }
            let neighbor = pixel_world(neighbor_pixel, depth_dims, neighbor_z);
            let d = distance(neighbor, center);
            let radius = effects.ao_settings.x;
            let w = (1.0 - smoothstep(radius * 0.2, radius, d));
            let gaussian = exp(-0.85 * dot(vec2<f32>(offset) - blend, vec2<f32>(offset) - blend));
            var light = textureLoad(ao_input, coord, 0);
            if gtao && light.a < 0.0 { light.a = -1.0 - light.a; }
            sum += light * w * gaussian;
            norm += w * gaussian;
        }
    }
    return select(neutral, sum / max(norm, 0.001), norm > 0.001);
}
