// Drawn characters: one step from light to a painted shadow, a face shadow from a map, a thin rim
// and one band on hair. See the stylised characters chapter of the book.

const TOON_FACE = 1.0;
const TOON_UNLIT = 2.0;

// An axis of the head in the world, from the joint that carries it.
fn toon_axis(v: Vertex, root: mat4x4<f32>, axis: vec4<f32>) -> vec3<f32> {
    var model = root;
    if axis.w >= 0.0 && v.palette_base != 0xffffffffu {
        model = root * joint(v.palette_base + u32(axis.w));
    }
    return (model * vec4(axis.xyz, 0.0)).xyz;
}

@fragment fn stylised_forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let albedo = pbr_base(v);
    if albedo.a < surface.params.x { discard; }
    return toon_paint(v, front, albedo);
}

// The same for a material that is never cut out: see `amper_opaque_forward`.
@fragment fn stylised_solid(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return toon_paint(v, front, pbr_base(v));
}

fn toon_step(value: f32, edge: f32, half_width: f32) -> f32 {
    return smoothstep(edge - half_width, edge + half_width, value);
}

// How far the face map lets the light in. A texel holds how far round the head the sun can go
// before the texel falls into shadow. The map is painted for a sun on the side of `face_right`
// and mirrored for the other side.
fn toon_face(v: Fragment, sun: vec3<f32>) -> f32 {
    let ahead = dot(sun, normalize(v.face_forward));
    let aside = dot(sun, normalize(v.face_right));
    var uv = material_uv(v, 8u);
    if aside < 0.0 { uv.x = 1.0 - uv.x; }
    let mask = textureSample(occlusion_map, ao_sampler, uv).r;
    // A sun straight above has no side: it counts as one from beside the head.
    let turn = 0.5 - 0.5 * ahead / max(length(vec2(ahead, aside)), 0.25);
    return toon_step(mask, turn, surface.toon.y);
}

fn toon_paint(v: Fragment, front: bool, albedo: vec4<f32>) -> vec4<f32> {
    let side = select(-1.0, 1.0, front);
    let smooth_n = normalize(v.normal) * side;
    let view = normalize(frame.eye.xyz - v.world);
    let sun = frame.sun_direction.xyz;
    let face = surface.toon.w == TOON_FACE;
    // Pixels from the silhouette: the square of the cosine falls to zero in a straight line.
    let facing = dot(smooth_n, view);
    // Signed, so that a normal that already turns away counts as outside.
    let edge = facing * abs(facing);
    let slope = max(fwidth(edge), 1e-6);
    let pixels = edge / slope;
    let glow = surface.glow_ao.rgb * textureSample(glow_map, glow_sampler, material_uv(v, 16u)).rgb;
    let local = textureSample(normal_map, normal_sampler, material_uv(v, 2u)).xyz * 2.0 - 1.0;
    let occlusion = textureSample(occlusion_map, ao_sampler, material_uv(v, 8u)).r;
    let mask = toon_face(v, sun);
    var radiance = albedo.rgb;
    if surface.toon.w != TOON_UNLIT {
        var n = smooth_n;
        if surface.mode.z > 0.0 { n = tangent_normal(v, n, local, surface.params.y); }
        // What a map darkens falls into shadow first.
        let bias = select((occlusion - 1.0) * surface.glow_ao.w, 0.0, face);
        // Casters nearer than this do not count, so a fringe or a nose draws no ragged shadow.
        let sun_seen = shadow_visibility(v.world + sun * surface.toon.z);
        let open = smoothstep(0.25, 0.75, sun_seen);
        let lit = min(select(toon_step(dot(n, sun) + bias, surface.toon.x, surface.toon.y), mask, face), open);
        // One flat light for the whole figure. The step alone tells light from shadow.
        let up = vec3(0.0, 1.0, 0.0);
        let sky = 0.5 * (sample_sh(up) + sample_sh(-up)) + baked_diffuse(v) + gi_sample(v.world, up);
        let light = sky + frame.sun_color.rgb / 3.14159265;
        var others = vec3(0.0);
        let width = select(surface.toon.y, 0.5, face);
        for (var i = 0u; i < 4u; i++) {
            others += frame.extra_color[i].rgb * toon_step(dot(n, frame.extra_direction[i].xyz) + bias, surface.toon.x, width);
        }
        for (var i = 0u; i < frame.point_meta.x; i++) {
            let lamp = frame.point_geometry[i];
            let delta = lamp.xyz - v.world;
            let d2 = dot(delta, delta);
            if d2 >= lamp.w * lamp.w { continue; }
            let range = 1.0 - d2 / (lamp.w * lamp.w);
            let l = delta * inverseSqrt(max(d2, 1e-6));
            others += frame.point_color[i].rgb * (toon_step(dot(n, l) + bias, surface.toon.x, width)
                * spot_cone_weight(frame.cones[i], delta, frame.cone_widths[i / 4u][i % 4u])
                * local_visibility(i, delta) * range * range / (1.0 + d2));
        }
        others /= 3.14159265;
        radiance *= light * mix(surface.toon_shadow.rgb, vec3(1.0), lit) + others;
        if surface.toon_band.w > 0.0 {
            // The band follows the camera and the strands, not the sun, so it never breaks up.
            let along = material_axis(smooth_n, v.tangent.xyz);
            let across = cross(smooth_n, along) * v.tangent.w;
            let strand = normalize(along * surface.grain.y + across * surface.grain.z);
            let away = abs(dot(strand, normalize(view + up)) - surface.face_right.w);
            let band = 1.0 - smoothstep(0.6 * surface.toon_band.w, surface.toon_band.w, away);
            radiance += surface.toon_band.rgb * (light + others) * (band * mix(0.25, 1.0, lit));
        }
        if surface.toon_rim.w > 0.0 {
            let rim = 1.0 - smoothstep(surface.toon_rim.w - 0.5, surface.toon_rim.w + 0.5, pixels);
            let toward = smoothstep(-0.1, 0.3, dot(smooth_n, sun)) * open;
            // Near its edge a round form is two over the slope in radius. On a form as thin as a
            // lock of hair the line would cover half of it and break into dots.
            let room = smoothstep(4.0 * surface.toon_rim.w, 10.0 * surface.toon_rim.w, 2.0 / slope);
            radiance += surface.toon_rim.rgb * light * (rim * toward * room);
        }
    }
    radiance += glow;
    return vec4(linear_to_display(radiance), select(albedo.a, 1.0, SSR_RECEIVER));
}
