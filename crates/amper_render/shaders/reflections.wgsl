struct BoxProbe {
    center_lod: vec4<f32>,
    extent_blend: vec4<f32>,
}
struct Reflections {
    sky_strength: vec4<f32>,
    params: vec4<f32>, // roughness, count, thickness
    probes: array<BoxProbe,4>,
}
@group(0) @binding(0) var<uniform> settings: Reflections;
@group(0) @binding(2) var filtering: sampler;
@group(0) @binding(4) var first: texture_cube<f32>;
@group(0) @binding(5) var second: texture_cube<f32>;
@group(0) @binding(6) var third: texture_cube<f32>;
@group(0) @binding(7) var fourth: texture_cube<f32>;

fn environment(p: vec3<f32>, ray: vec3<f32>) -> vec3<f32> {
    var sum = vec3(0.0);
    var weight = 0.0;
    for (var i = 0; i < i32(settings.params.y); i++) {
        let probe = settings.probes[i];
        let local = p - probe.center_lod.xyz;
        let extent = probe.extent_blend.xyz;
        let edge = extent - abs(local);
        let inside = min(edge.x, min(edge.y, edge.z));
        if inside < 0.0 { continue; }
        let w = select(1.0, saturate(inside / max(probe.extent_blend.w, 1e-6)), probe.extent_blend.w > 0.0);
        // Intersect the outgoing face of each slab, ignoring parallel axes.
        let d = select(vec3(1e30), (extent - sign(ray)*local)/max(abs(ray),vec3(1e-8)), abs(ray)>vec3(1e-8));
        let direction = local + ray * min(d.x,min(d.y,d.z));
        let lod = settings.params.x * probe.center_lod.w;
        var color: vec3<f32>;
        switch i {
            case 0: { color = textureSampleLevel(first, filtering, direction, lod).rgb; }
            case 1: { color = textureSampleLevel(second, filtering, direction, lod).rgb; }
            case 2: { color = textureSampleLevel(third, filtering, direction, lod).rgb; }
            default: { color = textureSampleLevel(fourth, filtering, direction, lod).rgb; }
        }
        sum += color * w;
        weight += w;
    }
    return (sum + settings.sky_strength.xyz * saturate(1.0-weight)) / max(1.0,weight);
}

struct SurfaceRay {
    p: vec3<f32>,
    ray: vec3<f32>,
}
fn surface_ray(v: Screen) -> SurfaceRay {
    let dims = vec2<i32>(textureDimensions(depth));
    let pixel = depth_pixel(v.uv,dims);
    let z = depth_at(pixel);
    if z >= 1.0 { discard; }
    let p = pixel_world(pixel,dims,z);
    let dx = depth_tangent(pixel,vec2(1,0),dims,z,p);
    let dy = depth_tangent(pixel,vec2(0,1),dims,z,p);
    let n = cross(dy,dx);
    if dot(n,n) < 1e-24 { discard; }
    let incident = normalize(world_at(v.uv,0.75)-world_at(v.uv,0.25));
    return SurfaceRay(p,reflect(incident,normalize(n)));
}

fn probes_color(v: Screen) -> vec4<f32> {
    let r = surface_ray(v);
    return vec4(environment(r.p,r.ray)*settings.sky_strength.w,0.0);
}

@fragment fn probes(v: Screen) -> @location(0) vec4<f32> {
    return probes_color(v);
}
