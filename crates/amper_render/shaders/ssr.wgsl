@group(0) @binding(8) var hierarchy: texture_2d<f32>;
@group(0) @binding(9) var opaque: texture_2d<f32>;

var<private> receiver_roughness: f32;

// Tent filter over contiguous texels in the projected cone. Fractional
// weights grow continuously with distance. Mirrors only fetch the center.
fn cone_color(cell: vec2<i32>, travel: f32) -> vec3<f32> {
    let center = textureLoad(opaque,cell,0).rgb;
    let radius = min(3.0, travel * receiver_roughness * receiver_roughness * 0.5);
    if radius < 0.01 { return center; }
    let limit = vec2<i32>(textureDimensions(opaque))-1;
    let reach = i32(ceil(radius));
    var sum = center;
    var weight = 1.0;
    for (var y = -reach; y <= reach; y++) {
        for (var x = -reach; x <= reach; x++) {
            if x == 0 && y == 0 { continue; }
            let tap = clamp(cell + vec2(x,y),vec2(0),limit);
            let w = 1.0 - abs(vec2<f32>(f32(x),f32(y))) / (radius+1.0);
            sum += textureLoad(opaque,tap,0).rgb * w.x*w.y;
            weight += w.x*w.y;
        }
    }
    return sum/weight;
}

// March the projected line in UV and device depth. Skip a whole cell only
// when both ends of its segment lie in front of the nearest occluder.
fn trace(r: SurfaceRay) -> vec4<f32> {
    if receiver_roughness >= 0.999 { return vec4(0.0); }
    let clip = effects.view_projection * vec4(r.p,1.0);
    let delta = effects.view_projection * vec4(r.ray,0.0);
    let ndc = clip.xyz / clip.w;
    let scale = vec3(0.5,-0.5,1.0);
    let origin = ndc*scale + vec3(0.5,0.5,0.0);
    let dir = (delta.xyz - ndc*delta.w)*scale;
    let size = vec2<f32>(textureDimensions(hierarchy));
    let speed = max(abs(dir.x)*size.x,abs(dir.y)*size.y);
    if speed < 1e-6 { return vec4(0.0); }
    let step = dir/speed;
    var t = 1.5;
    var level = 0;
    let last = min(6,i32(textureNumLevels(hierarchy))-1);
    for (var i = 0; i < 80; i++) {
        let pos = origin + t*step;
        if any(pos <= vec3(0.0)) || any(pos >= vec3(1.0)) { break; }
        // Derive mip sizes per ray. Adjacent fragments can be at different levels.
        let dims = vec2<f32>(max(vec2(1u), vec2<u32>(size) >> vec2(u32(level))));
        let cell = floor(pos.xy*dims);
        let boundary = (cell + select(vec2(0.0),vec2(1.0),step.xy>vec2(0.0)))/dims;
        let advance = select(vec2(1e30),abs(boundary-pos.xy)/max(abs(step.xy),vec2(1e-10)),abs(step.xy)>vec2(1e-10));
        let dt = min(advance.x,advance.y);
        let z = textureLoad(hierarchy,vec2<i32>(cell),level).r;
        if max(pos.z,pos.z+step.z*dt) >= z && z < 1.0 {
            if level > 0 { level--; continue; }
            let surface = world_at(pos.xy,z);
            let closest = max(z,min(pos.z,pos.z+step.z*dt));
            let gap = distance(surface,world_at(pos.xy,closest));
            if gap <= settings.params.z && dot(surface-r.p,r.ray)>0.0 {
                let edge = min(pos.xy,1.0-pos.xy);
                return vec4(cone_color(vec2<i32>(cell), t),saturate(15.0*min(edge.x,edge.y)));
            }
        }
        t += dt + 0.001;
        level = min(last,level+1);
    }
    return vec4(0.0);
}
fn screen_reflections_color(v: Screen) -> vec4<f32> {
    let r = surface_ray(v);
    let tag = receiver_tag(vec2<i32>(v.position.xy));
    receiver_roughness = select(saturate(tag * (255.0/254.0)),settings.params.x,tag > 0.998);
    let hit = trace(r);
    let color = mix(environment(r.p,r.ray),hit.rgb,hit.a*(1.0-receiver_roughness));
    return vec4(color*settings.sky_strength.w,1.0);
}

@fragment fn screen_reflections(v: Screen) -> @location(0) vec4<f32> {
    return screen_reflections_color(v);
}
