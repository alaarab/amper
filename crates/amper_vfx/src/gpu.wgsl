// Rows 0..17 are frame constants, then 65 colour/size pairs. A world-space emitter adds
// p[15].w pairs with its poses, oldest first: position and seconds ago, then rotation.
// The triangle CDF comes last.
struct Particle { head: vec4f, tail: vec4f, color: vec4f }
struct Key { depth: f32, index: u32 }
@group(0) @binding(0) var<storage,read> p: array<vec4f>;
@group(0) @binding(1) var<storage,read_write> output: array<Particle>;
@group(0) @binding(2) var<storage,read_write> order: array<Key>;
@group(0) @binding(3) var depth: texture_2d<f32>;

fn rand(i:u32)->f32 {
    var x = (u32(p[10].x) | (u32(p[13].w)<<16u)) + i*0x9e3779b9u;
    x = (x ^ (x >> 16u))*0x7feb352du;
    x = (x ^ (x >> 15u))*0x846ca68bu;
    return f32((x ^ (x >> 16u)) >> 8u)/16777216.;
}
struct Pose { at: vec3f, turn: vec4f }
// Where the emitter was this many seconds ago.
fn emitter(ago:f32)->Pose {
    let points=u32(p[15].w);
    if points==0u {return Pose(p[4].xyz,p[5]);}
    // Find the first newer pose. At a jump the last pose at the birth time wins.
    var lo=0u;
    var hi=points-1u;
    while lo<hi {
        let mid=(lo+hi)/2u;
        if p[148u+2u*mid].w>=ago {lo=mid+1u;} else {hi=mid;}
    }
    let b=p[148u+2u*lo];
    let turn=p[149u+2u*lo];
    if lo==0u || b.w>=ago {return Pose(b.xyz,turn);}
    let a=p[146u+2u*lo];
    let from_turn=p[147u+2u*lo];
    let t=saturate((a.w-ago)/max(a.w-b.w,1e-6));
    let near=select(-turn,turn,dot(from_turn,turn)>=0.);
    return Pose(mix(a.xyz,b.xyz,t),normalize(mix(from_turn,near,t)));
}
fn rotate(q:vec4f,v:vec3f)->vec3f {
    return v + 2.*cross(q.xyz,cross(q.xyz,v)+q.w*v);
}
fn sphere(u:f32,v:f32)->vec3f {
    let y=2.*v-1.;
    let r=sqrt(max(0.,1.-y*y));
    return vec3f(cos(u*6.283185)*r,y,sin(u*6.283185)*r);
}
fn emission(i:u32)->vec3f {
    let shape=p[17];
    let a=rand(i);
    let b=rand(i+1u);
    let c=rand(i+2u);
    switch u32(shape.w) {
        case 1u: { return sphere(a,b)*shape.x*pow(c,1./3.); }
        case 2u: { return (vec3f(a,b,c)*2.-1.)*shape.xyz; }
        case 3u: {
            let r=sqrt(mix(shape.x*shape.x,shape.y*shape.y,b));
            return vec3f(cos(a*6.283185),0.,sin(a*6.283185))*r;
        }
        case 4u: {
            let surface=148u+2u*u32(p[15].w);
            var lo=0u;
            var hi=u32(shape.x)-1u;
            let sample=a*p[surface+3u*hi].w;
            while lo<hi {
                let mid=(lo+hi)/2u;
                if sample<p[surface+3u*mid].w {hi=mid;} else {lo=mid+1u;}
            }
            let base=surface+3u*lo;
            return mix(p[base].xyz,mix(p[base+1u].xyz,p[base+2u].xyz,c),sqrt(b));
        }
        default: { return vec3f(0.); }
    }
}
fn motion(v:vec3f,t:f32,phase:f32)->vec3f {
    let drag=p[7].z;
    var travel=t;
    if drag>0.0001 {travel=(1.-exp(-drag*t))/drag;}
    var offset=v*travel+vec3f(0.,0.5*p[7].y*t*t,0.);
    if p[7].w!=0. {
        let q=vec3f(phase,phase*2.,phase*3.);
        offset+=p[7].w*(sin(q+t*vec3f(4.,6.,5.))-sin(q));
    }
    return offset;
}
fn project(pos:vec3f)->vec4f {
    return mat4x4f(p[0],p[1],p[2],p[3])*vec4f(pos,1.);
}
// -1 outside the visible frustum, 0 in front of depth, 1 behind.
fn occlusion(pos:vec3f)->i32 {
    let clip=project(pos);
    let uv=clip.xy/clip.w*vec2f(.5,-.5)+.5;
    if clip.w<=0. || any(uv<vec2f(0.)) || any(uv>=vec2f(1.)){return -1;}
    let texel=textureLoad(depth,vec2i(uv*vec2f(textureDimensions(depth))),0).rgb;
    let z=select(texel.r,dot(texel,vec3f(16711680.,65280.,255.))/16777215.,p[10].w>0.);
    return select(0,1,clip.z/clip.w>z && z<1.);
}

// Fixed lifetime intervals keep the same bracket across frames and seeks.
// Refine the first crossing on the curved trajectory, then clamp both ends
// of the trail to that time. The last interval may extend past the playhead.
fn contact(start:vec3f,v:vec3f,phase:f32,duration:f32,age:f32)->f32 {
    var previous=occlusion(start);
    var lo=0.;
    for(var step=1;step<=16;step++){
        var hi=duration*f32(step)/16.;
        let state=occlusion(start+motion(v,hi,phase));
        if previous==0 && state==1 {
            for(var k=0;k<8;k++){
                let mid=(lo+hi)*.5;
                if occlusion(start+motion(v,mid,phase))==0 {lo=mid;} else {hi=mid;}
            }
            return min(lo,age);
        }
        if hi>=age {break;}
        lo=hi;
        previous=state;
    }
    return age;
}
@compute @workgroup_size(128)
fn simulate(@builtin(global_invocation_id) id:vec3u){
    let n=id.x;
    if n>=u32(p[9].y){return;}
    order[n]=Key(-3.4e38,n);
    if n>=u32(p[9].x){return;}
    output[n]=Particle();
    let family=u32(p[9].w);
    let parent=n/family;
    let child=n%family!=0u;
    let life=max(.001,mix(p[6].x,p[6].y,rand(parent*5u+1u)));
    var age=p[4].w;
    let stream=p[10].y>0.;
    if stream {age+=rand(parent+40000000u)*life;}
    if child {age-=life;}
    if age<0. {return;}
    var cycle=0u;
    if stream {cycle=u32(age/life);age=age%life;}
    let duration=select(life,p[15].y,child);
    if age>=duration {return;}
    let salt=parent*5u+cycle*0x9e3779b9u;
    let angle=(rand(salt)-.5)*p[7].x;
    let dir=vec3f(sin(angle),rand(salt+2u)*.45,-cos(angle));
    let pose=emitter(age+select(0.,life,child));
    var velocity=rotate(pose.turn,dir*mix(p[6].z,p[6].w,rand(salt+3u))+p[8].xyz);
    var start=pose.at+rotate(pose.turn,emission(parent*3u+10000000u+cycle*0x9e3779b9u));
    let phase=rand(salt+4u)*6.283185;
    let collision=n<u32(p[9].z);
    if child {
        var death=life;
        if collision {death=contact(start,velocity,phase,life,life);}
        start+=motion(velocity,death,phase);
        velocity=sphere(rand(n+20000000u+cycle*0x9e3779b9u),rand(n+30000000u+cycle*0x9e3779b9u))*p[15].x;
    }
    var time=age;
    if collision {time=contact(start,velocity,phase,duration,age);}
    let head=start+motion(velocity,time,phase);
    var tail=head;
    if p[8].w>0. {
        tail=start+motion(velocity,min(time,max(0.,age-p[8].w)),phase);
    }
    let t=age/duration;
    let k=min(63u,u32(t*64.));
    let base=18u+2u*k;
    let frac=t*64.-f32(k);
    var color=select(p[11],p[12],parent%2u==1u)*mix(p[base],p[base+2u],frac);
    var width=mix(p[base+1u].x,p[base+3u].x,frac);
    if child {color=p[16];width=p[15].z*(1.-t);}
    if child || p[14].w==0. {color.a*=sqrt(1.-t);}
    output[n]=Particle(vec4f(head,width),vec4f(tail,0.),color);
    let clip=project((head+tail)*.5);
    let ortho=p[2].w==0. && p[1].w==0. && p[0].w==0.;
    order[n]=Key(select(clip.w,clip.z,ortho),n);
}

// Stable ties by particle id, including dead and padded slots.
@group(0) @binding(0) var<storage,read_write> keys:array<Key>;
@group(1) @binding(0) var<uniform> stage:vec2u;
var<workgroup> tile:array<Key,256>;
fn swap_needed(a:Key,b:Key,i:u32)->bool {
    let after=a.depth<b.depth || (a.depth==b.depth && a.index>b.index);
    return after==((i&stage.x)==0u);
}
@compute @workgroup_size(128)
fn sort_step(@builtin(global_invocation_id) id:vec3u,@builtin(local_invocation_index) local_id:u32){
    let i=id.x*2u-(id.x%stage.y);
    let j=i+stage.y;
    if stage.y>=128u {
        if j<arrayLength(&keys) {
            let a=keys[i];
            let b=keys[j];
            if swap_needed(a,b,i){keys[i]=b;keys[j]=a;}
        }
        return;
    }
    // Finish the short distances in shared memory with one dispatch.
    let base=(id.x/128u)*256u;
    let count=min(256u,arrayLength(&keys)-base);
    if local_id*2u<count {
        tile[local_id*2u]=keys[base+local_id*2u];
        tile[local_id*2u+1u]=keys[base+local_id*2u+1u];
    }
    for(var distance=stage.y;distance>0u;distance>>=1u){
        workgroupBarrier();
        let left=local_id*2u-local_id%distance;
        let right=left+distance;
        if right<count {
            let a=tile[left];
            let b=tile[right];
            if swap_needed(a,b,base+left){tile[left]=b;tile[right]=a;}
        }
    }
    workgroupBarrier();
    if local_id*2u<count {
        keys[base+local_id*2u]=tile[local_id*2u];
        keys[base+local_id*2u+1u]=tile[local_id*2u+1u];
    }
}

@group(0) @binding(1) var<storage,read> particles:array<Particle>;
@group(0) @binding(2) var<storage,read> sorted:array<Key>;
struct Out {
    @builtin(position) clip:vec4f,
    @location(0) uv:vec2f,
    @location(1) color:vec4f,
    @location(2) alpha:f32,
}
@vertex
fn vertex(@builtin(vertex_index) vi:u32,@builtin(instance_index) i:u32)->Out {
    let particle=particles[sorted[i].index];
    let uv=array(vec2f(-1.,-1.),vec2f(1.,-1.),vec2f(-1.,1.),vec2f(-1.,1.),vec2f(1.,-1.),vec2f(1.,1.))[vi];
    let right=p[13].xyz;
    let up=p[14].xyz;
    let delta=particle.head.xyz-particle.tail.xyz;
    let dir=vec2f(dot(delta,right),dot(delta,up));
    var along=vec2f(0.,1.);
    if length(dir)>0.00001 {along=normalize(dir);}
    let axis=along.x*right+along.y*up;
    let side=along.y*right-along.x*up;
    let center=select(particle.tail.xyz,particle.head.xyz,uv.y>0.);
    let pos=center+(axis*uv.y+side*uv.x)*particle.head.w*.5;
    return Out(project(pos),uv,particle.color,p[10].z);
}
@fragment
fn fragment(in:Out)->@location(0) vec4f {
    let mask=max(0.,1.-dot(in.uv,in.uv));
    let a=in.color.a*mask*mask;
    return vec4f(in.color.rgb*a,a*in.alpha);
}
