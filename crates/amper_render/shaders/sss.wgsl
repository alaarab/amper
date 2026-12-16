
// Direct diffuse RGB and signed inverse projected radius. Only High allocates this resolve.
// Keep reflection, emission and all other lighting in the original image.
@group(0) @binding(0) var color: texture_2d<f32>;
@group(0) @binding(1) var diffuse_depth: texture_2d<f32>;

@group(0) @binding(2) var horizontal: texture_2d<f32>;

struct Camera { vp:mat4x4<f32>, inverse_vp:mat4x4<f32>, view:mat4x4<f32> }
@group(0) @binding(3) var depth: texture_depth_multisampled_2d;
@group(0) @binding(4) var<uniform> camera: Camera;

fn view_depth(p:vec2<i32>,dims:vec2<i32>,sample:i32)->f32{
    let uv=(vec2<f32>(p)+0.5)/vec2<f32>(dims);
    let world=camera.inverse_vp*vec4(uv*vec2(2.0,-2.0)+vec2(-1.0,1.0),textureLoad(depth,p,sample),1.0);
    return abs((camera.view*world).z/world.w);
}

@group(0) @binding(5) var coverage: texture_multisampled_2d<f32>;

// The resolved alpha alone could synthesize a third profile on an edge.
fn covered_tag(p:vec2<i32>)->f32{
    // Decode before averaging. The packed half floats are nonlinear.
    var tag=0.0;
    var profile=0.0;
    let dims=vec2<i32>(textureDimensions(color));
    let z=view_depth(p,dims,0);
    for(var i=0;i<4;i++){
        if i>0 && abs(view_depth(p,dims,i)-z)>max(0.00001,0.005*z){return 0.0;}
        var sample_tag=-textureLoad(coverage,p,i).a;
        if sample_tag<=0.0 {return 0.0;}
        if sample_tag<1.0 {
            // Undo diffusion_alpha's exponent bias and discard six roughness bits.
            let code=((bitcast<u32>(sample_tag) >> 13u)-(113u << 10u))/64u;
            sample_tag=1.0+f32(code/56u)+0.99609375*f32(code%56u)/55.0;
        }
        if i>0 && floor(sample_tag)!=profile {return 0.0;}
        profile=floor(sample_tag);
        tag+=sample_tag;
    }
    return tag*0.25;
}

fn radius_at(pixel:vec2<i32>,dims:vec2<i32>)->f32{
    let projected=textureLoad(diffuse_depth,pixel,0).a;
    return clamp(f32(dims.y)/max(abs(projected),0.0001),0.0,32.0);
}

fn offset(i:i32,radius:f32)->i32{
    return i32(round(f32(i)*0.25*max(radius,1.0)));
}

fn filter_axis(pixel:vec2<i32>,axis:vec2<i32>,image:texture_2d<f32>,tag:f32,tags:array<vec2<f32>,4>)->vec4<f32>{
    let dims=vec2<i32>(textureDimensions(image));
    let center=textureLoad(image,pixel,0);
    let profile=floor(tag);
    if profile<1.0 {discard;}
    let spread=select(mix(vec3(1.0,0.24,0.1),vec3(1.0,0.85,0.65),
        0.5*(profile-1.0)),vec3(0.52,0.84,1.0),profile==4.0);
    let radius=radius_at(pixel,dims);
    let z=view_depth(pixel,dims,0);
    var sum=center.rgb;
    var weight=vec3(1.0);
    for(var i=1;i<=4;i++){
        let distance=f32(i)*0.25*max(radius,1.0);
        let kernel=exp(-1.5*distance*distance/(spread*max(1.0,radius*radius)));
        for(var side=-1;side<=1;side+=2){
            let q=clamp(pixel+axis*side*offset(i,radius),vec2(0),dims-1);
            let tap=textureLoad(image,q,0);
            var other=tap.a;
            if axis.x==1 {other=tags[i-1][(side+1)/2];}
            if floor(other)!=profile {continue;}
            let dz=abs(view_depth(q,dims,0)-z)/max(z,0.001);
            let w=kernel*(1.0-smoothstep(0.005,0.03,dz))*fract(other)/0.99609375;
            sum+=tap.rgb*w;
            weight+=w;
        }
    }
    return vec4(mix(center.rgb,sum/weight,min(radius,1.0)),tag);
}

@fragment fn horizontal_scene(v:Screen)->@location(0) vec4<f32>{
    let p=vec2<i32>(v.position.xy);
    let tag=covered_tag(p);
    if tag<1.0 {discard;}
    let dims=vec2<i32>(textureDimensions(color));
    let radius=radius_at(p,dims);
    var tags:array<vec2<f32>,4>;
    for(var i=1;i<=4;i++){
        let dx=vec2(offset(i,radius),0);
        tags[i-1]=vec2(covered_tag(max(p-dx,vec2(0))),covered_tag(min(p+dx,dims-1)));
    }
    return filter_axis(p,vec2(1,0),diffuse_depth,tag,tags);
}

@fragment fn diffuse_scene(v:Screen)->@location(0) vec4<f32>{
    let pixel=vec2<i32>(v.position.xy);
    let src=textureLoad(color,pixel,0);
    let center=textureLoad(diffuse_depth,pixel,0);
    let blurred=filter_axis(pixel,vec2(0,1),horizontal,textureLoad(horizontal,pixel,0).a,array<vec2<f32>,4>());
    let delta=(blurred.rgb-center.rgb)*fract(blurred.a)/0.99609375;
    if center.a < 0.0 { return vec4(max(src.rgb + delta, vec3(0.0)), 1.0); }
    let linear = select(pow(max((src.rgb + 0.055) / 1.055, vec3(0.0)), vec3(2.4)),
        src.rgb / 12.92, src.rgb <= vec3(0.04045));
    let c = max(linear + delta, vec3(0.0));
    return vec4(select(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, 12.92 * c, c <= vec3(0.0031308)), 1.0);
}
