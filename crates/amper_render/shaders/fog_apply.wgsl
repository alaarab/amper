@group(0) @binding(2) var depth_map: texture_2d<f32>;
@group(0) @binding(3) var volume: texture_3d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;

fn depth_at(uv: vec2<f32>) -> f32 {
    let size = textureDimensions(depth_map);
    let texel = textureLoad(depth_map,min(vec2<u32>(uv*vec2<f32>(size)),size-1u),0).rgb;
    return select(texel.r,dot(texel,vec3(16711680.0,65280.0,255.0))/16777215.0,fog.control.x>0.5);
}

@fragment fn resolve_grid(v: Screen) -> @location(0) vec4<f32> {
    let start = unproject(frame.inverse_view_projection,v.uv,0.0);
    let end = unproject(frame.inverse_view_projection,v.uv,depth_at(v.uv));
    let t = sqrt(saturate(distance(start,end)/fog.height.w));
    let n = f32(textureDimensions(volume).z);
    return textureSampleLevel(volume,linear_sampler,vec3(v.uv,(t*(n-1.0)+0.5)/n),0.0);
}

@fragment fn analytic(v: Screen) -> @location(0) vec4<f32> {
    let start = unproject(frame.inverse_view_projection,v.uv,0.0);
    let delta = unproject(frame.inverse_view_projection,v.uv,depth_at(v.uv))-start;
    let dist = min(length(delta),fog.height.w);
    let ray = delta/max(length(delta),1e-6);
    let dy = dist*ray.y;
    let average = mean_density(start.y,dy);
    let alpha = 1.0-exp(-max(average,0.0)*dist);
    let sun = frame.view_projection*vec4(frame.sun_direction.xyz,0.0);
    var shafts = 0.0;
    if sun.w > 0.0 && fog.ambient.w>0.0 {
        let center = sun.xy/sun.w*vec2(0.5,-0.5)+0.5;
        if all(center>=vec2(0.0)) && all(center<=vec2(1.0)) {
            let jitter = fract(52.982*fract(dot(v.position.xy,vec2(0.06711056,0.00583715))));
            for(var i=0u;i<32u;i++) {
                // Stratify along the ray and sample a small sun disc to soften
                // hard transitions where the ray grazes a silhouette.
                let t = (f32(i)+jitter)/32.0;
                let disk = vec2(fract(f32(i)*0.754878+jitter),fract(f32(i)*0.56984+jitter))-0.5;
                let uv = mix(v.uv,center,t)+disk*(t*12.0)/vec2<f32>(textureDimensions(depth_map));
                shafts += select(0.0,1.0-t,depth_at(saturate(uv))>=0.9999999);
            }
            shafts *= pow(saturate(dot(ray,frame.sun_direction.xyz)),12.0)/16.0;
        }
    }
    return vec4(alpha*(fog.ambient.rgb+frame.sun_color.rgb*(shafts*fog.ambient.w)),alpha);
}
