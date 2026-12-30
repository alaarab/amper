struct Settings {
    inverse: mat4x4f, previous: mat4x4f, view: mat4x4f,
    lens: vec4f, flags: vec4f, extra: vec4f, jitter_uv: vec4f, earlier: mat4x4f, blur: vec4f,
}
@group(0) @binding(0) var<uniform> settings: Settings;
struct Motion {
    @builtin(position) clip: vec4f,
    @location(0) old: vec4f,
    // 1 for a draw with a motion ID, 0.5 without: any vector is above 0.
    @location(1) @interpolate(flat) mark: f32,
}
@group(1) @binding(0) var poses: texture_2d<f32>;
fn joint(index:u32)->mat4x4f {
    let width=textureDimensions(poses).x/4u;
    let p=vec2i(i32(index%width)*4,i32(index/width));
    return mat4x4f(textureLoad(poses,p,0),textureLoad(poses,p+vec2i(1,0),0),
        textureLoad(poses,p+vec2i(2,0),0),textureLoad(poses,p+vec2i(3,0),0));
}
fn skin(indices:vec4u,w:vec4f)->mat4x4f {
    return joint(indices.x)*w.x+joint(indices.y)*w.y+joint(indices.z)*w.z+joint(indices.w)*w.w;
}
@vertex fn project(@location(0) position:vec3f,
    @location(1) a:vec4f, @location(2) b:vec4f, @location(3) c:vec4f, @location(4) d:vec4f,
    @location(5) e:vec4f, @location(6) f:vec4f, @location(7) g:vec4f, @location(8) h:vec4f,
    @location(9) bases:vec4u,@location(10) joints:vec4u,@location(11) weights:vec4f,
    @location(12) previous_position:vec3f) -> Motion {
    var p=vec4f(position,1);
    var old=vec4f(previous_position,1);
    if bases.x!=0xffffffffu {
        let w=weights/max(dot(weights,vec4f(1)),0.0001);
        p=skin(joints+bases.x,w)*p;
        old=skin(joints+bases.y,w)*old;
    }
    return Motion(mat4x4f(a,b,c,d)*p,mat4x4f(e,f,g,h)*old,select(0.5,1.,bases.z!=0u));
}
@group(0) @binding(2) var depth: texture_2d<f32>;
@fragment fn velocity(v:Motion) -> @location(0) vec4f {
    let raw = textureLoad(depth,vec2i(v.clip.xy),0).rgb;
    let z = select(dot(raw, vec3f(16711680,65280,255))/16777215.,raw.x,settings.flags.x==0.);
    // A resolved MSAA sample can lie up to half a pixel from the centre.
    let tolerance = 4./16777215. + select(0.,0.5*fwidth(v.clip.z),settings.blur.y>0.);
    if abs(z-v.clip.z)>tolerance || v.old.w<=0. {discard;}
    let ndc = v.old.xyz/v.old.w;
    let uv = v.clip.xy/vec2f(textureDimensions(depth));
    return vec4f(ndc.xy*vec2f(0.5,-0.5)+0.5-uv,1.-ndc.z,v.mark);
}
