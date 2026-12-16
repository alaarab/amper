// UVs are relative to the logical page, including on frames where it grows.
const image_side = 2048.0;

fn image_coords(uv: vec2<f32>) -> vec2<f32> {
    return vec2(uv.x, uv.y * (image_side / f32(textureDimensions(images).y)));
}

struct Viewport {
    size: vec2<f32>,
    srgb: f32,
    image_pages: f32,
}

@group(0) @binding(0) var<uniform> viewport: Viewport;
@group(0) @binding(1) var glyphs: texture_2d_array<f32>;
@group(0) @binding(2) var images: texture_2d_array<f32>;
@group(0) @binding(3) var atlas_sampler: sampler;
@group(0) @binding(4) var target_image: texture_2d<f32>;
@group(1) @binding(0) var world_depth: texture_2d<f32>;
@group(1) @binding(1) var<uniform> depth_decode: vec4<f32>;

struct Instance {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) colour: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) uv: vec4<f32>,
    @location(5) parameters: vec4<f32>,
    @location(6) rotation: vec4<f32>,
    @location(7) mask_rect: vec4<f32>,
    @location(8) mask_x: vec4<f32>,
    @location(9) mask_y: vec4<f32>,
    @location(10) local_clip: vec4<f32>,
}

struct Raster {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) clip: vec4<f32>,
    @location(3) @interpolate(flat) colour: vec4<f32>,
    @location(4) @interpolate(flat) border: vec4<f32>,
    @location(5) @interpolate(flat) parameters: vec4<f32>,
    @location(6) @interpolate(flat) size: vec2<f32>,
    // The instance's `uv` as it is: a gradient's end colour.
    @location(7) @interpolate(flat) extra: vec4<f32>,
    @location(8) mask_uv: vec2<f32>,
    @location(9) @interpolate(flat) mask_rect: vec4<f32>,
    @location(10) @interpolate(flat) mask_page: f32,
    @location(11) local_clip_distance: vec4<f32>,
}

@vertex
fn vertex(instance: Instance, @builtin(vertex_index) index: u32) -> Raster {
    let corners = array(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0)
    );
    let corner = corners[index];
    var pixel = mix(instance.rect.xy, instance.rect.zw, corner);
    var local_clip_distance = vec4(1.0);
    if (any(instance.local_clip != vec4(0.0))) {
        local_clip_distance = vec4(pixel - instance.local_clip.xy, instance.local_clip.zw - pixel);
    }
    let r = instance.rotation;
    if (any(r != vec4(1.0, 0.0, 0.0, 0.0))) {
        pixel = r.xy * pixel.x + vec2(-r.y, r.x) * pixel.y + r.zw;
    }
    let clip = pixel / viewport.size * vec2(2.0, -2.0) + vec2(-1.0, 1.0);
    let screen = vec3(pixel, 1.0);
    let mask_uv = vec2(dot(instance.mask_x.xyz, screen), dot(instance.mask_y.xyz, screen));
    return Raster(vec4(clip, 0.0, 1.0), corner, mix(instance.uv.xy, instance.uv.zw, corner),
        instance.clip, instance.colour, instance.border, instance.parameters,
        instance.rect.zw - instance.rect.xy, instance.uv, mask_uv, instance.mask_rect,
        instance.mask_x.w, local_clip_distance);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(c / 12.92, pow((max(c, vec3(0.0)) + 0.055) / 1.055, vec3(2.4)), c > vec3(0.04045));
}

fn rounded_distance(in: Raster) -> f32 {
    let half_size = in.size * 0.5;
    let radius = min(in.parameters.y, min(half_size.x, half_size.y));
    let q = abs((in.local - 0.5) * in.size) - half_size + radius;
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn mask_coverage(in: Raster) -> f32 {
    if (in.mask_page == 0.0) {
        return 1.0;
    }
    if (in.mask_page < 0.0 || in.mask_page > viewport.image_pages ||
        any(in.mask_uv < vec2(0.0)) || any(in.mask_uv >= vec2(1.0))) {
        return 0.0;
    }
    let uv = mix(in.mask_rect.xy, in.mask_rect.zw, in.mask_uv);
    return textureSampleLevel(images, atlas_sampler, image_coords(uv), i32(in.mask_page) - 1, 0.0).a;
}

fn atlas_colour(in: Raster) -> vec4<f32> {
    // Sample before varying control flow for derivative portability on WebGL2.
    let dims = textureDimensions(glyphs);
    let glyph_scale = f32(dims.x) / f32(dims.y);
    let glyph_uv = vec2(in.uv.x, in.uv.y * glyph_scale);
    let mask = textureSample(glyphs, atlas_sampler, glyph_uv, i32(in.parameters.y)).r;
    let image_layer = min(in.parameters.y, max(0.0, viewport.image_pages - 1.0));
    var image_uv = in.uv;
    if (in.parameters.x == 3.0 && in.parameters.z > 0.0) {
        let native = (in.extra.zw - in.extra.xy) * image_side;
        image_uv = mix(in.extra.xy, in.extra.zw, fract(in.local * in.size / (native * in.parameters.z)));
    }
    if (in.parameters.x == 3.0 && in.parameters.z < 0.0) {
        image_uv = clamp(image_uv, vec2(-in.parameters.z, in.border.y), in.border.zw);
    }
    let image = textureSample(images, atlas_sampler, image_coords(image_uv), i32(image_layer));
    let smoothing = max(0.01, fwidth(mask));
    if (any(in.position.xy < in.clip.xy) || any(in.position.xy >= in.clip.zw)) {
        discard;
    }
    if (any(in.local_clip_distance.xy < vec2(0.0)) || any(in.local_clip_distance.zw <= vec2(0.0))) {
        discard;
    }
    var colour = in.colour;
    switch i32(in.parameters.x) {
        case 8, 9: {
            let step_uv = vec2(0.0, in.parameters.z * glyph_scale);
            let page = i32(in.parameters.y);
            let g = textureSampleLevel(glyphs, atlas_sampler, glyph_uv + step_uv, page, 0.0).r;
            let b = textureSampleLevel(glyphs, atlas_sampler, glyph_uv + 2.0 * step_uv, page, 0.0).r;
            if (in.parameters.x == 8.0) {
                let median = max(min(mask, g), min(max(mask, g), b));
                colour.a *= clamp((median - 0.5) * max(in.border.z, 1.0) + 0.5, 0.0, 1.0);
            } else {
                let a = textureSampleLevel(glyphs, atlas_sampler, glyph_uv + 3.0 * step_uv, page, 0.0).r;
                colour = vec4(mask, g, b, colour.a * a);
            }
        }
        case 1: { colour.a *= mask; }
        case 2: {
            let edge = 0.5 - in.border.x;
            let spread = smoothing + in.border.y;
            colour.a *= smoothstep(edge - spread, edge + spread, mask);
        }
        case 7: {
            let t = clamp(in.parameters.z + in.local.y * in.parameters.w, 0.0, 1.0);
            colour = mix(colour, in.border, t);
            colour.a *= mask;
        }
        case 6: {
            // The radius already includes the whole falloff. Keep the outside edge at zero.
            let radius = max(in.parameters.z, 0.00001);
            colour.a *= smoothstep(0.5 - radius, 0.5 + radius, mask);
        }
        case 3: {
            var texel = image;
            if (in.border.x > 0.0) {
                let median = max(min(image.r, image.g), min(max(image.r, image.g), image.b));
                texel = vec4(1.0, 1.0, 1.0, clamp((median - 0.5) * in.border.x + 0.5, 0.0, 1.0));
            }
            colour *= select(vec4(0.0), texel, in.parameters.y < viewport.image_pages);
        }
        case 4: {
            let p = (in.local - 0.5) * 2.0;
            let angle = fract(atan2(p.x + 0.000001, -p.y) / 6.2831853 + 1.0);
            colour.a *= (1.0 - smoothstep(0.94, 1.0, length(p))) * select(0.0, 1.0, angle < in.parameters.y);
        }
        default: {
            if (in.parameters.x >= 5.0) {
                // A linear gradient: the kind's fraction is its angle in turns, 0 running
                // up the quad and a quarter turn to the right, as CSS angles do.
                let angle = fract(in.parameters.x) * 6.2831853;
                let direction = vec2(sin(angle), -cos(angle));
                let span = abs(direction.x) * in.size.x + abs(direction.y) * in.size.y;
                let along = dot((in.local - 0.5) * in.size, direction) / max(span, 0.0001);
                colour = mix(colour, in.extra, clamp(along + 0.5, 0.0, 1.0));
            }
            let distance = rounded_distance(in);
            if (in.parameters.z > 0.0) {
                let inside = clamp(-distance - in.parameters.z + 0.5, 0.0, 1.0);
                let edge = vec4(mix(colour.rgb, in.border.rgb, in.border.a), max(colour.a, in.border.a));
                colour = mix(edge, colour, inside);
            }
            colour.a *= clamp(0.5 - distance, 0.0, 1.0);
        }
    }
    colour.a *= mask_coverage(in);
    return vec4(select(colour.rgb, to_linear(colour.rgb), viewport.srgb > 0.5), colour.a);
}

@fragment
fn fragment(in: Raster) -> @location(0) vec4<f32> {
    return atlas_colour(in);
}

@fragment
fn fragment_multiply(in: Raster) -> @location(0) vec4<f32> {
    let colour = atlas_colour(in);
    return vec4(colour.rgb * colour.a, colour.a);
}

// World UI only: the screen UI pipeline has no depth group to bind.
@fragment
fn fragment_world(in: Raster) -> @location(0) vec4<f32> {
    let colour = atlas_colour(in);
    if (in.parameters.w >= 0.0) {
        let size = vec2<i32>(textureDimensions(world_depth));
        var pixel = vec2<i32>(in.position.xy / viewport.size * vec2<f32>(size));
        let stored = textureLoad(world_depth, clamp(pixel, vec2<i32>(0), size - 1), 0).rgb;
        let scene_depth = dot(stored, depth_decode.xyz);
        // The renderer uses forward Z. Allow two RGB24 steps for depth quantization.
        if (in.parameters.w > scene_depth + 2.0 / 16777215.0) {
            discard;
        }
    }
    return colour;
}

@fragment
fn fragment_target(in: Raster) -> @location(0) vec4<f32> {
    let image = textureSample(target_image, atlas_sampler, in.uv);
    if (any(in.position.xy < in.clip.xy) || any(in.position.xy >= in.clip.zw)) {
        discard;
    }
    let coverage = select(1.0, clamp(0.5 - rounded_distance(in), 0.0, 1.0), in.parameters.y > 0.0);
    let tint = select(in.colour.rgb, to_linear(in.colour.rgb), viewport.srgb > 0.5);
    return image * vec4(tint, 1.0) * (coverage * in.colour.a * mask_coverage(in));
}
