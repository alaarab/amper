const AMPER_TERRAIN_LAYOUT = true;

@group(1) @binding(6) var tiles: texture_2d<f32>;
@group(1) @binding(7) var splat_a: texture_2d<f32>;

fn terrain_weights(tex: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let edge = 0.5 / vec2<f32>(textureDimensions(tex));
    return textureSampleLevel(tex, surface_sampler, clamp(uv, edge, 1.0-edge), 0.0);
}

fn terrain_tile(i: u32, p: vec2<f32>) -> vec4<f32> {
    let cell = vec2<f32>(vec2(i % 4u, i / 4u));
    let pixel = cell * (TILE + 2.0) + 1.0 + fract(p) * TILE;
    return textureSampleLevel(tiles, surface_sampler, pixel / vec2<f32>(textureDimensions(tiles)), 0.0);
}

@fragment fn terrain_fragment(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let uv = v.world.xz / FIELD;
    WEIGHT_SETUP
    PERIOD_SETUP
    let n = normalize(v.normal);
    let axis = pow(abs(n), vec3(4.0));
    let projection = mix(vec3(0.0, 1.0, 0.0), axis / dot(axis, vec3(1.0)),
                         1.0 - smoothstep(0.55, 0.85, abs(n.y)));
    var samples: array<vec4<f32>, SAMPLE_COUNT>;
    DETAIL_ARRAYvar peak = 0.0;
    for (var i = 0u; i < COUNT; i++) {
        let weight = weights[i/4u][i%4u];
        if weight > 0.0 {
            LAYER_SETUPvar tile = terrain_tile(i, p.xz);
            // Projection may change color detail, never the height used to select a layer.
            let height = tile.a;
            if TRIPLANAR && abs(n.y) < 0.85 {
                tile = tile * projection.y + terrain_tile(i, p.zy) * projection.x
                     + terrain_tile(i, p.xy) * projection.z;
            }
            DETAIL_SAMPLElet score = weight * (0.5 + height);
            samples[i] = vec4(tile.rgb, score);
            peak = max(peak, score);
        }
    }
    DETAIL_SUMvar sum = vec4(0.0);
    for (var i = 0u; i < COUNT; i++) {
        let amount = max(samples[i].a - peak * 0.65, 0.0);
        DETAIL_ADDsum += vec4(samples[i].rgb, 1.0) * amount;
    }
    var color = sum.rgb / max(sum.a, 0.000001);
    if peak == 0.0 { color = terrain_tile(0u, BASE_UV).rgb; }
    DETAIL_APPLYif PBR_TERRAIN {
        let t = amper_solid_terms(SURFACE_VERTEX, front, vec4(color, 1.0));
        return vec4(linear_to_display(t.direct_diffuse + t.direct_specular + t.ambient + t.emission), 1.0);
    }
    let stamp = project_decals(v, DecalPaint(color, n, 1.0, vec3(0.0), 1.0, 0.0), false);
    let sun = smoothstep(0.12, 0.32, dot(n, frame.sun_direction.xyz));
    if !GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi_sample(v.world,n),1.);}
    let ambient = sample_sh(n) + point_illumination(v.world, n) + baked_diffuse(v);
    // On D3D12 the indirect light view shares this call: see gi_resolve.wgsl.
    let gi = gi_sample(v.world,n);
    if GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi,1.);}
    let light = ambient + gi + frame.sun_color.rgb * sun * shadow_visibility(v.world);
    return vec4(linear_to_display(stamp.color * light + stamp.glow), 1.0);
}
