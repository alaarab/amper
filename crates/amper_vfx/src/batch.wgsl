diagnostic(off, derivative_uniformity);

struct Frame {
    view_projection: mat4x4<f32>,
    inverse_view_projection: mat4x4<f32>,
    // Internal render width, height, encoded-depth flag.
    screen: vec4<f32>,
    game: array<vec4<f32>, 16>,
    particles: vec4<f32>,
    sun: vec4<f32>,
    sunlight: vec4<f32>,
    positions: array<vec4<f32>,32>,
    colors: array<vec4<f32>,32>,
    cones: array<vec4<f32>,32>,
}
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var scene_depth: texture_2d<f32>;
@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;

struct Quad {
    @location(0) origin: vec4<f32>,
    @location(1) right: vec4<f32>,
    @location(2) up: vec4<f32>,
    @location(3) tint: vec4<f32>,
    @location(4) uv_rect: vec4<f32>,
    @location(5) shape: vec4<f32>,
    @location(6) data: vec4<f32>,
    @location(7) bounds: vec4<f32>,
    @location(8) timing: vec4<u32>,
}
struct Fragment {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) origin: vec4<f32>,
    @location(2) @interpolate(flat) right: vec3<f32>,
    @location(3) @interpolate(flat) up: vec3<f32>,
    @location(4) @interpolate(flat) tint: vec4<f32>,
    @location(5) @interpolate(flat) uv_rect: vec4<f32>,
    @location(6) @interpolate(flat) shape: vec4<f32>,
    @location(7) @interpolate(flat) data: vec4<f32>,
    @location(9) @interpolate(flat) particle: f32,
    @location(8) @interpolate(flat) timing: vec4<u32>,
}

@vertex fn vertex(q: Quad, @builtin(vertex_index) index: u32) -> Fragment {
    let x = f32(index == 1u || index == 2u || index == 4u);
    let y = f32(index == 2u || index == 4u || index == 5u);
    // Two triangles: (0,0) (1,0) (1,1), (0,0) (1,1) (0,1).
    let uv = vec2(x, y);
    let xy = uv * 2.0 - 1.0;
    var clip = frame.view_projection * vec4(q.origin.xyz + xy.x * q.right.xyz - xy.y * q.up.xyz, 1.0);
    if q.origin.w <= 0.0 && q.bounds.w == 1.0 {
        clip = frame.view_projection * vec4(q.origin.xyz + xy.x * q.right.xyz - xy.y * (q.up.xyz + xy.x * q.bounds.xyz), 1.0);
    }
    if q.origin.w > 0.0 {
        clip = vec4(mix(q.bounds.xy, q.bounds.zw, uv), 0.0, 1.0);
    }
    return Fragment(clip, uv, q.origin, q.right.xyz, q.up.xyz, q.tint, q.uv_rect, q.shape, q.data, q.right.w, q.timing);
}

fn recipe_age(v: Fragment) -> f32 { return bitcast<f32>(v.timing.x); }
fn recipe_progress(v: Fragment) -> f32 { return bitcast<f32>(v.timing.y); }
fn recipe_seed(v: Fragment) -> u32 { return v.timing.z; }

fn local_uv(v: Fragment) -> vec2<f32> {
    if v.origin.w <= 0.0 {
        return v.uv;
    }
    let depth_texel = textureLoad(scene_depth, vec2<i32>(v.clip.xy), 0).rgb;
    let depth = select(depth_texel.r, dot(depth_texel, vec3(16711680.0, 65280.0, 255.0)) / 16777215.0, frame.screen.z > 0.5);
    if depth >= 0.9999999 { discard; }
    let ndc = v.clip.xy / frame.screen.xy * vec2(2.0, -2.0) + vec2(-1.0, 1.0);
    let p = frame.inverse_view_projection * vec4(ndc, depth, 1.0);
    let delta = p.xyz / p.w - v.origin.xyz;
    if abs(delta.y) > v.origin.w { discard; }
    let uv = vec2(dot(v.right, delta) / dot(v.right, v.right),
                  -dot(v.up, delta) / dot(v.up, v.up)) * 0.5 + 0.5;
    if any(uv < vec2(0.0)) || any(uv > vec2(1.0)) { discard; }
    return uv;
}

fn atlas_sample(v: Fragment, uv: vec2<f32>) -> vec4<f32> {
    let coord = mix(v.uv_rect.xy, v.uv_rect.zw, uv);
    return textureSampleLevel(image, image_sampler, coord, 0.0);
}

fn sd_box(p: vec2<f32>, b: vec2<f32>) -> f32 {
    let q = abs(p) - b;
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0);
}

fn sd_cone(p: vec2<f32>, angle: f32, radius: f32) -> f32 {
    let q = vec2(abs(p.x), p.y);
    let arm = vec2(sin(angle), cos(angle));
    let edge = q - arm * clamp(dot(q, arm), 0.0, radius);
    return max(length(q) - radius, length(edge) * sign(q.x * arm.y - q.y * arm.x));
}

fn indicator(v: Fragment, p: vec2<f32>) -> vec4<f32> {
    // Shape 10–15: circle, ring, cone, line, dash, rect. All distances are in metres.
    let kind = i32(v.shape.x);
    let size = vec2(length(v.right), length(v.up));
    let m = p * size;
    let radius = v.shape.y;
    let outline = v.shape.w;
    var dist: f32;
    var progress = length(m) / max(radius, 1e-20);
    switch kind {
        case 10: { dist = length(m) - radius; }
        case 11: {
            let outer = length(m) - radius;
            dist = max(outer, -outer - v.shape.z);
            progress = (atan2(m.x, m.y) + 3.14159265) / 6.2831853;
        }
        case 12: { dist = sd_cone(m, v.shape.z, radius); }
        default: {
            let w = v.shape.z;
            let y = m.y + 0.5 * radius;
            dist = sd_box(m, vec2(w, 0.5 * radius));
            if kind == 13 {
                let cap = min(w, radius * 0.5);
                dist = length(vec2(m.x, max(abs(m.y) - (radius * 0.5 - cap), 0.0))) - cap;
            } else if kind == 14 {
                let head = min(2.0 * w, radius * 0.5);
                let taper = (radius - y) / head;
                dist = min(sd_box(vec2(m.x, y - (radius - head) * 0.5), vec2(w * 0.52, (radius - head) * 0.5)),
                           max(abs(m.x) - w * taper, max(radius - head - y, y - radius)));
            }
            progress = y / max(radius, 1e-20);
        }
    }
    let aa = max(fwidth(dist), 0.002);
    let inside = 1.0 - smoothstep(-aa, aa, dist);
    if v.uv_rect.x == 1.0 {
        // The leading front stays behind the tip until the hit tick.
        let swept = v.data.x >= 1.0 || (v.data.x > 0.0 && progress < v.data.x);
        let wash = select(0.18, v.uv_rect.y, swept);
        let stroke = 1.0 - smoothstep(outline - aa, outline + aa, abs(dist));
        let border = 1.0 - smoothstep(2.0 * outline - aa, 2.0 * outline + aa, abs(dist));
        let alpha = max(inside * wash, border) * v.tint.a;
        let base = mix(v.tint.rgb, vec3(v.uv_rect.z), border);
        return vec4(mix(base, v.data.yzw, stroke) * alpha, alpha);
    }
    let edge = inside * smoothstep(-outline - aa, -outline + aa, dist);
    let keyline = inside * smoothstep(-outline * 0.35 - aa, -outline * 0.35 + aa, dist);
    let fill = 1.0 - smoothstep(v.data.x - aa, v.data.x + aa, progress);
    let alpha = max(edge * 0.90, inside * (0.07 + fill * 0.26)) * v.tint.a;
    return vec4(mix(v.tint.rgb, min(v.tint.rgb + vec3(0.6), vec3(1.0)), keyline) * alpha, alpha);
}

fn base_color(v: Fragment) -> vec4<f32> {
    let uv = local_uv(v);
    let p = uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0);
    let r = length(p);
    let kind = i32(v.shape.x);
    if kind >= 10 && kind <= 15 {
        return indicator(v, p);
    }
    if kind == 0 {
        let texel = atlas_sample(v, uv);
        let alpha = texel.a * v.tint.a;
        let coverage = select(alpha, v.tint.a, v.shape.z > 0.5);
        return vec4(texel.rgb * v.tint.rgb * (v.shape.y * coverage), select(alpha, 0.0, v.shape.w > 0.5));
    }
    var coverage = 0.0;
    switch kind {
        case 1: { coverage = pow(max(1.0 - r, 0.0), 2.0) + 0.45 * (1.0 - smoothstep(0.14, 0.36, r)); }
        case 2: { coverage = 1.0 - smoothstep(0.06, 0.19, abs(r - 0.72)); }
        case 3: { coverage = (1.0 - smoothstep(0.1, 0.85, abs(p.y))) * max(1.0 - abs(p.x), 0.0); }
        case 4: { coverage = pow(max(1.0 - r, 0.0), 1.3) * (0.7 + 0.3 * cos(p.x * 7.0 + p.y * 9.0)); }
        case 5: { coverage = 1.0 - smoothstep(0.72, 1.0, abs(p.x) + abs(p.y)); }
        case 6: { coverage = (1.0 - smoothstep(0.75, 1.0, abs(p.y))) * max(1.0 - abs(p.y), 0.0); }
        case 7: {
            let a = atan2(p.y, p.x);
            let rune = smoothstep(0.3, 0.7, cos(a * 12.0 + v.data.x)) * (1.0 - smoothstep(0.02, 0.1, abs(r - 0.64)));
            coverage = max(1.0 - smoothstep(0.02, 0.08, abs(r - 0.81)), rune);
        }
        case 8: { coverage = max(1.0 - smoothstep(0.015, 0.11, abs(p.x)), 1.0 - smoothstep(0.015, 0.11, abs(p.y))) * max(1.0 - r, 0.0); }
        default: { coverage = 1.0 - smoothstep(0.6, 1.0, r); }
    }
    let alpha = coverage * v.tint.a;
    return vec4(v.tint.rgb * alpha, select(alpha, 0.0, v.shape.w > 0.5));
}

fn shade_builtin(v: Fragment) -> vec4<f32> {
    var color = base_color(v);
    let settings = frame.particles;
    if v.particle == 0.0 || (settings.x == 0.0 && settings.z == 0.0) { return color; }
    let xy = v.uv * vec2(2.0,-2.0) + vec2(-1.0,1.0);
    let world = v.origin.xyz + v.right * xy.x + v.up * xy.y;
    if settings.z > 0.0 {
        let texel = textureLoad(scene_depth, vec2<i32>(v.clip.xy), 0).rgb;
        let d = select(texel.r, dot(texel, vec3(16711680.0,65280.0,255.0))/16777215.0, frame.screen.z > 0.5);
        if d < 1.0 {
            let ndc = v.clip.xy / frame.screen.xy * vec2(2.0,-2.0) + vec2(-1.0,1.0);
            let p = frame.inverse_view_projection * vec4(ndc,d,1.0);
            color *= select(0.0,saturate(distance(p.xyz/p.w,world)*settings.z), d > v.clip.z);
        }
    }
    if settings.x > 0.0 {
        var n = normalize(cross(v.right,v.up));
        if settings.y > 0.0 {
            n = normalize(normalize(v.right)*xy.x + normalize(v.up)*xy.y + n*sqrt(saturate(1.0-dot(xy,xy))));
        }
        var light = vec3(0.12) + frame.sunlight.rgb * saturate(dot(n,frame.sun.xyz));
        for(var i=0u;i<u32(settings.w);i++){
            let delta = frame.positions[i].xyz-world;
            let r = max(0.0001,length(delta));
            let a = saturate(1.0-r*r/max(frame.positions[i].w*frame.positions[i].w,0.000001));
            let cone = frame.cones[i];
            var weight = 1.0;
            if any(cone.xyz != vec3(0.0)) {
                let cosine = -dot(cone.xyz, delta) / r;
                weight = smoothstep(cone.w, cone.w + max(1e-7, frame.colors[i].w), cosine);
            }
            light += frame.colors[i].rgb * (weight*a*a*saturate(dot(n,delta/r))/(1.0+r*r));
        }
        color = vec4(color.rgb*light,color.a);
    }
    return color;
}

@fragment fn builtin_fragment(v: Fragment) -> @location(0) vec4<f32> {
    return shade_builtin(v);
}

fn coverage_mask(shaded: vec4<f32>) -> vec4<f32> {
    if !any(shaded > vec4(0.0)) { discard; }
    return vec4(0.0, 1.0, 0.0, 1.0);
}

@fragment fn builtin_coverage(v: Fragment) -> @location(0) vec4<f32> {
    return coverage_mask(shade_builtin(v));
}
