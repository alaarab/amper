// Linear material terms for an optional diagnostic hook.
struct DebugTerms {
    albedo: vec3<f32>,
    world_normal: vec3<f32>,
    shadow_factor: f32,
    direct_diffuse: vec3<f32>,
    direct_specular: vec3<f32>,
    ambient: vec3<f32>,
    emission: vec3<f32>,
    ao: f32,
}

struct Surface {
    color: vec4<f32>,
    uv_transform: vec4<f32>,
    params: vec4<f32>, // alpha cutoff, normal gain, metallic, roughness
    texture_flags: vec4<f32>, // two-channel normal map, stock rim, stock Fresnel, team channel
    glow_ao: vec4<f32>, // emissive radiance, occlusion strength
    mode: vec4<f32>,
    coat: vec4<f32>,
    grain: vec4<f32>,
    scatter: vec4<f32>,
    uv1_scale: vec4<f32>,
    cloth: vec4<f32>, // weave depth, threads per UV unit, sheen, twill
    /* stylised fields */
}

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(3) var diffuse_atlas: texture_2d<f32>;
@group(1) @binding(0) var<uniform> surface: Surface;
@group(1) @binding(1) var base_map: texture_2d<f32>;
@group(1) @binding(2) var normal_map: texture_2d<f32>;
@group(1) @binding(3) var mask_map: texture_2d<f32>;
@group(1) @binding(4) var surface_sampler: sampler;
@group(1) @binding(5) var map_sampler: sampler;
@group(2) @binding(0) var shadow_atlas: texture_depth_2d;
@group(2) @binding(1) var shadow_sampler: sampler_comparison;
@group(2) @binding(2) var scene_depth: texture_2d<f32>;

struct Vertex {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) tangent: vec2<i32>,
    @location(3) uv: vec2<f32>,
    @location(4) joints: vec4<u32>,
    @location(5) weights: vec4<f32>,
    @location(6) root_x: vec4<f32>,
    @location(7) root_y: vec4<f32>,
    @location(8) root_z: vec4<f32>,
    @location(9) palette_base: u32,
    @location(10) payload_a: vec4<f32>,
    @location(11) payload_b: vec4<f32>,
    @location(12) outline_uv: vec4<f32>,
    @location(14) sh_a: vec4<u32>,
    @location(15) sh_b: vec3<u32>,
    @location(13) capture_class: vec4<f32>,
}

struct Fragment {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) @interpolate(flat) payload_a: vec4<f32>,
    @location(5) @interpolate(flat) payload_b: vec4<f32>,
    @location(6) outline_normal: vec3<f32>,
    @location(7) @interpolate(flat) capture_class: vec4<f32>,
    @location(8) baked: vec4<f32>,
    @location(9) uv1: vec2<f32>,
    /* graph fields */
}

fn material_uv(v: Fragment, bit: u32) -> vec2<f32> {
    return select(v.uv, v.uv1, surface.mode.x > 0.0 && (u32(surface.mode.y) & bit) != 0u);
}

fn oct_decode(encoded: vec2<f32>) -> vec3<f32> {
    let z = 1.0 - abs(encoded.x) - abs(encoded.y);
    let xy = select(encoded, (1.0 - abs(encoded.yx)) * select(vec2(-1.0), vec2(1.0), encoded >= vec2(0.0)), z < 0.0);
    return normalize(vec3(xy, z));
}

// WebGL2's downlevel profile need not expose WGSL unpack2x16float.
// The bake decoder rejects infinities and NaNs, leaving only finite halves.
fn probe_pair(word: u32) -> vec2<f32> {
    let halves = vec2(word & 65535u, word >> 16u);
    let magnitude = halves & vec2(32767u);
    let normal = bitcast<vec2<f32>>((magnitude << vec2(13u)) + vec2(0x38000000u));
    let subnormal = vec2<f32>(magnitude) * (1.0 / 16777216.0);
    let value = select(subnormal, normal, magnitude >= vec2(1024u));
    return select(value, -value, halves >= vec2(32768u));
}

fn world_vertex(v: Vertex) -> Fragment {
    let root = transpose(mat4x4(v.root_x, v.root_y, v.root_z, vec4(0.0, 0.0, 0.0, 1.0)));
    var model = root;
    if v.palette_base != 0xffffffffu {
        let indices = v.joints + vec4(v.palette_base);
        let weights = v.weights / max(dot(v.weights, vec4(1.0)), 0.0001);
        model = root * (joint(indices.x) * weights.x + joint(indices.y) * weights.y
            + joint(indices.z) * weights.z + joint(indices.w) * weights.w);
    }
    let world = model * vec4(v.position, 1.0);
    let a = model[0].xyz;
    let b = model[1].xyz;
    let c = model[2].xyz;
    let cofactor = mat3x3(cross(b, c), cross(c, a), cross(a, b));
    let orientation = select(-1.0, 1.0, dot(a, cofactor[0]) >= 0.0);
    let tangent = oct_decode(clamp(vec2<f32>(v.tangent & vec2(-1, -2)) / 32767.0, vec2(-1.0), vec2(1.0)));
    let handedness = select(1.0, -1.0, (v.tangent.y & 1) != 0);
    let n = normalize(cofactor * oct_decode(v.normal) * orientation);
    let uv1 = v.outline_uv.zw * surface.uv1_scale.xy;
    var baked = vec4(0.0);
    if v.sh_b.z != 0u {
        baked = vec4(uv1, 0.0, 1.0);
    } else if any(v.sh_a != vec4(0u)) || any(v.sh_b.xy != vec2(0u)) {
        let a0 = probe_pair(v.sh_a.x);
        let b0 = probe_pair(v.sh_a.y);
        let c0 = probe_pair(v.sh_a.z);
        let d = probe_pair(v.sh_a.w);
        let e = probe_pair(v.sh_b.x);
        let f = probe_pair(v.sh_b.y);
        let irradiance = vec3(a0, b0.x) + n.x * vec3(b0.y, c0) + n.y * vec3(d, e.x) + n.z * vec3(e.y, f);
        baked = vec4(max(irradiance, vec3(0.0)), 0.0);
    }
    return /* graph vertex */Fragment(frame.view_projection * world, world.xyz, n,
        vec4(normalize(mat3x3(a, b, c) * tangent), handedness * orientation),
        v.uv * surface.uv_transform.xy + surface.uv_transform.zw, v.payload_a, v.payload_b,
        normalize(cofactor * oct_decode(v.outline_uv.xy) * orientation), v.capture_class, baked, uv1/* graph values */)/* graph end */;
}

@vertex fn mesh_vertex(v: Vertex) -> Fragment {
    return world_vertex(v);
}

// Where a shadow pass draws a caster. The sun's view is orthographic: a caster in front of its
// near plane goes onto that plane and still casts. A lamp's view is a perspective one, whose
// clipping needs the true depth of the vertices behind the lamp.
fn amper_caster_clip(world: vec3<f32>) -> vec4<f32> {
    var clip = frame.view_projection * vec4(world, 1.0);
    let m = frame.view_projection;
    let perspective = vec3(m[0].w, m[1].w, m[2].w);
    if dot(perspective, perspective) <= 1e-12 {
        clip.z = max(clip.z, 0.0);
    }
    return clip;
}

@vertex fn shadow_vertex(v: Vertex) -> Fragment {
    var out = world_vertex(v);
    let normal_scale = 1.0 - clamp(dot(out.normal, frame.sun_direction.xyz), 0.0, 1.0);
    let p = out.world + frame.sun_direction.xyz * frame.caster_bias.x
        + out.normal * (normal_scale * frame.caster_bias.y);
    out.clip = amper_caster_clip(p);
    return out;
}

// Phase of a `rate` Hz cycle, in [0, 1). `frame.size_time.z` returns to zero every 16384 s,
// so `fract(frame.size_time.z * rate)` jumps there. This never jumps: the rate is rounded to
// 1/65536 Hz and whole seconds are multiplied in exact integers. Rates up to 255 Hz.
fn frame_phase(rate: f32) -> f32 {
    let steps = u32(abs(rate) * 65536.0 + 0.5);
    let whole = f32((frame.point_meta.z * steps) & 0xffffu) / 65536.0;
    let phase = fract(whole + f32(frame.point_meta.w) / 16777216.0 * (f32(steps) / 65536.0));
    return select(phase, fract(1.0 - phase), rate < 0.0);
}

// Angle of a cycle turning `speed` radians per second, in [0, 2 pi): the continuous
// replacement for the argument of `sin(frame.size_time.z * speed)`.
fn frame_angle(speed: f32) -> f32 {
    return 6.2831853 * frame_phase(speed * 0.15915494);
}

fn atlas_texel(p: vec2<i32>, size: vec2<i32>) -> vec3<f32> {
    let rgbm = textureLoad(diffuse_atlas, clamp(p, vec2(0), size - vec2(1)), 0);
    return rgbm.rgb * (16.0 * rgbm.a);
}

fn baked_diffuse(v: Fragment) -> vec3<f32> {
    if v.baked.w > 0.5 {
        // Interpolate linear radiance. Interpolating RGB and M separately
        // transfers energy between colours at high-contrast edges.
        let size = vec2<i32>(textureDimensions(diffuse_atlas, 0));
        let uv = v.baked.xy * vec2<f32>(size) - 0.5;
        let p = vec2<i32>(floor(uv));
        let t = fract(uv);
        let a = mix(atlas_texel(p, size), atlas_texel(p + vec2(1, 0), size), t.x);
        let b = mix(atlas_texel(p + vec2(0, 1), size), atlas_texel(p + vec2(1, 1), size), t.x);
        return mix(a, b, t.y);
    }
    return v.baked.rgb;
}

fn sample_sh(n: vec3<f32>) -> vec3<f32> {
    return max(vec3(0.0), frame.sh[0].xyz + frame.sh[1].xyz * n.y + frame.sh[2].xyz * n.z
        + frame.sh[3].xyz * n.x + frame.sh[4].xyz * (n.x*n.y) + frame.sh[5].xyz * (n.y*n.z)
        + frame.sh[6].xyz * (3.0*n.z*n.z - 1.0) + frame.sh[7].xyz * (n.x*n.z)
        + frame.sh[8].xyz * (n.x*n.x - n.y*n.y));
}

fn outside_local_lights(world: vec3<f32>) -> bool {
    let lo = frame.local_bounds[0];
    return lo.w > 0.0 && (any(world < lo.xyz) || any(world > frame.local_bounds[1].xyz));
}

fn point_illumination(world: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    if outside_local_lights(world) { return vec3(0.0); }
    var illumination = vec3(0.0);
    for (var i = 0u; i < frame.point_meta.x; i += 1u) {
        let light = frame.point_geometry[i];
        let offset = light.xyz - world;
        let d2 = dot(offset, offset);
        if frame.local_bounds[0].w > 0.0 && d2 >= light.w * light.w { continue; }
        let range = max(1.0 - d2 / (light.w * light.w), 0.0);
        let cosine = max(dot(normal, offset) * inverseSqrt(max(d2, 0.000001)), 0.0);
        illumination += frame.point_color[i].rgb * spot_cone_weight(frame.cones[i], offset, frame.cone_widths[i / 4u][i % 4u]) * local_visibility(i, offset) * cosine * range * range / (1.0 + d2);
    }
    return illumination;
}

// Encode linear RGB with the sRGB transfer function. Keep values above 1 for later passes.
fn linear_to_display(c: vec3<f32>) -> vec3<f32> {
    let power = 1.055 * pow(max(c, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;
    return select(power, 12.92 * c, c <= vec3(0.0031308));
}

// Which of four samples a cut-out surface covers, as a value for `@builtin(sample_mask)`. The
// edge is one pixel wide at any distance. Small mips average thin strands away, so their
// opacity is raised a little with every level.
fn cutout_samples(alpha: f32, cutoff: f32, uv: vec2<f32>) -> u32 {
    let texels = uv * vec2<f32>(textureDimensions(base_map));
    let across = dpdx(texels);
    let down = dpdy(texels);
    // The short side of the pixel's footprint: its area over its long side.
    let long = sqrt(max(dot(across, across), dot(down, down)));
    let short = abs(across.x * down.y - across.y * down.x) / max(long, 1e-6);
    let level = clamp(log2(max(short, 1e-6)), 0.0, 8.0);
    // On a card seen from its edge the sampler returns the average of the card. Leave that alone.
    let followed = saturate(16.0 * short / max(long, 1e-6));
    let opacity = alpha * (1.0 + 0.25 * level * followed);
    // Nearly clear texels stay clear, however fast the opacity changes on a card seen from its edge.
    let ramp = clamp(fwidth(opacity), 1e-4, max(1e-4, min(cutoff, 1.0 - cutoff)));
    let coverage = saturate((opacity - cutoff) / ramp + 0.5);
    if cutoff < 0.0 { return 15u; }
    var masks = array<u32, 5>(0u, 8u, 9u, 11u, 15u);
    return masks[u32(coverage * 4.0 + 0.5)];
}

fn shadow_tap(uv: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, z: f32) -> f32 {
    return textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv, lo, hi), z);
}

// A tent weighs every map texel by how near it lies, so the light changes evenly as the
// receiver crosses the grid and the squares of the map do not show. Each bilinear lookup
// covers up to four texels. Its place between them carries their weights.
fn wide_tent(uv: vec2<f32>, texel: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, z: f32) -> f32 {
    let at = uv / texel + 0.5;
    let corner = floor(at);
    let f = at - corner;
    let origin = (corner - 0.5) * texel;
    let first = 4.0 - 3.0 * f;
    let last = 1.0 + 3.0 * f;
    let a = origin + ((3.0 - 2.0 * f) / first - 2.0) * texel;
    let b = origin + ((3.0 + f) / 7.0) * texel;
    let c = origin + (f / last + 2.0) * texel;
    let top = first.x * shadow_tap(a, lo, hi, z) + 7.0 * shadow_tap(vec2(b.x, a.y), lo, hi, z)
        + last.x * shadow_tap(vec2(c.x, a.y), lo, hi, z);
    let middle = first.x * shadow_tap(vec2(a.x, b.y), lo, hi, z) + 7.0 * shadow_tap(b, lo, hi, z)
        + last.x * shadow_tap(vec2(c.x, b.y), lo, hi, z);
    let bottom = first.x * shadow_tap(vec2(a.x, c.y), lo, hi, z)
        + 7.0 * shadow_tap(vec2(b.x, c.y), lo, hi, z) + last.x * shadow_tap(c, lo, hi, z);
    return (first.y * top + 7.0 * middle + last.y * bottom) / 144.0;
}

// The same over three by three texels, for phones.
fn small_tent(uv: vec2<f32>, texel: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, z: f32) -> f32 {
    let at = uv / texel + 0.5;
    let corner = floor(at);
    let f = at - corner;
    let origin = (corner - 0.5) * texel;
    let first = 3.0 - 2.0 * f;
    let last = 1.0 + 2.0 * f;
    let a = origin + ((2.0 - f) / first - 1.0) * texel;
    let c = origin + (f / last + 1.0) * texel;
    let top = first.x * shadow_tap(a, lo, hi, z) + last.x * shadow_tap(vec2(c.x, a.y), lo, hi, z);
    let bottom = first.x * shadow_tap(vec2(a.x, c.y), lo, hi, z) + last.x * shadow_tap(c, lo, hi, z);
    return (first.y * top + last.y * bottom) / 16.0;
}

fn filter_cascade(uv: vec2<f32>, texel: vec2<f32>, min_uv: vec2<f32>, max_uv: vec2<f32>, z: f32, index: u32) -> f32 {
    let across = vec2(1.0, frame.shadow_settings.w);
    var lit = 0.0;
    let round = frame.shadow_filter.y > 0.0;
    if frame.caster_bias.w > 0.0 {
        if frame.penumbra_scale[index] > 0.0 {
            return soft_visibility(uv, texel, min_uv, max_uv, z, frame.penumbra_scale[index]);
        }
        if round { return wide_tent(uv, texel, min_uv, max_uv, z); }
        let a = frame.shadow_offsets[0] * across.xyxy;
        let b = frame.shadow_offsets[1] * across.xyxy;
        lit = 0.25 * (
            textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv + a.xy, min_uv, max_uv), z)
            + textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv + a.zw, min_uv, max_uv), z)
            + textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv + b.xy, min_uv, max_uv), z)
            + textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv + b.zw, min_uv, max_uv), z)
        );
    } else {
        if round { return small_tent(uv, texel, min_uv, max_uv, z); }
        lit = textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv, min_uv, max_uv), z);
    }
    return lit;
}

fn reconstruct_world(pixel: vec2<f32>, depth: f32) -> vec3<f32> {
    let uv = pixel / frame.size_time.xy;
    let world = frame.inverse_view_projection * vec4(uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), depth, 1.0);
    return world.xyz / world.w;
}

fn mapped_normal(v: Fragment, geometric: vec3<f32>, bias: f32, gain: f32) -> vec3<f32> {
    let n = textureSampleBias(normal_map, surface_sampler, v.uv, bias).xyz * 2.0 - 1.0;
    return tangent_normal(v, geometric, n, gain);
}

fn tangent_normal(v: Fragment, geometric: vec3<f32>, n: vec3<f32>, gain: f32) -> vec3<f32> {
    let tangent = normalize(v.tangent.xyz - geometric * dot(v.tangent.xyz, geometric));
    let bitangent = cross(geometric, tangent) * v.tangent.w;
    let z = select(n.z, sqrt(max(1.0 - dot(n.xy, n.xy), 0.0)), surface.texture_flags.x > 0.0 || surface.mode.z > 1.0);
    return normalize(geometric * z + (tangent * n.x + bitangent * n.y) * gain);
}

fn load_scene_depth(pixel: vec2<i32>) -> f32 {
    let value = textureLoad(scene_depth, pixel, 0).rgb;
    if MEDIUM {
        return dot(value, vec3(16711680.0, 65280.0, 255.0)) / 16777215.0;
    }
    return value.r;
}

// What the scene depth and depth-normals passes write for a fragment they keep. A material
// with its own clipping calls these from its own entry points for those phases.
fn amper_depth_color(v: Fragment) -> vec4<f32> {
    let n = u32(round(clamp(v.clip.z, 0.0, 1.0) * 16777215.0));
    return vec4(vec3<f32>(vec3<u32>(n >> 16u, (n >> 8u) & 255u, n & 255u)) / 255.0, 1.0);
}

fn amper_normal_color(v: Fragment, front: bool) -> vec4<f32> {
    let n = normalize(select(-v.normal, v.normal, front));
    return vec4(n * 0.5 + 0.5, 1.0);
}

@fragment fn depth_color(v: Fragment) -> @location(0) vec4<f32> {
    if surface.params.x >= 0.0 && textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a < surface.params.x {
        discard;
    }
    return amper_depth_color(v);
}

@fragment fn depth_normals(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if surface.params.x >= 0.0 && textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a < surface.params.x {
        discard;
    }
    return amper_normal_color(v, front);
}

// `depth_normals` for a material that is never cut out: see `amper_opaque_forward`.
@fragment fn amper_opaque_normals(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return amper_normal_color(v, front);
}

@fragment fn capture_mask(v: Fragment) -> @location(0) vec4<f32> {
    if surface.params.x >= 0.0 && textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a < surface.params.x {
        discard;
    }
    return vec4(v.capture_class.rgb, 1.0);
}
