@group(0) @binding(4) var decal_rows: texture_2d<f32>;
@group(1) @binding(31) var decal_maps: texture_2d_array<f32>;
@group(1) @binding(32) var decal_sampler: sampler;

struct DecalPaint {
    color: vec3<f32>,
    normal: vec3<f32>,
    rough: f32,
    glow: vec3<f32>,
    ao: f32,
    metal: f32,
}

fn decal_field(row: i32, column: i32) -> vec4<f32> {
    return textureLoad(decal_rows, vec2(column, row), 0);
}

fn decal_sample(layer: f32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    if layer < 1.0 || u32(layer) > textureNumLayers(decal_maps) { return vec4(1.0); }
    return textureSampleGrad(decal_maps, decal_sampler, uv, i32(layer)-1, dx, dy);
}

fn project_decals(v: Fragment, initial: DecalPaint, pbr: bool) -> DecalPaint {
    var paint = initial;
    let receiver = u32(round(v.capture_class.a * 255.0));
    let world = vec4(v.world, 1.0);
    let wx = dpdx(v.world);
    let wy = dpdy(v.world);
    if receiver == 0u || frame.decal_count.x == 0u { return paint; }
    let tile = clamp(vec2<i32>(v.clip.xy / frame.size_time.xy * vec2(16.0,9.0)), vec2(0), vec2(15,8));
    let list = tile.y * 16 + tile.x;
    for (var i = i32(decal_field(list,0).x); i > 0; i--) {
        let row = i32(decal_field(list,i/4)[i%4]);
        let params = decal_field(row,6);
        if (receiver & u32(params.w)) == 0u { continue; }
        let x = decal_field(row,0);
        let y = decal_field(row,1);
        let z = decal_field(row,2);
        let p = vec3(dot(x,world),dot(y,world),dot(z,world));
        if any(abs(p) > vec3(1.0)) { continue; }
        let fade = decal_field(row,8);
        let cosine = dot(normalize(v.normal),normalize(z.xyz));
        var a = params.x;
        if params.y < params.z { a *= smoothstep(params.y,params.z,cosine); }
        if fade.y > 0.0 { a *= saturate(1.0-(distance(frame.eye.xyz,v.world)-fade.x)/fade.y); }
        let width = select(fade.w,fade.z,p.z>0.0);
        if width > 0.0 { a *= saturate((1.0-abs(p.z))/width); }
        if a <= 0.0 { continue; }
        let uv = vec2(0.5) + p.xy * vec2(0.5,-0.5);
        let dx = vec2(dot(x.xyz,wx),-dot(y.xyz,wx))*0.5;
        let dy = vec2(dot(x.xyz,wy),-dot(y.xyz,wy))*0.5;
        let maps = decal_field(row,7);
        let tint = decal_field(row,9);
        let base = decal_field(row,3);
        let glow = decal_field(row,4);
        let albedo = decal_sample(maps.x,uv,dx,dy);
        let emission = decal_sample(maps.w,uv,dx,dy);
        a *= albedo.a;
        paint.color = mix(paint.color,base.rgb*tint.rgb*albedo.rgb,a*base.a*tint.a);
        paint.glow += glow.rgb*tint.rgb*emission.rgb*a*glow.a*emission.a;
        if !pbr || frame.decal_count.y != 0u { continue; }
        let detail = decal_field(row,5);
        if maps.z > 0.0 {
            let orm = decal_sample(maps.z,uv,dx,dy);
            paint.ao = mix(paint.ao,orm.r,a*orm.a);
            paint.rough = mix(paint.rough,orm.g,a*orm.a);
            paint.metal = mix(paint.metal,orm.b,a*orm.a);
        } else if detail.w >= 0.0 { paint.rough = mix(paint.rough,detail.w,a); }
        // Reorient the projector tangent frame around the shaded normal.
        var local = detail.xyz;
        if maps.y > 0.0 {
            let raw = decal_sample(maps.y,uv,dx,dy).xyz*2.0-1.0;
            // 127 and 128 straddle zero in UNORM8. Keep both neutral, including
            // interpolation between them, so repeated flat stamps never tilt N.
            local = vec3(select(raw.xy,vec2(0.0),abs(raw.xy)<=vec2(0.004)),raw.z);
        }
        let n = paint.normal;
        var tangent = x.xyz - n*dot(n,x.xyz);
        if dot(tangent,tangent)<1e-10 { tangent = cross(y.xyz,n); }
        if dot(tangent,tangent)>1e-10 && dot(local.xy,local.xy)>0.0 {
            let t = normalize(tangent);
            let mapped = t*local.x + cross(n,t)*local.y + n*local.z;
            paint.normal = normalize(mix(n,normalize(mapped),a));
        }
    }
    return paint;
}

// The cut-out path: these test the alpha, then call what the solid path calls. `cut_out_path`
// in geometry.rs compares this part, so that a game's edit of it is never left out.
@fragment fn forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return stock_forward(v, front);
}

fn stock_forward(v: Fragment, front: bool) -> vec4<f32> {
    let view = frame.gi[1].w>0.;
    if !GI_SHARED_CALL && view { return vec4(gi_sample(v.world,normalize(select(-v.normal,v.normal,front))),1.); }
    if surface.mode.x > 0.0 && !(GI_SHARED_CALL && view) { return pbr_forward(v, front); }
    var receiver = v;
    receiver.normal = select(-v.normal,v.normal,front);
    // On D3D12 the indirect light view shares the stock path's call: see gi_resolve.wgsl.
    return stock_lit(v, stock_surface(receiver, vec4(0.0)), GI_SHARED_CALL && view);
}

// `view` returns the indirect light alone, for every surface, cut out or not.
fn stock_lit(v: Fragment, paint: StockSurface, view: bool) -> vec4<f32> {
    if paint.albedo.a < surface.params.x && !view { discard; }
    return amper_solid_lit(v, paint, view);
}

fn pbr_terms(v: Fragment, front: bool, albedo: vec4<f32>) -> DebugTerms {
    if albedo.a < surface.params.x { discard; }
    return amper_solid_terms(v, front, albedo);
}

fn pbr_forward(v: Fragment, front: bool) -> vec4<f32> {
    let albedo = pbr_base(v);
    if albedo.a < surface.params.x { discard; }
    return amper_solid_pbr(v, front, albedo);
}
// End of the cut-out path.

// `forward` for a material that is never cut out. Nothing it calls has a `discard`: with one
// in the shader, a tile-based GPU settles depth only after the fragment stage, and pays the
// whole shader for surfaces that others hide.
@fragment fn amper_opaque_forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return amper_solid_forward(v, front);
}

fn amper_solid_forward(v: Fragment, front: bool) -> vec4<f32> {
    let view = frame.gi[1].w>0.;
    if !GI_SHARED_CALL && view { return vec4(gi_sample(v.world,normalize(select(-v.normal,v.normal,front))),1.); }
    if surface.mode.x > 0.0 && !(GI_SHARED_CALL && view) { return amper_solid_pbr(v, front, pbr_base(v)); }
    var receiver = v;
    receiver.normal = select(-v.normal,v.normal,front);
    return amper_solid_lit(v, stock_surface(receiver, vec4(0.0)), GI_SHARED_CALL && view);
}

struct StockSurface {
    albedo: vec4<f32>,
    emission: vec3<f32>,
    edge: vec3<f32>,
    normal: vec3<f32>,
}

fn stock_surface(v: Fragment, glow: vec4<f32>) -> StockSurface {
    let base = textureSample(base_map, surface_sampler, v.uv);
    var paint = StockSurface(base * surface.color, glow.rgb, vec3(0.0), v.normal);
    // Share the character-light fast path. Ordinary materials skip both effects.
    if any(surface.texture_flags.yzw > vec3(0.0)) {
        let channel = surface.texture_flags.w;
        if channel != 0.0 {
            let alpha = select(base.a, glow.a, channel == 2.0);
            // Snap the zero endpoint despite filtered UNORM sampling precision.
            let coverage = saturate((alpha * 255.0 - 128.5) / 126.5);
            let tint = mix(vec3(1.0), v.payload_a.rgb, coverage);
            paint.albedo = vec4(paint.albedo.rgb * tint, surface.color.a);
            paint.emission *= tint;
        }
    }
    if frame.decal_count.x != 0u {
        let stamp = project_decals(v, DecalPaint(paint.albedo.rgb, v.normal, 1.0, paint.emission, 1.0, 0.0), false);
        paint.albedo = vec4(stamp.color, paint.albedo.a);
        paint.emission = stamp.glow;
    }
    paint.edge += character_light(v, paint.albedo.rgb);
    return paint;
}

fn stock_shading(v: Fragment, paint: StockSurface) -> vec4<f32> {
    return stock_lit(v, paint, false);
}

fn amper_solid_lit(v: Fragment, paint: StockSurface, view: bool) -> vec4<f32> {
    let albedo = paint.albedo;
    var light = vec3(1.0);
    if frame.shadow_settings.w == 0.0 {
        // Preview targets disable cascades and light the stock material with their own view.
        let n = normalize(paint.normal);
        light = sample_sh(n) + frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0);
        for (var i = 0u; i < 4u; i += 1u) {
            light += frame.extra_color[i].rgb * max(dot(n, frame.extra_direction[i].xyz), 0.0);
        }
    }
    let direct = light + point_illumination(v.world, paint.normal) + baked_diffuse(v);
    let gi = gi_sample(v.world, normalize(paint.normal));
    if view { return vec4(gi, 1.); }
    let rgb = albedo.rgb * (direct + gi);
    return vec4(rgb + paint.edge + paint.emission, select(albedo.a, 1.0, SSR_RECEIVER));
}

// Keep the per-model strengths in unused uniform lanes, including on variant rebinds.
fn character_light(v: Fragment, color: vec3<f32>) -> vec3<f32> {
    let edge = surface.texture_flags.yz;
    if any(edge > vec2(0.0)) {
        let view = normalize(frame.eye.xyz - v.world);
        let grazing = 1.0 - min(abs(dot(normalize(v.normal), view)), 1.0);
        let rim = grazing * grazing;
        let fresnel = rim * rim * grazing;
        return edge.x * rim * color + vec3(edge.y * fresnel);
    }
    return vec3(0.0);
}

@fragment fn shadow_mask(v: Fragment) {
    if textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a < surface.params.x {
        discard;
    }
}

const AMPER_STOCK_AO_BINDING = 20u;
@group(1) @binding(AMPER_STOCK_AO_BINDING) var occlusion_map: texture_2d<f32>;
@group(1) @binding(21) var glow_map: texture_2d<f32>;

@group(1) @binding(22) var normal_sampler: sampler;
@group(1) @binding(23) var ao_sampler: sampler;
@group(1) @binding(24) var glow_sampler: sampler;

struct Brdf {
    base: vec3<f32>,
    metal: f32,
    rough: f32,
    n: vec3<f32>,
    view: vec3<f32>,
    nv: f32,
    axis: vec3<f32>,
    coat_n: vec3<f32>,
    coat: vec4<f32>,
    grain: vec4<f32>,
    scatter: vec4<f32>,
}

struct Lobes {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
}

fn base_brdf(b: Brdf, l: vec3<f32>, radiance: vec3<f32>) -> Lobes {
    let nl = saturate(dot(b.n, l));
    if nl <= 0.0 || all(radiance == vec3(0.0)) {
        return Lobes(vec3(0.0), vec3(0.0));
    }
    let sum = l + b.view;
    let h = sum * inverseSqrt(max(dot(sum, sum), 1e-10));
    let nh = saturate(dot(b.n, h));
    // Bound the analytic peak only. A smooth mirror still samples mip zero.
    let alpha = max(b.rough * b.rough, 0.045 * 0.045);
    let a2 = alpha * alpha;
    // GGX distribution and height-correlated Smith visibility (G / 4 NoL NoV).
    let d = (1.0 - nh * nh) + nh * nh * a2;
    var distribution = a2 / (3.14159265 * d * d);
    let gv = nl * sqrt(b.nv * b.nv * (1.0 - a2) + a2);
    let gl = b.nv * sqrt(nl * nl * (1.0 - a2) + a2);
    var visibility = 0.5 / max(gv + gl, 1e-7);
    if MATERIAL_LOBES && b.grain.x > 0.0 {
        let aspect = sqrt(1.0 - 0.9 * saturate(b.grain.x));
        let widths = vec2(alpha / aspect, alpha * aspect);
        let y = cross(b.n, b.axis);
        let slope = vec2(dot(h, b.axis), dot(h, y)) / widths;
        let denom = dot(slope, slope) + nh * nh;
        distribution = 1.0 / (3.14159265 * a2 * denom * denom);
        let v_len = length(vec3(widths * vec2(dot(b.view, b.axis), dot(b.view, y)), b.nv));
        let l_len = length(vec3(widths * vec2(dot(l, b.axis), dot(l, y)), nl));
        visibility = 0.5 / max(nl * v_len + b.nv * l_len, 1e-7);
    }
    let f0 = mix(vec3(0.04), b.base, b.metal);
    let grazing = pow(1.0 - saturate(dot(b.view, h)), 5.0);
    let fresnel = f0 + (1.0 - f0) * grazing;
    let diffuse = b.base * (1.0 - b.metal) * (0.96 * (1.0 - grazing)) / 3.14159265;
    return Lobes(radiance * nl * diffuse, radiance * nl * distribution * visibility * fresnel);
}

fn direct_brdf(b: Brdf, l: vec3<f32>, radiance: vec3<f32>) -> Lobes {
    return layered_direct(b, l, radiance, radiance);
}

// The upper twelve bits of the packed strengths hold sheen.
fn cloth_sheen() -> f32 {
    return floor(abs(surface.uv1_scale.z) / 4096.0) / 4095.0;
}

fn layered_direct(b: Brdf, l: vec3<f32>, radiance: vec3<f32>, transmitted: vec3<f32>) -> Lobes {
    var result = base_brdf(b, l, radiance);
    if !MATERIAL_LOBES || (all(radiance == vec3(0.0)) && all(transmitted == vec3(0.0))) { return result; }
    if MEDIUM && b.scatter.x > 0.0 && b.scatter.w > 0.0 {
        let cosine = dot(b.n,l);
        let wrap = min(0.55, 6.0*b.scatter.w);
        let lift = saturate((cosine+wrap)/(1.0+wrap))-saturate(cosine);
        result.diffuse += radiance*b.base*(1.0-b.metal)*lift*saturate(b.scatter.x)*profile_tint(b.scatter.z)/3.14159265;
    }
    if b.scatter.y > 0.0 {
        let tint = profile_tint(b.scatter.z);
        result.diffuse += transmitted * b.base * tint * (1.0 - b.metal)
            * (saturate(-dot(b.n, l)) * saturate(b.scatter.y) / 3.14159265);
    }
    if abs(surface.uv1_scale.z) >= 4096.0 {
        // Fibres stand up from the cloth and light up at its rim, most of all against the light.
        let nl = saturate(dot(b.n, l));
        let sum = l + b.view;
        let nh = saturate(dot(b.n, sum) * inverseSqrt(max(dot(sum, sum), 1e-10)));
        let fuzz = 0.63661977 * (1.0 - nh * nh) * 0.25 / max(nl + b.nv - nl * b.nv, 0.05);
        result.specular += radiance * sqrt(max(b.base, vec3(0.0))) * (nl * fuzz * cloth_sheen());
    }
    if b.coat.x > 0.0 {
        let n = b.coat_n;
        let nl = saturate(dot(n, l));
        let nv = saturate(dot(n, b.view));
        let sum = l + b.view;
        let h = sum * inverseSqrt(max(dot(sum, sum), 1e-10));
        let nh = saturate(dot(n, h));
        let r = clamp(b.coat.y, 0.06, 1.0);
        let a2 = r*r*r*r;
        let d = (1.0 - nh*nh) + nh*nh*a2;
        let dist = a2 / (3.14159265 * d*d);
        let vis = 0.5 / max(nl * sqrt(nv*nv*(1.0-a2)+a2) + nv * sqrt(nl*nl*(1.0-a2)+a2), 1e-6);
        let f = saturate(b.coat.x) * (0.04 + 0.96 * pow(1.0 - saturate(dot(b.view,h)), 5.0));
        result.diffuse *= 1.0 - f;
        result.specular = result.specular * (1.0 - f) + radiance * (nl * dist * vis * f);
    }
    return result;
}

// Prefilter the sky in its native SH basis. Approximate the normalized GGX
// lobe by damping higher bands faster, preserving constant radiance exactly.
fn reflected_sky(r: vec3<f32>, rough: f32) -> vec3<f32> {
    let first = frame.sh[1].xyz*r.y + frame.sh[2].xyz*r.z + frame.sh[3].xyz*r.x;
    let second = frame.sh[4].xyz*(r.x*r.y) + frame.sh[5].xyz*(r.y*r.z)
        + frame.sh[6].xyz*(3.0*r.z*r.z-1.0) + frame.sh[7].xyz*(r.x*r.z)
        + frame.sh[8].xyz*(r.x*r.x-r.y*r.y);
    let width = rough * rough;
    return max(vec3(0.0), frame.sh[0].xyz + first * (1.0 - width/3.0)
        + second * (1.0 - 0.75*width));
}

struct ProbeBox {
    center_lod: vec4<f32>,
    extent_blend: vec4<f32>,
}

struct ProbeBoxes {
    count: vec4<f32>,
    boxes: array<ProbeBox, 4>,
}

@group(1) @binding(25) var<uniform> local_probes: ProbeBoxes;
@group(1) @binding(26) var probe_filter: sampler;
@group(1) @binding(27) var probe_a: texture_cube<f32>;
@group(1) @binding(28) var probe_b: texture_cube<f32>;
@group(1) @binding(29) var probe_c: texture_cube<f32>;
@group(1) @binding(30) var probe_d: texture_cube<f32>;

// APR1 captures have one GGX-filtered mip per perceptual roughness step.
// Project onto each box before sampling, then normalize overlapping weights.
fn probe_radiance(world: vec3<f32>, ray: vec3<f32>, rough: f32) -> vec4<f32> {
    var sum = vec3(0.0);
    var weight = 0.0;
    for (var i = 0u; i < u32(local_probes.count.x); i++) {
        let box = local_probes.boxes[i];
        let p = world - box.center_lod.xyz;
        let extent = box.extent_blend.xyz;
        let edge = extent - abs(p);
        let inside = min(edge.x, min(edge.y, edge.z));
        if inside < 0.0 { continue; }
        let blend = box.extent_blend.w;
        let w = select(1.0, saturate(inside / max(blend, 1e-8)), blend > 0.0);
        let distance = select(vec3(1e30), (extent - sign(ray) * p) / max(abs(ray), vec3(1e-8)),
            abs(ray) > vec3(1e-8));
        let direction = p + ray * min(distance.x, min(distance.y, distance.z));
        let lod = rough * box.center_lod.w;
        var color: vec3<f32>;
        switch i {
            case 0u: { color = textureSampleLevel(probe_a, probe_filter, direction, lod).rgb; }
            case 1u: { color = textureSampleLevel(probe_b, probe_filter, direction, lod).rgb; }
            case 2u: { color = textureSampleLevel(probe_c, probe_filter, direction, lod).rgb; }
            default: { color = textureSampleLevel(probe_d, probe_filter, direction, lod).rgb; }
        }
        sum += color * w;
        weight += w;
    }
    return vec4(sum / max(1.0, weight), saturate(weight));
}

// Split-sum IBL. Lazarov's analytic fit replaces the two-channel DFG LUT.
// Return the energy lost to multiple microfacet bounces using average Schlick F.
fn environment_brdf(b: Brdf, world: vec3<f32>, baked: vec3<f32>) -> vec3<f32> {
    let c = b.rough * vec4(-1.0, -0.0275, -0.572, 0.022) + vec4(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(c.x*c.x, exp2(-9.28*b.nv))*c.x + c.y;
    let ab = max(vec2(0.0), vec2(-1.04, 1.04)*a004 + c.zw);
    let lost = saturate(1.0 - ab.x - ab.y);
    // Mix the two complete lobes so intermediate metallic values conserve energy.
    let f0 = vec4(b.base, 0.04);
    let ss = f0 * ab.x + ab.y;
    let average = f0 + (1.0 - f0) / 21.0;
    let ms = ss * average * lost / (1.0 - average * lost);
    let single = mix(vec3(ss.w), ss.xyz, b.metal);
    let multiple = mix(vec3(ms.w), ms.xyz, b.metal);
    let diffuse = b.base * (1.0 - b.metal) * (1.0 - ss.w - ms.w);
    var reflection = reflect(-b.view, b.n);
    if MATERIAL_LOBES && !MEDIUM && b.grain.x > 0.0 {
        // Approximate the elongated probe footprint by bending the normal
        // toward the view projected into the wide microfacet plane.
        let projected = normalize(b.axis * dot(b.view, b.axis) + b.n * b.nv);
        let amount = saturate(b.grain.x) * b.rough;
        reflection = reflect(-b.view, normalize(mix(b.n, projected, amount)));
    }
    let local = probe_radiance(world, reflection, b.rough);
    let irradiance = sample_sh(b.n);
    var reflected = reflected_sky(reflection, b.rough);
    if frame.sh[0].w > 0.0 {
        reflected = textureSampleLevel(probe_d, probe_filter, reflection, b.rough * frame.sh[0].w).rgb;
    }
    // Negative disables sky specular. Zero uses SH and positive values select cube mips.
    let sky = select(reflected * single + irradiance * multiple, vec3(0.0), frame.sh[0].w < 0.0);
    var base = local.rgb * (single + multiple) + sky * (1.0 - local.a) + (irradiance + baked + gi_sample(world,b.n)) * diffuse;
    if MATERIAL_LOBES && abs(surface.uv1_scale.z) >= 4096.0 {
        // The same fibres under an even sky.
        let rim = 1.0 - b.nv;
        base += irradiance * sqrt(max(b.base, vec3(0.0))) * (0.3 * rim * rim * rim * cloth_sheen());
    }
    if MATERIAL_LOBES && !MEDIUM && b.coat.x > 0.0 {
        let r = saturate(b.coat.y);
        let ray = reflect(-b.view, b.coat_n);
        let probe = probe_radiance(world, ray, r);
        var coat_sky = reflected_sky(ray, r);
        if frame.sh[0].w > 0.0 {
            coat_sky = textureSampleLevel(probe_d, probe_filter, ray, r * frame.sh[0].w).rgb;
        }
        let coat = probe.rgb + (1.0 - probe.a) * select(coat_sky, vec3(0.0), frame.sh[0].w < 0.0);
        let nv = saturate(dot(b.view, b.coat_n));
        let fresnel = 0.04 + (max(1.0 - r, 0.04) - 0.04) * pow(1.0 - nv, 5.0);
        return mix(base, coat, saturate(b.coat.x) * fresnel);
    }
    return base;
}

fn material_axis(n: vec3<f32>, t: vec3<f32>) -> vec3<f32> {
    let projected = t - n * dot(t, n);
    if dot(projected, projected) > 1e-6 { return normalize(projected); }
    return normalize(cross(n, select(vec3(0.,1.,0.), vec3(1.,0.,0.), abs(n.y) > 0.9)));
}

fn material_brdf(v: Fragment, geometric: vec3<f32>, base: vec3<f32>, metal: f32,
                 rough: f32, n: vec3<f32>, view: vec3<f32>, coat: vec4<f32>, grain: vec4<f32>, scatter: vec4<f32>) -> Brdf {
    var axis = vec3(0.0);
    var coat_n = normalize(geometric);
    if MATERIAL_LOBES && (grain.x > 0.0 || coat.x > 0.0) {
        let tangent = material_axis(coat_n, v.tangent.xyz);
        let bitangent = cross(coat_n, tangent) * v.tangent.w;
        axis = material_axis(n, tangent * grain.y + bitangent * grain.z);
        coat_n = normalize(coat_n + tangent * coat.z + bitangent * coat.w);
    }
    return Brdf(base, metal, rough, n, view, max(dot(n, view), 0.0001), axis, coat_n, coat, grain, scatter);
}

// Threads over and under each other. Returns the slope of the surface, how much lighter or darker
// the thread is than the cloth on average, and how far the threads are resolved.
fn woven(at: vec2<f32>, twill: bool) -> vec4<f32> {
    let across = fwidth(at);
    let seen = 1.0 - smoothstep(0.1, 0.36, max(across.x, across.y));
    // Spun yarn is not straight.
    let yarn = at + 0.09 * sin(at.yx * vec2(0.83, 0.71) + 2.0 * sin(at * 0.137));
    let cell = floor(yarn);
    let f = (yarn - cell) * 2.0 - 1.0;
    let step = cell.x + cell.y;
    // One thread in two crosses over in plain cloth. In twill it is two in four, shifted.
    let over = select(fract(step * 0.5) < 0.25, fract(step * 0.25) < 0.45, twill);
    let round = select(f.yx, f, over);
    let lift = 1.0 - round * round;
    // Round across the thread and long along it, and level where two threads meet.
    let bend = round * lift * vec2(2.2, 0.9);
    let thread = select(cell.y * 1.7 + 0.37, cell.x, over);
    let dye = fract(sin(thread * 12.9898) * 43.7585);
    let shade = 0.5 * lift.x * (0.55 + 0.45 * lift.y) - 0.283 + 0.16 * (dye - 0.5);
    return vec4(select(bend.yx, bend, over), shade, 1.0) * seen;
}

fn profile_tint(p:f32)->vec3<f32>{
    return mix(mix(vec3(1.0,0.22,0.11),vec3(1.0,0.78,0.43),saturate(p)),vec3(0.73,0.93,1.0),saturate(p-1.0));
}

fn coat_at(coat:vec4<f32>,uv:vec2<f32>)->vec4<f32>{
    if MATERIAL_LOBES && surface.mode.z > 1.0 && coat.x > 0.0 {
        let xy=textureSample(normal_map,normal_sampler,uv).ba*2.0-1.0;
        return vec4(coat.xy,coat.zw+xy*inverseSqrt(max(0.001,1.0-dot(xy,xy))));
    }
    return coat;
}

// Inverse projected diameter. Clip W supplies perspective attenuation.
fn diffusion_depth(v:Fragment)->f32{
    let vp=frame.view_projection;
    let scale=length(vec3(vp[0].y,vp[1].y,vp[2].y));
    return min(65000.0, 2.0/max(0.00001,v.clip.w*scale*surface.scatter.w));
}

fn masked_scatter(albedo: vec4<f32>) -> vec4<f32> {
    let mask = select(1.0, saturate(albedo.a), surface.grain.w > 0.0);
    return surface.scatter * vec4(mask, mask, 1.0, 1.0);
}

// Graph materials can replace each contribution before accumulation.
fn material_light(b: Brdf, direction: vec3<f32>, color: vec3<f32>, attenuation: f32, transmitted: f32) -> Lobes {
    let radiance = color * attenuation;
    return layered_direct(b, direction, radiance, select(radiance, color * transmitted, transmitted >= 0.0));
}

// Only opaque screen-traced passes repurpose coverage after the alpha test.
const SSR_RECEIVER = false;
var<private> ssr_roughness: f32;

fn amper_solid_terms(v: Fragment, front: bool, albedo: vec4<f32>) -> DebugTerms {
    let mr = textureSample(mask_map, map_sampler, material_uv(v, 4u));
    let metal = saturate(surface.params.z * mr.b);
    let rough = saturate(surface.params.w * mr.g);
    let ao = mix(1.0, textureSample(occlusion_map, ao_sampler, material_uv(v, 8u)).r, surface.glow_ao.w);
    let glow = surface.glow_ao.rgb * textureSample(glow_map, glow_sampler, material_uv(v, 16u)).rgb;
    var n = normalize(v.normal);
    if surface.mode.z > 0.0 {
        let local = textureSample(normal_map, normal_sampler, material_uv(v, 2u)).xyz * 2.0 - 1.0;
        n = tangent_normal(v, n, local, surface.params.y);
    }
    var worn = rough;
    var paint = albedo.rgb;
    // The low twelve bits are the fractional part after dividing by 4096.
    // Stay in float throughout so the cut-out shader needs no integer conversion.
    let weave = fract(abs(surface.uv1_scale.z) / 4096.0) * 4096.0 / 4095.0;
    if MATERIAL_LOBES && weave > 0.0 {
        let thread = woven(material_uv(v, 2u) * surface.uv1_scale.w, surface.uv1_scale.z < 0.0);
        let along = material_axis(n, v.tangent.xyz);
        let slope = thread.xy * weave;
        n = normalize(n - along * slope.x - cross(n, along) * (slope.y * v.tangent.w));
        // What the eye no longer resolves as threads stays as a rougher surface.
        worn = min(1.0, sqrt(rough * rough + 0.12 * weave * (1.0 - thread.w)));
        paint *= 1.0 + weave * thread.z;
    }
    n = select(-n, n, front);
    let view = normalize(frame.eye.xyz - v.world);
    var receiver = v;
    receiver.normal = select(-v.normal,v.normal,front);
    let stamp = project_decals(receiver, DecalPaint(paint, n, worn, glow, ao, metal), true);
    if SSR_RECEIVER { ssr_roughness = stamp.rough; }
    n = stamp.normal;
    let b = material_brdf(v, receiver.normal, stamp.color, stamp.metal, stamp.rough, n, view,
        coat_at(surface.coat,material_uv(v,2u)), surface.grain, masked_scatter(albedo));
    // For backlighting, also test the light-facing side of the authored thin
    // shell. Occluders beyond the shell still shadow the transmitted light.
    // Both lookups go through one call: see gi_resolve.wgsl on FXC.
    var shadow = 1.0;
    var sunlight = 1.0;
    let sides = select(1u, 2u, MATERIAL_LOBES && b.scatter.y > 0.0 && dot(n, frame.sun_direction.xyz) < 0.0);
    for (var side = 0u; side < sides; side++) {
        var position = v.world;
        if side == 1u { position -= normalize(receiver.normal) * surface.mode.w; }
        sunlight = shadow_visibility(position);
        if side == 0u { shadow = sunlight; }
    }
    // The sun, the four extra directional lights, then the point lights, through one call.
    var direct = Lobes(vec3(0.0), vec3(0.0));
    for (var slot = 0u; slot < 5u + frame.point_meta.x; slot++) {
        var direction = frame.sun_direction.xyz;
        var color = frame.sun_color.rgb;
        var attenuation = shadow;
        var transmitted = sunlight;
        if slot >= 5u {
            let i = slot - 5u;
            let light = frame.point_geometry[i];
            let delta = light.xyz - v.world;
            let d2 = dot(delta, delta);
            if frame.local_bounds[0].w > 0.0 && d2 >= light.w * light.w { continue; }
            let range = max(1.0 - d2 / (light.w * light.w), 0.0);
            direction = delta * inverseSqrt(max(d2, 1e-6));
            color = frame.point_color[i].rgb;
            attenuation = spot_cone_weight(frame.cones[i], delta, frame.cone_widths[i / 4u][i % 4u]) * local_visibility(i, delta) * range * range / (1.0 + d2);
            transmitted = -1.0;
        } else if slot >= 1u {
            direction = frame.extra_direction[slot - 1u].xyz;
            color = frame.extra_color[slot - 1u].rgb;
            attenuation = 1.0;
            transmitted = -1.0;
        }
        let lobes = material_light(b, direction, color, attenuation, transmitted);
        direct.diffuse += lobes.diffuse;
        direct.specular += lobes.specular;
    }
    // Pure metals have no diffuse lobe. Skip the four RGBM atlas loads.
    var baked = vec3(0.0);
    if b.metal < 1.0 {
        baked = baked_diffuse(v);
    }
    let ambient = environment_brdf(b, v.world, baked) * stamp.ao;
    return DebugTerms(b.base, n, shadow, direct.diffuse, direct.specular, ambient, stamp.glow, stamp.ao);
}

fn pbr_base(v: Fragment) -> vec4<f32> {
    return surface.color * textureSample(base_map, surface_sampler, material_uv(v, 1u));
}

fn amper_solid_pbr(v: Fragment, front: bool, albedo: vec4<f32>) -> vec4<f32> {
    let t = amper_solid_terms(v, front, albedo);
    let radiance = t.direct_diffuse + t.direct_specular + t.ambient + t.emission;
    return vec4(linear_to_display(radiance), diffusion_alpha(select(albedo.a, saturate(ssr_roughness) * (254.0 / 255.0), SSR_RECEIVER), masked_scatter(albedo)));
}

@fragment fn stock_diffusion(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let t = pbr_terms(v, front, pbr_base(v));
    return vec4(t.direct_diffuse, diffusion_depth(v));
}

// Horizontal diffusion checks all four samples before accepting a profile.
// Leave room below the next integer even after half-float rounding.
fn diffusion_alpha(opacity: f32, scatter: vec4<f32>) -> f32 {
    if MATERIAL_LOBES && !MEDIUM && scatter.w > 0.0 && scatter.x > 0.0 {
        let p = select(floor(saturate(scatter.z) * 2.0 + 0.5),3.0,scatter.z>1.5);
        if SSR_RECEIVER {
            // Negative normal half floats in (-1,0) have 14 * 1024 codes.
            // Reserve 4 profiles, 56 strengths and 64 roughness levels.
            let strength = round(saturate(scatter.x) * 55.0);
            let rough = round(saturate(ssr_roughness) * 63.0);
            let bits = 1024u + u32((p * 56.0 + strength) * 64.0 + rough);
            // Rebase the normal exponent from 15 to 127 and align the mantissa.
            return -bitcast<f32>((bits + (112u << 10u)) << 13u);
        }
        let code = 1.0 + p;
        return -(code + 0.99609375 * saturate(scatter.x));
    }
    return opacity;
}
