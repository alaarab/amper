// Slots wrap in world space. A changed slot loses history before it can be sampled.
struct Inputs {
    head: array<vec4f,4>,
    boxes: array<vec4f,72>,
    quality: vec4f,
    scroll: vec4f,
    lights: array<vec4f,16>,
    cones: array<vec4f,8>,
    sun_direction: vec4f,
    sun_color: vec4f,
    sky: vec4f,
    grid: vec4f,
    visibility:array<vec4f,88>,
}
@group(0) @binding(0) var<uniform> scene: Inputs;
@group(0) @binding(1) var<storage,read> old: array<vec4f>;
@group(0) @binding(2) var<storage,read_write> next: array<vec4f>;

@group(0) @binding(3) var<storage,read> cells: array<vec2u>;

// Traverse cells in increasing ray parameter, including non-unit shadow rays.
// IDs above the box array encode a linear voxel index.
fn voxel_hit(p:vec3f,d:vec3f,closest:vec3f)->vec3f{
    let scale=scene.grid.w;
    if scale==0. {return closest;}
    let pos=(p-scene.grid.xyz)/scale;
    let inv=scale/select(d,vec3f(1e-8),abs(d)<vec3f(1e-8));
    let near=min(-pos*inv,(32.-pos)*inv);
    var t=max(0.,max(near.x,max(near.y,near.z)));
    var cell=vec3i(floor(pos+d*(t/scale)+sign(d)*0.00001));
    let stride=vec3i(sign(d));
    var boundary=(vec3f(cell)+select(vec3f(0.),vec3f(1.),d>vec3f(0.))-pos)*inv;
    var axis=select(select(2u,1u,t==near.y),0u,t==near.x);
    for(var j=0u;j<97u;j++){
        if any(cell<vec3i(0)) || any(cell>=vec3i(32)) || t>=closest.x {break;}
        let i=u32(cell.x+32*cell.y+1024*cell.z);
        if cells[i].x!=0u && t>0. {return vec3f(t,f32(i+72u),f32(axis));}
        axis=select(select(2u,1u,boundary.y<boundary.z),0u,boundary.x<=min(boundary.y,boundary.z));
        t=boundary[axis];
        cell[axis]+=stride[axis];
        boundary[axis]+=abs(inv[axis]);
    }
    return closest;
}

fn sdf(p:vec3f, i:u32) -> f32 {
    let q=abs(p-scene.boxes[i].xyz)-scene.boxes[i+1].xyz;
    return length(max(q,vec3f(0)))+min(max(q.x,max(q.y,q.z)),0.);
}

// Exact entry into the nearest zero set. Returns distance, box index and face axis.
fn intersect(p:vec3f,d:vec3f,limit:f32)->vec3f {
    let inv=1./select(d,vec3f(1e-8),abs(d)<vec3f(1e-8));
    var hit=vec3f(limit,-1.,0.);
    for(var i=0u;i<u32(scene.head[3].x)*3u;i+=3u){
        let a=(scene.boxes[i].xyz-p)*inv;
        let b=scene.boxes[i+1].xyz*abs(inv);
        let lo=a-b;
        let hi=a+b;
        let t=max(lo.x,max(lo.y,lo.z));
        if t>=0. && t<hit.x && t<=min(hi.x,min(hi.y,hi.z)){
            hit=vec3f(t,f32(i),select(select(2.,1.,lo.y==t),0.,lo.x==t));
        }
    }
    return voxel_hit(p,d,hit);
}

// A moving blocker only invalidates probes whose path to a light
// intersects its old or new bounds. Other probes retain secondary bounce.
fn crosses_box(p:vec3f,d:vec3f,center:vec3f,extent:vec3f)->bool{
    let inv=1./select(d,vec3f(1e-8),abs(d)<vec3f(1e-8));
    let a=(center-p)*inv;
    let b=extent*abs(inv);
    let lo=a-b;
    let hi=a+b;
    return max(0.,max(lo.x,max(lo.y,lo.z)))<min(1.,min(hi.x,min(hi.y,hi.z)));
}

fn changed_path(p:vec3f)->bool{
    if scene.quality.z==0. { return false; }
    let count=u32(max(scene.head[3].x,old[3].x));
    for(var i=0u;i<3u*count;i+=3u){
        let c=scene.boxes[i].xyz;
        let e=scene.boxes[i+1u].xyz;
        let last_c=old[4u+i].xyz;
        let last_e=old[5u+i].xyz;
        if all(c==last_c) && all(e==last_e) {continue;}
        for(var j=0u;j<=u32(scene.quality.x);j++){
            var d=scene.sun_direction.xyz*1e5;
            if j>0u {d=scene.lights[(j-1u)*2u].xyz-p;}
            if all(d==vec3f(0.)){continue;}
            if crosses_box(p,d,c,e) != crosses_box(p,d,last_c,last_e) { return true; }
        }
    }
    return false;
}

fn slot(cell:vec3i,base:u32)->u32{
    let c=vec3u(cell & vec3i(3));
    return base+2u*(c.x+4u*c.y+16u*c.z);
}

@compute @workgroup_size(32)
fn trace(@builtin(global_invocation_id) id:vec3u){
    let k=id.x;
    if k<88u { next[332u+k]=scene.visibility[k]; }
    if k<4u { next[k]=scene.head[k]; }
    if k==3u {next[3].z=scene.scroll.z;}
    for(var i=k;i<72u;i+=u32(scene.head[3].y)){ next[4u+i]=scene.boxes[i]; }
    let base=76u+128u*(k/64u);
    let step=scene.head[2].w*select(1.,3.,k>=64u);
    // Keep a small volume covered even when looking in from outside.
    let radius=max(scene.head[1].xyz-2.*step,vec3f(0.));
    let anchor=clamp(scene.head[2].xyz-scene.head[0].xyz,-radius,radius);
    let origin=vec3i(round(anchor/step))-vec3i(2);
    let cell=origin+vec3i(vec3u(k,k/4u,k/16u)&vec3u(3));
    let index=slot(cell,base);
    let home=scene.head[0].xyz+(vec3f(cell)+0.5)*step;
    var p=home;
    let bias=min(0.001,step*0.01);
    for(var i=0u;i<u32(scene.head[3].x)*3u;i+=3u){
        if sdf(p,i)<bias {
            let delta=p-scene.boxes[i].xyz;
            let gap=scene.boxes[i+1].xyz-abs(delta);
            let axis=select(select(2u,1u,gap.y<gap.z),0u,gap.x<=min(gap.y,gap.z));
            p[axis]+=select(-1.,1.,delta[axis]>=0.)*(gap[axis]+2.*bias);
        }
    }
    next[index]=vec4f(p,0.);
    next[index+1u]=vec4f(0.);
    if distance(home,p)>0.45*step || any(abs(p-scene.head[0].xyz)>scene.head[1].xyz){return;}
    for(var i=0u;i<u32(scene.head[3].x)*3u;i+=3u){
        if sdf(p,i)<=0. {return;}
    }
    var edited=false;
    if scene.grid.w>0. {
        let c=vec3i(floor((p-scene.grid.xyz)/scene.grid.w));
        if all(c>=vec3i(0)) && all(c<vec3i(32)) && cells[u32(c.x+32*c.y+1024*c.z)].x!=0u {return;}
    }
    if scene.quality.z>0. && (scene.grid.w>0. || old[332].w>0.) {
        // Compare in world space, including on a scroll. One visibility
        // block spans two geometry cells. Ignore newly exposed space.
        let now=scene.visibility[0];
        let prior=old[332];
        if now.w!=prior.w { edited=true; }
        else if now.w>0. {
            let cell_now=vec3i(floor((p-now.xyz)/now.w));
            let cell_old=vec3i(floor((p-prior.xyz)/prior.w));
            for(var j=0u;j<27u;j++){
                let delta=vec3i(vec3u(j%3u,(j/3u)%3u,j/9u))-vec3i(1);
                let a=cell_now+delta;
                let b=cell_old+delta;
                if any(min(a,b)<vec3i(0)) || any(max(a,b)>=vec3i(16)){continue;}
                let u=u32(a.x+16*a.y+256*a.z);
                let v=u32(b.x+16*b.y+256*b.z);
                let before=u32(old[333u+v/96u][(v/24u)%4u])>>(v%24u);
                let after=u32(scene.visibility[1u+u/96u][(u/24u)%4u])>>(u%24u);
                if ((before^after)&1u)!=0u {edited=true;break;}
            }
        }
    }
    let blocked=changed_path(p);
    let reset=blocked||edited;
    // During sparse updates retain the last valid result until a replacement
    // has rays assigned. Current geometry still gates interpolation.
    let reuse=!blocked && old[index].w>0. && all(old[index].xyz==p);
    // Store the potential segment blockers for this probe in 24 exact bits.
    var mask=0u;
    for(var i=0u;i<u32(scene.head[3].x);i++){
        let center=scene.boxes[3u*i].xyz;
        let half_size=scene.boxes[3u*i+1u].xyz;
        // A convex volume contains the whole probe-receiver segment.
        // Exterior walls remain ray targets but cannot split that segment.
        let inside=abs(center-scene.head[0].xyz)-half_size<scene.head[1].xyz-1e-6;
        if all(inside) && all(abs(center-home)<=half_size+step) {
            mask|=1u<<i;
        }
    }
    let schedule=scene.head[3];
    let rank=(k+u32(schedule.y-schedule.z))%u32(schedule.y);
    var rays=select(0.,scene.quality.y,rank<u32(schedule.w));
    if scene.quality.z>0. || scene.scroll.x>0. {
        // Repartition the same allowance on scroll or proxy motion.
        // Interleave levels and rotate the remainder even at minimum budget.
        let total=u32(scene.quality.y*schedule.w);
        let count=u32(schedule.y);
        let ordinal=2u*(k%64u)+k/64u;
        // Never split a spherical estimate into a single axial sample.
        // Both tier allowances divide by eight, so this spends exactly
        // the scheduled rays and leaves all other valid probes intact.
        let active_count=min(count,total/8u);
        let order=(ordinal+count-u32(schedule.z*scene.quality.y/8.)%count)%count;
        rays=select(0.,f32(total/active_count+select(0u,1u,order<total%active_count)),order<active_count);
    }
    if rays==0. {
        if reuse {
            next[index]=vec4f(p,1.+f32(mask));
            next[index+1u]=old[index+1u];
        } else if !blocked && scene.scroll.x>0. && old[3].y>0. &&
            old[2].w==scene.head[2].w && all(old[0].xyz==scene.head[0].xyz) {
            // Seed an exposed strip from the nearest visible old cell.
            // Reject teleports, old positions behind a new wall and empty slots.
            let before=clamp(old[2].xyz-old[0].xyz,-radius,radius);
            let previous_origin=vec3i(round(before/step))-vec3i(2);
            let neighbor=slot(clamp(cell,previous_origin,previous_origin+3),base);
            let source=old[neighbor];
            if source.w>0. && distance(source.xyz,p)<1.8*step &&
                intersect(p,source.xyz-p,1.).y<0. {
                next[index]=vec4f(p,1.+f32(mask));
                next[index+1u]=old[neighbor+1u];
            }
        }
        return;
    }
    let sparse=rays<=8.;
    let phase=select(0.,2.399963*(scene.scroll.y+f32(k)),sparse);
    var sum=vec3f(0.);
    var moment=vec3f(0.);
    for(var r=0.;r<rays;r+=1.){
        let y=1.-2.*(r+0.5)/rays;
        let radius=sqrt(1.-y*y);
        let dir=vec3f(radius*cos(phase+2.399963*r),y,radius*sin(phase+2.399963*r));
        let hit=intersect(p,dir,step*12.);
        if hit.y<0. {
            let sky=scene.sky.rgb*max(0.,dir.y)*4.;
            sum+=sky;
            moment+=dir*dot(sky,vec3f(0.2126,0.7152,0.0722));
            continue;
        }
        var n=vec3f(0.);
        n[u32(hit.z)]=-sign(dir[u32(hit.z)]);
        let x=p+dir*hit.x+n*bias;
        if hit.y>=72. {
            let packed_normal=cells[u32(hit.y)-72u]>>vec2u(24u);
            let uv=vec2f(packed_normal-vec2u(128u,0u))/vec2f(127.,255.)*2.-1.;
            var face=vec3f(uv,1.-abs(uv.x)-abs(uv.y));
            if face.z<0. {
                let fold=(1.-abs(uv.yx))*sign(uv);
                face=vec3f(fold,face.z);
            }
            n=normalize(face)*select(1.,-1.,dot(face,dir)>0.);
        }
        var incoming=vec3f(0.);
        let sun=scene.sun_direction.xyz;
        if dot(n,sun)>0. && intersect(x,sun,1e6).y<0. {
            incoming+=scene.sun_color.rgb*dot(n,sun);
        }
        for(var j=0u;j<u32(scene.quality.x)*2u;j+=2u){
            let l=scene.lights[j];
            let delta=l.xyz-x;
            let d2=dot(delta,delta);
            let falloff=max(0.,1.-d2/(l.w*l.w));
            if falloff>0. && dot(n,delta)>0. && intersect(x,delta,1.).y<0. {
                let cone=scene.cones[j/2u];
                let angular=select(smoothstep(cone.w,cone.w+max(0.0000001,scene.lights[j+1u].w),
                    -dot(cone.xyz,normalize(delta))),1.,all(cone.xyz==vec3f(0.)));
                incoming+=angular*scene.lights[j+1u].rgb*falloff*falloff*dot(n,normalize(delta))/(1.+d2);
            }
        }
        let prev=slot(vec3i(floor((x-scene.head[0].xyz)/step)),base);
        let q=old[prev];
        if !reset && q.w>0. && distance(q.xyz,x)<step && dot(q.xyz-x,n)>0. && intersect(x,q.xyz-x,1.).y<0. {
            incoming+=scene.quality.w*old[prev+1u].rgb;
        }
        var bounce=vec3f(0.);
        if hit.y>=72. {
            let material=cells[u32(hit.y)-72u];
            bounce=incoming*unpack4x8unorm(material.x).rgb+16.*unpack4x8unorm(material.y).rgb;
        }else{
            bounce=incoming*scene.boxes[u32(hit.y)+2u].rgb;
        }
        sum+=bounce;
        moment+=dir*dot(bounce,vec3f(0.2126,0.7152,0.0722));
    }
    next[index]=vec4f(p,1.+f32(mask));
    // First directional moment of luminance. Three signed components
    // packed as a 24-bit integer remain exact in a float uniform.
    let history=select(0.,select(0.35,0.85,sparse),reuse && !edited);
    let packed=u32(old[index+1u].w);
    let previous=(vec3f(vec3u(packed,packed>>8u,packed>>16u)&vec3u(255))-127.)/127.;
    let direction=mix(moment/max(1e-6,dot(sum,vec3f(0.2126,0.7152,0.0722))),previous,history);
    let encoded=dot(round(direction*127.)+127.,vec3f(1.,256.,65536.));
    next[index+1u]=vec4f(mix(sum/rays,old[index+1u].rgb,history),encoded);
}
