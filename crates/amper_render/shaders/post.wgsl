struct Post {
    vignette: vec4<f32>,
    tint: vec4<f32>,
    exposure_lut: vec4<f32>,
    strength: f32,
    seed: u32,
    pattern: u32,
    automatic: u32,
    highlights: vec4<f32>,
}
@group(0) @binding(0) var color: texture_2d<f32>;
@group(0) @binding(1) var bilinear: sampler;
@group(0) @binding(2) var lut: texture_2d<f32>;
@group(0) @binding(3) var<uniform> post: Post;
@group(0) @binding(4) var bloom_color: texture_2d<f32>;

@group(0) @binding(5) var exposure_map: texture_2d<f32>;

// Narkowicz ACES filmic fit and the neutral AgX approximation (linear sRGB).
fn image_tonemap(rgb: vec3<f32>) -> vec3<f32> {
    let amount = post.highlights.z;
    if amount == 0.0 { return original_curve(rgb); }
    let c = max(rgb, vec3(0.0));
    let peak = max(c.r, max(c.g, c.b));
    // Identity through the knee. Match slope there and approach one asymptotically.
    let width = 0.4 * amount;
    let knee = 1.0 - width;
    let excess = max(peak - knee, 0.0);
    let mapped = min(peak, knee) + width * (excess / (width + excess));
    return c * (mapped / max(peak, 1e-10));
}

fn original_curve(rgb: vec3<f32>) -> vec3<f32> {
    if post.exposure_lut.w == 0.0 { return rgb; }
    let c = clamp(rgb, vec3(0.0), vec3(65504.0));
    if post.exposure_lut.w == 1.0 {
        return saturate(c * (2.51*c + 0.03) / (c * (2.43*c + 0.59) + 0.14));
    }
    let inset = mat3x3<f32>(
        vec3(0.84247906, 0.04232824, 0.04237565),
        vec3(0.07843360, 0.87846864, 0.07843360),
        vec3(0.07922375, 0.07916613, 0.87914297));
    let outset = mat3x3<f32>(
        vec3(1.196879, -0.05289685, -0.05297164),
        vec3(-0.09802088, 1.151903, -0.09804345),
        vec3(-0.09902974, -0.09896118, 1.1510737));
    let x = saturate((log2(max(inset*c, vec3(0.000001))) + 12.47393) / 16.5);
    let x2 = x*x;
    let x4 = x2*x2;
    let y = 15.5*x4*x2 - 40.14*x4*x + 31.96*x4 - 6.868*x2*x
        + 0.4298*x2 + 0.1191*x - 0.00232;
    return pow(saturate(outset*y), vec3(2.2));
}

fn linear_to_logc(x: vec3<f32>) -> vec3<f32> {
    return 0.244161 * log2(5.555556 * max(x, vec3(0.0)) + 0.047996) / log2(10.0) + 0.386036;
}

fn grade_lut(linear: vec3<f32>) -> vec3<f32> {
    let n = post.exposure_lut.y;
    let cell = clamp(linear_to_logc(linear), vec3(0.0), vec3(1.0)) * (n - 1.0);
    let slice = floor(cell.z);
    let uv = (cell.xy + 0.5 + vec2(slice * n, 0.0)) / vec2(n*n, n);
    let offset = vec2(select(1.0 / n, 0.0, slice >= n - 1.0), 0.0);
    return mix(textureSampleLevel(lut, bilinear, uv, 0.0).rgb,
        textureSampleLevel(lut, bilinear, uv + offset, 0.0).rgb, fract(cell.z));
}

fn post_color(src: vec3<f32>, bloom: vec3<f32>, uv: vec2<f32>, gain: f32) -> vec3<f32> {
    let strength = saturate(post.exposure_lut.z);
    let combined = select(mix(src, bloom, strength), src + bloom * strength, post.tint.w > 0.5);
    if MEDIUM {
        return game_grade(image_tonemap(combined * gain), uv);
    }
    let d = abs(uv - post.vignette.xy) * post.vignette.z;
    let f = pow(clamp(1.0 - dot(d, d), 0.0, 1.0), post.vignette.w);
    let linear = combined * mix(post.tint.rgb, vec3(1.0), f) * gain;
    if post.exposure_lut.y > 1.0 {
        return image_tonemap(grade_lut(linear));
    }
    return image_tonemap(linear);
}

fn scene_at(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(color, bilinear, uv, 0.0).rgb;
}

// Linear brightness. Halfway between two texels it is exactly their mean.
fn light_at(uv: vec2<f32>) -> f32 {
    return max(dot(scene_at(uv), vec3(0.2126, 0.7152, 0.0722)), 0.0) * post.exposure_lut.x;
}

// Perceived brightness from zero to one, for display values and for unbounded light alike.
fn perceived(light: f32) -> f32 {
    return sqrt(light / (1.0 + light));
}

// Find the edge that crosses this pixel, walk along it to both ends and shift the lookup
// across it by the share of the pixel that belongs to the other side.
//
// The scene can be smaller than the output. The search then starts at the centre of the
// nearest scene texel, where steps in the picture are exact, and the shift moves the lookup.
fn smooth_scene(at: vec2<f32>) -> vec3<f32> {
    let dims = vec2<f32>(textureDimensions(color));
    let texel = 1.0 / dims;
    let uv = (floor(at * dims) + 0.5) * texel;
    let light = light_at(uv);
    // North, south, west, east.
    let beside = vec4(light_at(uv - vec2(0.0, texel.y)), light_at(uv + vec2(0.0, texel.y)),
        light_at(uv - vec2(texel.x, 0.0)), light_at(uv + vec2(texel.x, 0.0)));
    let m = perceived(light);
    let n = perceived(beside.x);
    let s = perceived(beside.y);
    let w = perceived(beside.z);
    let e = perceived(beside.w);
    let high = max(m, max(max(n, s), max(w, e)));
    let low = min(m, min(min(n, s), min(w, e)));
    let range = high - low;
    if range < max(0.03, 0.1 * high) { return scene_at(at); }
    let nw = perceived(light_at(uv - texel));
    let se = perceived(light_at(uv + texel));
    let ne = perceived(light_at(uv + vec2(texel.x, -texel.y)));
    let sw = perceived(light_at(uv + vec2(-texel.x, texel.y)));
    let rows = abs(nw + sw - 2.0 * w) + 2.0 * abs(n + s - 2.0 * m) + abs(ne + se - 2.0 * e);
    let columns = abs(nw + ne - 2.0 * n) + 2.0 * abs(w + e - 2.0 * m) + abs(sw + se - 2.0 * s);
    let level = rows >= columns;
    let toward_before = select(abs(w - m) >= abs(e - m), abs(n - m) >= abs(s - m), level);
    let other = select(select(beside.w, beside.z, toward_before),
        select(beside.y, beside.x, toward_before), level);
    let across = select(vec2(texel.x, 0.0), vec2(0.0, texel.y), level)
        * select(1.0, -1.0, toward_before);
    let along = select(vec2(0.0, texel.y), vec2(texel.x, 0.0), level);
    // Between the two rows an even edge keeps the mean of both sides. It ends where that changes.
    let middle = 0.5 * (light + other);
    let change = 0.25 * abs(light - other);
    let origin = uv + 0.5 * across;
    // Whole texels near the pixel, longer strides towards the ends of flat edges.
    var strides = array<f32, 8>(1.0, 1.0, 1.0, 1.0, 1.5, 2.0, 4.0, 8.0);
    var reach = vec2(0.0);
    var ends = vec2(0.0);
    for (var side = 0; side < 2; side++) {
        let step = along * select(1.0, -1.0, side == 0);
        var walked = 0.0;
        var difference = 0.0;
        for (var i = 0; i < EDGE_STEPS; i++) {
            walked += strides[i];
            difference = light_at(origin + step * walked) - middle;
            if abs(difference) >= change { break; }
        }
        // The step lies half a texel before the first one that differs.
        reach[side] = walked - 0.5;
        ends[side] = difference;
    }
    let nearest = select(1, 0, reach.x < reach.y);
    // Only the end where the edge turns away from this pixel's side takes a share.
    let turns = (ends[nearest] < 0.0) != (light - middle < 0.0);
    let share = select(0.0, 0.5 - reach[nearest] / (reach.x + reach.y), turns);
    // A detail smaller than a pixel has no edge to follow. Blend it with its surroundings.
    let around = (2.0 * (n + s + w + e) + nw + ne + sw + se) / 12.0;
    let speck = smoothstep(0.0, 1.0, saturate(abs(around - m) / range));
    return scene_at(at + across * max(share, 0.6 * speck * speck));
}

// Triangular noise, one step to either side, added to the value that gets rounded. The
// pattern holds still. It shrinks next to black and white so that both stay exact.
fn dithered(rgb: vec3<f32>, position: vec2<f32>) -> vec3<f32> {
    if !DITHER { return rgb; }
    let pixel = vec2<u32>(position);
    let first = grain_hash(pixel.x | (pixel.y << 16u));
    let second = first * 0x9e3779b9u;
    let noise = (vec3<f32>((vec3(first) >> vec3(0u, 10u, 20u)) & vec3(1023u))
        + vec3<f32>((vec3(second) >> vec3(2u, 12u, 22u)) & vec3(1023u))) / 1023.0 - 1.0;
    let value = saturate(rgb);
    if !OUTPUT_ENCODES {
        return value + noise * min(min(value, 1.0 - value), vec3(1.0 / 255.0));
    }
    // The square root stands in for the sRGB curve. Its slope turns a step into linear light.
    let coded = sqrt(value);
    return value + 2.0 * coded * noise * min(min(coded, 1.0 - coded), vec3(1.0 / 255.0));
}

fn graded_scene(v: Screen) -> vec4<f32> {
    var src: vec3<f32>;
    if SMOOTH_EDGES {
        src = smooth_scene(v.uv);
    } else {
        src = textureSample(color, bilinear, v.uv).rgb;
    }
    var gain = post.exposure_lut.x;
    var metered = 0.0;
    if post.automatic != 0u {
        let packed = textureLoad(exposure_map, vec2(0), 0);
        let ev = decode_ev(packed);
        metered = ev;
    }
    gain *= exp2(clamp(metered, post.highlights.x, post.highlights.y));
    var bloom = src;
    if post.exposure_lut.z > 0.0 { bloom = textureSampleLevel(bloom_color, bilinear, v.uv, 0.0).rgb; }
    return vec4(post_color(src, bloom, v.uv, gain), 1.0);
}

@fragment fn present(v: Screen) -> @location(0) vec4<f32> {
    return vec4(dithered(graded_scene(v).rgb, v.position.xy), 1.0);
}

fn grain_hash(value: u32) -> u32 {
    var h = value;
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    return h ^ (h >> 16u);
}

@fragment fn present_grain(v: Screen) -> @location(0) vec4<f32> {
    let rgb = graded_scene(v).rgb;
    let pixel = vec2<u32>(v.position.xy);
    let key = grain_hash(post.seed + post.pattern * 0x9e3779b9u);
    let bits = grain_hash((pixel.x | (pixel.y << 16u)) ^ key);
    let noise = f32(bits >> 16u) / 65535.0 - 0.5;
    let luma = saturate(dot(rgb, vec3(0.2126, 0.7152, 0.0722)));
    let weight = 4.0 * luma * (1.0 - luma);
    return vec4(dithered(rgb + vec3(noise * post.strength * 0.2 * weight), v.position.xy), 1.0);
}

@fragment fn present_target(v: Screen) -> @location(0) vec4<f32> {
    let src = textureSample(color, bilinear, v.uv);
    let alpha = 1.0 - src.a;
    let straight = src.rgb / max(alpha, 0.00001);
    // Targets have no bloom pyramid. Use the neutral input for each blend mode.
    let bloom = select(straight, vec3(0.0), post.tint.w > 0.5);
    let graded = post_color(straight, bloom, v.uv, post.exposure_lut.x);
    return vec4(clamp(graded, vec3(0.0), vec3(1.0)) * alpha, alpha);
}
