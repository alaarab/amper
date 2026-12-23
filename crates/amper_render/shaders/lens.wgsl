struct Camera {
    inverse: mat4x4f, previous: mat4x4f, view: mat4x4f,
    lens: vec4f, flags: vec4f, extra: vec4f, jitter_uv: vec4f, earlier:mat4x4f, blur: vec4f,
}
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var depth: texture_2d<f32>;
@group(0) @binding(3) var vectors: texture_2d<f32>;
@group(0) @binding(4) var history: texture_2d<f32>;
@group(0) @binding(5) var linear_sampler: sampler;

@group(0) @binding(6) var prior_vectors: texture_2d<f32>;

fn rgb(uv:vec2f)->vec3f {return textureSampleLevel(scene,linear_sampler,uv,0.).rgb;}
fn luma(c:vec3f)->f32 {return dot(c,vec3f(0.299,0.587,0.114));}
fn z_at(uv:vec2f)->f32 {
    let size = vec2i(textureDimensions(depth));
    let raw = textureLoad(depth,clamp(vec2i(uv*vec2f(size)),vec2i(0),size-1),0).rgb;
    return select(raw.x,dot(raw,vec3f(16711680,65280,255))/16777215.,camera.flags.x>0.);
}
fn world(uv:vec2f,z:f32)->vec4f {
    return camera.inverse*vec4f(uv*vec2f(2,-2)+vec2f(-1,1),z,1);
}
fn motion(uv:vec2f,z:f32)->vec3f {
    let object = textureLoad(vectors,vec2i(uv*vec2f(textureDimensions(vectors))),0);
    if object.w>0. {return object.xyz;}
    let clip = camera.previous*world(uv,z);
    let old = clip.xyz/max(clip.w,0.000001);
    return vec3f(old.xy*vec2f(0.5,-0.5)+0.5-uv,1.-old.z);
}

@fragment fn temporal(v:Screen)->@location(0) vec4f {
    let uv = v.uv;
    let z = z_at(uv);
    let size=vec2f(textureDimensions(scene));
    let delta = motion(uv,z);
    var velocity_uv=uv;
    var closest=z;
    for(var i=0;i<4;i++){
        let dir=vec2f(f32(i%2)*2.-1.,f32(i/2)*2.-1.);
        let p=clamp(uv+dir/size,0.5/size,1.-0.5/size);
        let sample_z=z_at(p);
        if sample_z<closest-0.0001 {
            closest=sample_z;
            velocity_uv=p;
        }
    }
    // Accumulate in unjittered display space, preserving subpixel coverage.
    // A foreground neighbour may guide motion on a sloping surface, but
    // cannot supply another layer's history depth or velocity.
    if z-closest>max(0.0002,0.02*(1.-z)){ velocity_uv=uv; }
    let guide=motion(velocity_uv,closest);
    let movement=select(guide.xy,delta.xy,all(velocity_uv==uv));
    let old = uv+movement-camera.extra.zw;
    // Reconstruct current colour at the display centre even on rejected
    // history. This keeps a one-sample edge from alternating entire pixels.
    let current = rgb(uv+camera.jitter_uv.xy);
    // Store distance from the far plane to retain precision in half floats.
    if camera.flags.y==0. || any(old<vec2f(0)) || any(old>vec2f(1)) {
        return vec4f(current,1.-z);
    }
    // Filter only samples on the reprojected surface. Interpolating depth
    // across a silhouette would reject both surfaces on every jitter phase.
    let pos=old*size-0.5;
    var previous=vec3f(0);
    var mass=0.;
    for(var k=0;k<4;k++){
        let tap=floor(pos)+vec2f(f32(k%2),f32(k/2));
        let sample_value=textureLoad(history,clamp(vec2i(tap),vec2i(0),vec2i(size)-1),0);
        if abs(sample_value.a-delta.z)<=max(0.00001,0.02*abs(delta.z)){
            let axis=1.-abs(pos-tap);
            let w=axis.x*axis.y;
            previous+=sample_value.rgb*w;
            mass+=w;
        }
    }
    if mass<0.1 {return vec4f(current,1.-z);}
    previous/=mass;
    let prior=textureLoad(prior_vectors,clamp(vec2i(old*size),vec2i(0),vec2i(size)-1),0);
    let now=textureLoad(vectors,vec2i(velocity_uv*size),0);
    // Object vectors are sparse. Reconstruct camera-only motion for both
    // intervals at the same world point and remove each interval's jitter.
    let point=world(uv,z);
    let then=camera.earlier*point;
    let earlier_uv=then.xy/max(then.w,0.000001)*vec2f(0.5,-0.5)+0.5;
    let last=select(earlier_uv-uv-delta.xy,prior.xy,prior.w>0.)-camera.jitter_uv.zw;
    let change=length((last-(movement-camera.extra.zw))*size);
    if change>4. || (change>2. && prior.w!=now.w) {return vec4f(current,1.-z);}
    var mean=vec3f(0);
    var moment=vec3f(0);
    var lo = current;
    var hi = current;
    for(var y=-1;y<=1;y++){
        for(var x=-1;x<=1;x++){
            let c = rgb(uv+vec2f(f32(x),f32(y))/vec2f(textureDimensions(scene)));
            mean+=c; moment+=c*c;
            lo=min(lo,c);
            hi=max(hi,c);
        }
    }
    mean/=9.;
    let sigma=sqrt(max(vec3f(0),moment/9.-mean*mean));
    let range=sigma*mix(1.5,0.75,saturate(length(delta.xy*size)/6.));
    let safe=clamp(previous.rgb,max(lo,mean-range),min(hi,mean+range));
    let weight = 0.9/(1.+abs(luma(safe-current))*2.+0.1*change);
    return vec4f(mix(current,safe,weight),1.-z);
}

fn coc(uv:vec2f,z:f32)->f32 {
    let point = camera.view*world(uv,z);
    let limit=min(12.,0.09*f32(textureDimensions(depth).y));
    return clamp(camera.lens.y*(1.-camera.lens.x*abs(point.w)/max(abs(point.z),0.0001)),-limit,limit);
}

// Search along the edge normal for the shorter span.
fn fxaa(uv:vec2f,step:vec2f,c:vec3f)->vec3f {
    let a=luma(rgb(uv-step));
    let b=luma(rgb(uv+vec2f(step.x,-step.y)));
    let d=luma(rgb(uv+vec2f(-step.x,step.y)));
    let e=luma(rgb(uv+step));
    let lo=min(luma(c),min(min(a,b),min(d,e)));
    let hi=max(luma(c),max(max(a,b),max(d,e)));
    if hi-lo<max(0.0312,hi*0.125) {return c;}
    let dir=vec2f(d+e-a-b,a+d-b-e);
    let span=clamp(dir/(min(abs(dir.x),abs(dir.y))+max(0.0078,(a+b+d+e)*0.03125)),vec2f(-8),vec2f(8))*step;
    let inner=(rgb(uv-span/6.)+rgb(uv+span/6.))*0.5;
    let outer=inner*0.5+(rgb(uv-span*0.5)+rgb(uv+span*0.5))*0.25;
    return select(outer,inner,luma(outer)<lo || luma(outer)>hi);
}

// Four depth quanta cover packed RGB24 rounding and float arithmetic.
// A fixed world-space gap projects to fewer quanta as distance increases.
fn depth_slack(z:f32)->f32 {
    return 4.*select(1./16777215.,max(abs(z)*5.9604645e-8,1e-10),camera.flags.x==0.);
}

fn shutter(uv:vec2f,z:f32,size:vec2f)->vec2f {
    var path=motion(uv,z).xy-camera.extra.zw;
    if camera.blur.x>0. {
        // Take the camera's share out of a named object's vector. The rest of the scene has none.
        let object=textureLoad(vectors,vec2i(uv*vec2f(textureDimensions(vectors))),0);
        let clip=camera.previous*world(uv,z);
        let still=clip.xy/max(clip.w,0.000001)*vec2f(0.5,-0.5)+0.5-uv;
        path=select(vec2f(0),object.xy-still,object.w>0.75);
    }
    let d=path*size*camera.lens.w;
    return d*min(1.,32./max(length(d),0.001));
}

// Reduce every covered pixel, including one-pixel diagonal silhouettes.
// A centred 32-pixel shutter can reach at most one tile in each direction.
@fragment fn motion_tiles(v:Screen)->@location(0) vec4f {
    let size=vec2f(textureDimensions(scene));
    let base=floor(v.uv*ceil(size/16.))*16.;
    var best=vec2f(0);
    var second=vec2f(0);
    var closest=2.;
    for(var i=0;i<256;i++){
        let uv=(base+vec2f(f32(i%16),f32(i/16))+0.5)/size;
        if any(uv>=vec2f(1)) {continue;}
        let z=z_at(uv);
        let path=shutter(uv,z,size);
        let speed=dot(path,path);
        if speed>1. && (z<closest-depth_slack(closest) || (abs(z-closest)<=depth_slack(closest) && speed>dot(best,best))){
            if dot(best,best)>1. && (dot(second,second)<1. || length(path-best)>length(path-second)) {second=best;}
            closest=z;
            best=path;
        } else if speed>1. && length(path-best)>1. && (dot(second,second)<1. || length(path-best)>length(second-best)) {
            second=path;
        }
    }
    return vec4f(best,second);
}

@fragment fn gather_lens(v:Screen)->@location(0) vec4f {
    let uv=v.uv;
    let size=vec2f(textureDimensions(scene));
    let step=1./size;
    let x=vec2f(step.x,0);
    let y=vec2f(0,step.y);
    var c=rgb(uv);
    if camera.flags.w>0. {c=fxaa(uv,step,c);}
    if camera.flags.z>0. && camera.extra.x>0. {
        let avg=(rgb(uv+x)+rgb(uv-x)+rgb(uv+y)+rgb(uv-y))*0.25;
        c=max(vec3f(0),c+camera.flags.z*(c-avg));
    }
    let z=z_at(uv);
    let local_radius=abs(coc(uv,z));
    var radius=local_radius;
    // Extend defocused foreground coverage beyond its geometric silhouette.
    if camera.lens.y>0. && camera.lens.z>=6. {
        let extent=min(12.,0.09*size.y);
        for(var i=0;i<8;i++){
            let angle=f32(i)*0.785398;
            let probe=uv+vec2f(cos(angle),sin(angle))*step*extent*0.5;
            let near_radius=-coc(probe,z_at(probe));
            radius=max(radius,near_radius*smoothstep(0.,extent*0.5,near_radius));
        }
    }
    var travel=vec2f(0);
    var foreground=vec3f(0);
    var coverage=0.;
    if camera.lens.w>0. && camera.flags.y>0. {
        travel=shutter(uv,z,size);
    }
    if camera.lens.w>0. && camera.flags.y>0. && any(textureDimensions(history)!=textureDimensions(scene)){
        let tile=vec2i(uv*size)/16;
        let bounds=vec2i(textureDimensions(history))-1;
        var seen:array<vec2f,18>;
        var count=0;
        for(var index=0;index<18;index++){
            let i=index/2;
            let coord=tile+vec2i(i%3-1,i/3-1);
            if any(coord<vec2i(0)) || any(coord>bounds){continue;}
            let candidate=textureLoad(history,coord,0);
            let path=select(candidate.xy,candidate.zw,index%2==1);
            if dot(path,path)<0.5 || length(path-travel)<0.5 {continue;}
            let origin=vec2f(coord)*16.;
            let reach=abs(path)*0.5+1.;
            if any(abs(uv*size-origin-8.)>reach+8.) {continue;}
            var duplicate=false;
            for(var k=0;k<count;k++){
                if length(path-seen[k])<0.75 {duplicate=true;}
            }
            if duplicate {continue;}
            seen[count]=path;
            count++;
        }
        for(var j=0;j<count;j++){
            let path=seen[j];
            // Integrate each distinct foreground trajectory separately.
            // Keep the receiver's own shutter for uncovered samples.
            let taps=ceil(length(path));
            for(var k=0;k<i32(taps);k++){
                let p=uv+path*((f32(k)+0.5)/taps-0.5)*step;
                if any(p<=vec2f(0)) || any(p>=vec2f(1)){continue;}
                let other=z_at(p);
                if other>=z-depth_slack(z) {continue;}
                let actual=shutter(p,other,size);
                let error=length(actual-path);
                if error>max(1.,0.32*taps){continue;}
                // A sample belongs to exactly one of the tile trajectories.
                var owner=true;
                for(var m=0;m<count;m++){
                    let distance=length(actual-seen[m]);
                    if distance<error || (distance==error && m<j){owner=false;}
                }
                if !owner {continue;}
                foreground+=rgb(p)/taps;
                coverage+=1./taps;
            }
        }
    }
    if radius<0.5 && length(travel)<0.5 {return vec4f((c*max(0.,1.-coverage)+foreground)/max(1.,coverage),1);}
    let budget=select(camera.extra.y,camera.lens.z,radius>=0.5);
    let n=min(budget,max(2.,ceil(length(travel)+radius*radius*2.)));
    var sum=c;
    var weight=1.;
    for(var i=0;i<i32(n);i++){
        let t=(f32(i)+0.5)/n;
        let angle=f32(i)*2.399963;
        let disk=sqrt(fract(t*7.))*vec2f(cos(angle),sin(angle));
        let origin=uv+travel*(t-0.5)*step;
        let p=clamp(origin+radius*disk*step,0.5*step,1.-0.5*step);
        let other=z_at(p);
        let nearer=other<z-depth_slack(z);
        let covers=radius>=0.5 && nearer && abs(coc(p,other))>=max(0.5,radius*length(disk));
        // Expansion adds a near layer over the receiving surface. For
        // uncovered samples keep that surface's own circle of confusion.
        let local=clamp(origin+local_radius*disk*step,0.5*step,1.-0.5*step);
        let tap=select(local,p,covers);
        let tap_z=z_at(tap);
        var w=1.;
        if !covers && tap_z<z-depth_slack(z) {
            let path=shutter(tap,tap_z,size);
            if length(travel)<0.5 || length(path-travel)>0.5 {w=0.;}
        }
        sum+=w*rgb(tap);
        weight+=w;
    }
    return vec4f((sum/weight*max(0.,1.-coverage)+foreground)/max(1.,coverage),1);
}

// Edge-directed reconstruction and contrast-limited sharpening in display space.
@fragment fn spatial(v:Screen)->@location(0) vec4f {
    let uv=v.uv;
    let step=1./vec2f(textureDimensions(scene));
    let x=vec2f(step.x,0);
    let y=vec2f(0,step.y);
    let a=rgb(uv-x);
    let b=rgb(uv+x);
    let d=rgb(uv-y);
    let e=rgb(uv+y);
    let c=rgb(uv);
    let diag1=luma(rgb(uv+x+y)-rgb(uv-x-y));
    let diag2=luma(rgb(uv+x-y)-rgb(uv-x+y));
    let grad=vec2f(luma(b-a),luma(e-d))+0.5*vec2f(diag1+diag2,diag1-diag2);
    let normal=grad/max(length(grad),0.0001);
    let edge=saturate(length(grad)*2.);
    let coord=uv/step-0.5;
    var sum=vec3f(0);
    var total=0.;
    // Twelve anisotropic taps, narrowed across edges and widened along them.
    for(var j=-1;j<=2;j++){
        for(var i=-1;i<=2;i++){
            if (i==-1 || i==2) && (j==-1 || j==2) {continue;}
            let tap=floor(coord)+vec2f(f32(i),f32(j));
            let offset=tap-coord;
            let across=dot(offset,normal);
            let d2=dot(offset,offset)*(1.-0.55*edge)+across*across*edge*1.3;
            let w=max(0.,1.-d2*0.5);
            sum+=rgb((tap+0.5)*step)*w*w;
            total+=w*w;
        }
    }
    let base=sum/max(total,0.001);
    let lo=min(c,min(min(a,b),min(d,e)));
    let hi=max(c,max(max(a,b),max(d,e)));
    let detail=base-(a+b+d+e)*0.25;
    return vec4f(clamp(base+detail*camera.flags.z,lo,hi),1);
}
