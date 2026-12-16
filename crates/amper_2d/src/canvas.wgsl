struct Frame {
    size_counts: vec4f,
    ambient: vec4f,
    lights: array<vec4f, 32>,
    edges: array<vec4f, 128>,
    indices: array<vec4f, 512>,
}
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var normals: texture_2d<f32>;
@group(0) @binding(3) var filtering: sampler;

struct Varying {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
    @location(1) bounds: vec4f,
    @location(2) tint: vec4f,
    @location(3) basis: vec4f,
}
@vertex fn vertex(@builtin(vertex_index) i: u32, @location(0) top: vec4f,
    @location(1) bottom: vec4f, @location(2) region: vec4f,
    @location(3) tint: vec4f, @location(4) basis: vec4f) -> Varying {
    let row = select(top, bottom, i >= 2u);
    let p = select(row.xy, row.zw, (i & 1u) != 0u);
    let end = region.xy + region.zw;
    var out: Varying;
    out.position = vec4f(p / frame.size_counts.xy * vec2f(2,-2) + vec2f(-1,1), 0, 1);
    out.uv = region.xy + region.zw * vec2f(f32(i & 1u), f32(i >> 1u));
    out.bounds = vec4f(min(region.xy,end), max(region.xy,end));
    out.tint = tint;
    out.basis = basis;
    return out;
}
fn det(a: vec2f, b: vec2f) -> f32 { return a.x*b.y-a.y*b.x; }
fn blocked(a: vec2f, ray: vec2f, light: u32) -> bool {
    for (var i=0u; i<u32(frame.lights[light*2u+1u].w); i++) {
        let index = u32(frame.indices[light*32u+i/4u][i%4u]);
        let edge = frame.edges[index];
        let side = edge.zw - edge.xy;
        let d = det(ray, side);
        if (abs(d) < 0.00001) { continue; }
        let t = det(edge.xy-a,side)/d;
        let u = det(edge.xy-a,ray)/d;
        if (t>0.0 && t<1.0 && u>=0.0 && u<=1.0) { return true; }
    }
    return false;
}
@fragment fn fragment(v: Varying) -> @location(0) vec4f {
    var color = v.tint;
    var n = vec3f(0,0,1);
    if (v.bounds.z > v.bounds.x) {
        let uv = clamp(v.uv,v.bounds.xy+0.5,v.bounds.zw-0.5)/vec2f(textureDimensions(atlas));
        color *= textureSampleLevel(atlas,filtering,uv,0.0);
        if (any(v.basis != vec4f(0))) {
            let m = textureSampleLevel(normals,filtering,uv,0.0).xyz*2.0-1.0;
            n = normalize(vec3f(v.basis.xy*m.x + v.basis.zw*m.y,m.z));
        }
    }
    if (color.a <= 0.0) { discard; }
    var light = frame.ambient.xyz;
    for (var i=0u; i<u32(frame.size_counts.z); i++) {
        let l = frame.lights[2u*i];
        let ray = l.xy-v.position.xy;
        let r = length(ray);
        if (r>=l.z || blocked(v.position.xy,ray,i)) { continue; }
        let diffuse = max(dot(n,normalize(vec3f(ray,max(l.w,0.001)))),0.0);
        light += frame.lights[2u*i+1u].xyz * diffuse * (1.0-r/l.z);
    }
    return vec4f(color.rgb*light,color.a);
}
