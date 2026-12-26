// `Environment`, `wave_phase` and `wind_phase` come from the file put before this one.
const detail = 2;
@group(0) @binding(0) var<uniform> env: Environment;
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var depth: texture_2d<f32>;

struct Input {
    @location(0) p: vec3f,
    @location(1) x: vec4f,
    @location(2) y: vec4f,
    @location(3) z: vec4f,
    @location(4) colour: vec4f,
    @location(5) custom: vec4f,
}
struct Output {
    @builtin(position) clip: vec4f,
    @location(0) colour: vec4f,
    @location(1) world: vec3f,
    @location(2) shore: f32,
}
fn world(i: Input) -> vec3f {
    let p = vec4f(i.p, 1);
    return vec3f(dot(i.x,p),dot(i.y,p),dot(i.z,p));
}
fn output(i: Input, p: vec3f) -> Output {
    return Output(env.vp * vec4f(p,1), i.colour, p, i.custom.w);
}
@vertex fn solid(i: Input) -> Output { return output(i, world(i)); }
@fragment fn colour(o: Output) -> @location(0) vec4f { return o.colour; }

@vertex fn wind(i: Input) -> Output {
    let h = clamp(i.p.y / max(i.custom.x,0.001),0.,1.);
    let dir = env.wind.xy / max(length(env.wind.xy),0.001);
    let phase = dot(vec2f(i.x.w,i.z.w),dir)*0.6 + i.custom.y;
    let phases = wind_phase();
    let gust = 1. + env.wind.w * sin(phases.x-phase);
    var bend = h*h*i.custom.z*gust*(0.55+0.45*sin(phases.y-phase));
    if detail > 0 {
        bend += i.custom.w*h*h*h*sin(phases.z+phase+dot(i.p,vec3f(5.,3.,2.)));
    }
    return output(i, world(i) + vec3f(dir.x,0.,dir.y)*bend);
}

fn swell(p:vec2f, d:vec2f, k:f32, a:f32, phase:f32) -> vec3f {
    let angle = k*dot(d,p)-phase;
    return a*vec3f(d.x*cos(angle),sin(angle),d.y*cos(angle));
}
@vertex fn wave(i:Input) -> Output {
    let p = world(i);
    let phases = wave_phase();
    var offset = swell(p.xz,vec2f(0.8,0.6),1.4,1.,phases.x);
    if detail > 0 { offset += swell(p.xz,vec2f(-0.6,0.8),3.1,0.4,phases.y); }
    if detail > 1 { offset += swell(p.xz,vec2f(1.,0.),6.2,0.14,phases.z); }
    var o = output(i,p+offset*env.water.y);
    // Baked local bathymetry for patches without a scene-depth input.
    o.shore = i.custom.w + dot(i.p.xz,i.custom.xy) + offset.y*env.water.y;
    return o;
}
fn shade(o:Output, thickness:f32, background:vec3f, slope:vec2f) -> vec4f {
    let d = max(0.,thickness);
    let absorption = 1.-exp(-d/max(env.water.z,0.001));
    let width = max(env.water.w,0.001);
    let foam = 1.-smoothstep(width*0.3,width*(1.+0.3*sin(o.world.x*7.+wave_phase().w)),d);
    let tint = mix(vec3f(0.17,0.78,0.72),vec3f(0.012,0.09,0.25),absorption);
    let lit = mix(background,tint*o.colour.rgb,0.4+0.6*absorption)+0.25*length(slope);
    return vec4f(mix(lit,vec3f(0.97),foam),smoothstep(0.,width*0.3,d)*o.colour.a);
}
fn slope_at(p:vec3f) -> vec2f {
    let n = cross(dpdx(p),dpdy(p));
    return n.xz*sign(n.y)/max(abs(n.y),0.0000001);
}
@fragment fn shallow(o:Output) -> @location(0) vec4f {
    return shade(o,o.shore,vec3f(0.1,0.52,0.63),slope_at(o.world));
}
@fragment fn refract_water(o:Output) -> @location(0) vec4f {
    let slope = slope_at(o.world);
    let uv = vec2i(o.clip.xy);
    let d = textureLoad(depth,uv,0).x - 1./o.clip.w;
    let shifted = clamp(uv+vec2i(slope*18.*clamp(d,0.,1.)),vec2i(0),vec2i(textureDimensions(scene))-1);
    let sample_at = select(uv, shifted, textureLoad(depth,shifted,0).x > 1./o.clip.w);
    return shade(o,d,textureLoad(scene,sample_at,0).rgb,slope);
}

// The scene renderer resolves hardware depth on High and stores 24 bits on Medium.
@group(0) @binding(3) var<uniform> inverse_vp: mat4x4f;
fn opaque_position(pixel:vec2i) -> vec3f {
    let texel = textureLoad(depth,pixel,0).rgb;
    var z = texel.r;
    if detail == 1 { z = dot(texel,vec3f(16711680.,65280.,255.))/16777215.; }
    let uv = (vec2f(pixel)+0.5)/vec2f(textureDimensions(depth));
    let p = inverse_vp*vec4f(uv*vec2f(2.,-2.)+vec2f(-1.,1.),z,1.);
    return p.xyz/max(p.w,0.000001);
}
@fragment fn scene_water(o:Output) -> @location(0) vec4f {
    let slope = slope_at(o.world);
    let pixel = vec2i(o.clip.xy);
    let d = distance(opaque_position(pixel),o.world);
    let offset = vec2i(slope * 0.018 * f32(textureDimensions(scene).y)*clamp(d,0.,1.));
    let shifted = clamp(pixel+offset,vec2i(0),vec2i(textureDimensions(scene))-1);
    let uv = select(pixel,shifted,opaque_position(shifted).y<=o.world.y);
    return shade(o,d,textureLoad(scene,uv,0).rgb,slope);
}
