struct Scene {
    inverse: array<mat4x4f, 2>,
    spheres: array<vec4f, 3>,
}
@group(0) @binding(0) var<uniform> scene: Scene;
struct Ray {
    @builtin(position) clip: vec4f,
    @location(0) origin: vec3f,
    @location(1) direction: vec3f,
}
@vertex fn vertex(@builtin(vertex_index) vertex_id: u32,
                  @builtin(instance_index) eye: u32) -> Ray {
    let pos = vec2f(f32(vertex_id & 1u), f32(vertex_id >> 1u)) * 4.0 - 1.0;
    let near = scene.inverse[eye] * vec4f(pos, 0.0, 1.0);
    let far = scene.inverse[eye] * vec4f(pos, 0.9, 1.0);
    let origin = near.xyz / near.w;
    return Ray(vec4f(pos, 0.0, 1.0), origin, far.xyz / far.w - origin);
}

@fragment fn fragment(ray: Ray) -> @location(0) vec4f {
    let dir = normalize(ray.direction);
    let light = normalize(vec3f(-0.6, 1, 0.45));
    let sky = mix(vec3f(0.36,0.57,0.7), vec3f(0.04,0.12,0.29), smoothstep(0,0.8,dir.y));
    var color = sky;
    var depth = 1000.0;
    if dir.y < -0.001 {
        depth = -ray.origin.y / dir.y;
        let p = (ray.origin + depth * dir).xz;
        let grid = abs(fract(p * 2.0 + 0.5) - 0.5);
        let lines = 1.0 - smoothstep(0.0,0.008 + depth*0.002,min(grid.x,grid.y));
        let shadow = distance(p,scene.spheres[0].xz);
        let floor_color = mix(vec3f(0.025,0.063,0.11),vec3f(0.07,0.28,0.34),lines);
        color = mix(floor_color * (0.45 + 0.55*smoothstep(0,0.24,shadow)),sky,smoothstep(2,12,depth));
    }
    let colors = array(vec3f(1,0.23,0.045), vec3f(0.04,0.78,0.91),vec3f(0.62,0.28,1));
    for (var i=0; i<3; i++) {
        let sphere = scene.spheres[i];
        let offset = ray.origin - sphere.xyz;
        let b = dot(dir,offset);
        let h = b*b - dot(offset,offset) + sphere.w*sphere.w;
        if h > 0.0 && sphere.w > 0.0 {
            let t = -b - sqrt(h);
            if t > 0 && t < depth {
                depth = t;
                let n = normalize(offset + t*dir);
                let rim = pow(1.0 - max(dot(-dir,n),0.0),3.0);
                let gloss = pow(max(dot(reflect(dir,n),light),0.0),45.0);
                color = colors[i]*(0.18 + max(dot(n,light),0.0)) + vec3f(gloss) + sky*rim;
                if i==0 && abs(n.y)<0.04 { color = vec3f(1.0,0.8,0.36); }
            }
        }
    }
    return vec4f(color,1);
}
