@group(0) @binding(2) var shadow_atlas: texture_depth_2d;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;
@group(0) @binding(4) var history: texture_3d<f32>;
@group(0) @binding(5) var linear_sampler: sampler;
@group(0) @binding(6) var current: texture_storage_3d<rgba16float,write>;
@group(0) @binding(7) var integrated: texture_storage_3d<rgba16float,write>;

// One comparison per cascade keeps the surface blocker search out of the grid.
fn filter_cascade(uv: vec2<f32>, texel: vec2<f32>, min_uv: vec2<f32>, max_uv: vec2<f32>, z: f32, index: u32) -> f32 {
    return textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv, min_uv, max_uv), z);
}

fn density(p: vec3<f32>) -> f32 {
    var d = height_density(p.y);
    for (var i=0u; i<u32(fog.control.w); i++) {
        let v = fog.volumes[i];
        let q = abs(p-v.center_density.xyz)/v.extent_shape.xyz;
        let r = select(max(q.x,max(q.y,q.z)), length(q), v.extent_shape.w > 0.0);
        if r < 1.0 {
            let a = p*v.edge_noise.z;
            let noise = dot(sin(a+sin(a.yzx*1.71)),vec3(0.33333));
            d += v.center_density.w * smoothstep(0.0,v.edge_noise.x,1.0-r) * (1.0+noise*v.edge_noise.y);
        }
    }
    return min(d,100.0);
}

fn scatter(p: vec3<f32>, phase: f32) -> vec4<f32> {
    let d = density(p);
    var light = fog.ambient.rgb + frame.sun_color.rgb*(phase*shadow_visibility(p));
    for (var i=0u;i<frame.point_meta.x;i++) {
        let l = frame.point_geometry[i];
        let d2 = dot(l.xyz-p,l.xyz-p);
        let a = saturate(1.0-d2/max(l.w*l.w,0.000001));
        light += frame.point_color[i].rgb * spot_cone_weight(frame.cones[i], l.xyz-p, frame.cone_widths[i / 4u][i % 4u]) * (a*a/(1.0+d2));
    }
    return vec4(min(light,vec3(60000.0)),d);
}

fn history_weight(old: f32, current_density: f32) -> f32 {
    let change = abs(old-current_density)/max(0.001,max(old,current_density));
    return fog.control.y * (1.0-smoothstep(0.1,0.6,change));
}

fn slice_distance(index: f32, slices: f32) -> f32 {
    let t = index/slices;
    return fog.height.w*t*t;
}

fn reproject(p: vec3<f32>, value: vec4<f32>) -> vec4<f32> {
    let clip = fog.previous * vec4(p,1.0);
    if fog.control.y == 0.0 || clip.w <= 0.0 { return value; }
    let uv = clip.xy/clip.w * vec2(0.5,-0.5)+0.5;
    if any(uv<vec2(0.0)) || any(uv>vec2(1.0)) || clip.z < 0.0 || clip.z > clip.w { return value; }
    let r = distance(p,unproject(fog.previous_inverse,uv,0.0))/fog.height.w;
    if r > 1.0 { return value; }
    let old = textureSampleLevel(history,linear_sampler,vec3(uv,sqrt(r)),0.0);
    // Reject changed illumination independently of extinction. A moving
    // caster or a switched light can change radiance in uniform air.
    let scale = max(0.01,max(length(old.rgb),length(value.rgb)));
    let change = distance(old.rgb,value.rgb)/scale;
    let confidence = 1.0-smoothstep(0.1,0.55,change);
    return mix(value,old,history_weight(old.w,value.w)*confidence);
}

// One thread marches a column. History stores local coefficients, never
// the optical depth accumulated along the previous camera's ray.
@compute @workgroup_size(8,8)
fn march(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(current);
    if any(id.xy >= size.xy) { return; }
    let uv = (vec2<f32>(id.xy)+0.5)/vec2<f32>(size.xy);
    let start = unproject(frame.inverse_view_projection,uv,0.0);
    let ray = normalize(unproject(frame.inverse_view_projection,uv,0.5)-start);
    let mu = dot(ray,frame.sun_direction.xyz);
    let phase = fog.ambient.w*0.15*0.64/pow(max(0.16,1.36-1.2*mu),1.5);
    let jitter = select(0.5,fract(52.982*fract(dot(vec2<f32>(id.xy),vec2(0.06711056,0.00583715)))+fog.control.z),fog.control.y>0.0);
    var sum = vec3(0.0);
    var trans = 1.0;
    textureStore(integrated,id,vec4(0.0));
    let slices = f32(size.z);
    for (var i=0u;i<size.z;i++) {
        let a = slice_distance(f32(i),slices);
        let step_length = slice_distance(f32(i+1u),slices)-a;
        let cell = vec3(id.xy,i);
        let sample = scatter(start+ray*(a+jitter*step_length),phase);
        let center = slice_distance(f32(i)+0.5,slices);
        let value = reproject(start+ray*center,sample);
        textureStore(current,cell,value);
        let absorbed = 1.0-exp(-value.w*step_length);
        sum += trans*absorbed*value.rgb;
        trans *= 1.0-absorbed;
        textureStore(integrated,vec3(id.xy,i+1u),vec4(sum,1.0-trans));
    }
}
