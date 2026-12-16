// D3D12's FXC inlines every call and turns each early return, break and continue
// into flags over the rest of the function, and its optimizer time grows much
// faster than the code it is given. The three functions below have one exit
// each, which costs nothing when the shader runs.
//
// One call site costs the other compilers: a grid offset that is a constant
// at each of two calls renders measurably faster than one call in a loop. So
// D3D12 shader modules alone set this constant (`d3d12_wgsl`), and reach
// `gi_volume_sample` once per `gi_sample`, and `gi_sample` once for a
// surface and its indirect light view. Every other backend keeps two calls.
// `ci/fxc-check.sh` holds every shader to a compile-time budget.
const GI_SHARED_CALL = false;

// Resolve only visible corners. A depth moment cannot distinguish the two
// sides of an arbitrarily thin partition, so test the actual segment.
fn gi_visible(offset:u32,p:vec3f, d:vec3f, normal:vec3f, candidates:u32,receiver:vec3f)->bool {
    var visible=true;
    let grid=frame.gi[offset+332u];
    if grid.w>0. {
        let local=(receiver-grid.xyz)/grid.w;
        let target_local=(p+d-grid.xyz)/grid.w;
        // In the central eight blocks resolve at full voxel resolution.
        // Endpoints there skip only the actual surface cells.
        let fine=all(min(local,target_local)>=vec3f(4.)) && all(max(local,target_local)<vec3f(12.));
        let surface=select(local,(local-4.)*2.,fine);
        let segment=(target_local-local)*select(1.,2.,fine);
        let base=offset+select(333u,377u,fine);
        // When the receiver is in a conservative shell, move the start
        // toward the free side. A diagonal segment can otherwise hit the
        // very same wall again in the next tangential cell.
        var bias=vec3f(0.);
        let cell=floor(surface);
        if all(cell>=vec3f(0.)) && all(cell<vec3f(16.)){
            let b=u32(cell.x+16.*cell.y+256.*cell.z);
            let flags=u32(frame.gi[base+b/96u][(b/24u)%4u]);
            if (flags&(1u<<(b%24u)))!=0u {
                bias=normal*min(1.001,dot(segment,normal));
            }
        }
        let start=surface+bias;
        let delta=segment-bias;
        let steps=u32(ceil(max(abs(delta.x),max(abs(delta.y),abs(delta.z)))*2.));
        for(var j=1u;j<steps && visible;j++){
            let c=floor(start+delta*(f32(j)/f32(steps)));
            // Do not self-shadow a receiver or a probe in a partially
            // occupied block. Test intervening blocks only.
            if !(all(c==floor(start)) || all(c==floor(start+delta)) || any(c<vec3f(0.)) || any(c>=vec3f(16.))) {
                let block=u32(c.x+16.*c.y+256.*c.z);
                let bits=u32(frame.gi[base+block/96u][(block/24u)%4u]);
                if (bits&(1u<<(block%24u)))!=0u {visible=false;}
            }
        }
    }
    if visible && candidates!=0u {
        let inv=1./select(d,vec3f(1e-8),abs(d)<vec3f(1e-8));
        for(var bits=candidates;bits!=0u && visible;bits&=bits-1u){
            // GLSL ES 3.00 lacks findLSB. The isolated low bit is an exact power of two.
            let i=4u+3u*u32(round(log2(f32(bits&(0u-bits)))));
            let a=(frame.gi[i].xyz-p)*inv;
            let b=frame.gi[i+1u].xyz*abs(inv);
            let lo=a-b;
            let hi=a+b;
            if max(1e-6,max(lo.x,max(lo.y,lo.z)))<min(1.,min(hi.x,min(hi.y,hi.z))) {visible=false;}
        }
    }
    return visible;
}

fn gi_volume_sample(offset:u32,world:vec3f, normal:vec3f)->vec4f {
    // The second grid shares the first grid's 72 blocker rows.
    let payload=select(0u,348u,offset!=0u);
    var sample=vec4f(0.);
    if frame.gi[offset+3].y!=0. {
        // A rasterized wall coincident with a volume face can land a few
        // ulps outside. Test the receiver on the lit side of the wall.
        let bias=min(0.001,frame.gi[offset+2].w*0.01);
        let p=world+normal*bias;
        // Keep coincident wall faces lit. Fade over the last half-cell of
        // interpolation support outside the authored bounds.
        let beyond=abs(p-frame.gi[offset].xyz)-frame.gi[offset+1].xyz;
        let border=1.-smoothstep(0.,frame.gi[offset+2].w*0.5,max(beyond.x,max(beyond.y,beyond.z)));
        if !(border<=0.) {
            // At an authored boundary the conservative surface shell can occupy
            // two or three adjoining cells. Start voxel tests inside that shell
            // on every coincident face. Keep analytic wall tests at the receiver.
            let interior=max(frame.gi[offset+1].xyz-vec3f(frame.gi[offset+2].w*0.51),vec3f(0.));
            let center=frame.gi[offset].xyz;
            let receiver=select(p,clamp(p,center-interior,center+interior),all(beyond<=vec3f(0.)));
            var result=vec3f(0.);
            var remaining=1.;
            var marked=false;
            for(var level=0u;level<u32(frame.gi[offset+3].y)/64u && remaining!=0. && !marked;level++){
                let spacing=frame.gi[offset+2].w*select(1.,3.,level==1u);
                // Shift interpolation support into the lit hemisphere. A floor
                // passing through a probe plane should still sample the row above it.
                let grid=(p-frame.gi[offset+0].xyz)/spacing-0.5+normal*0.28;
                let radius=max(frame.gi[offset+1].xyz/spacing-2.,vec3f(0.));
                let anchor=clamp((frame.gi[offset+2].xyz-frame.gi[offset+0].xyz)/spacing,-radius,radius);
                let origin=round(anchor)-2.;
                // The blend follows the continuous eye. On fixed axes keep full coverage.
                let edge=abs(grid-normal*0.28+0.5-anchor)*smoothstep(vec3f(0.),vec3f(0.5),radius);
                let blend=1.-smoothstep(1.,1.5,max(edge.x,max(edge.y,edge.z)));
                if !(blend<=0.) {
                    var sum=vec3f(0.);
                    var weight=0.;
                    for(var j=0u;j<8u && !marked;j++){
                        let bit=vec3u(j,j>>1u,j>>2u)&vec3u(1);
                        let cell=floor(grid)+vec3f(bit);
                        if !(any(cell<origin)||any(cell>origin+3.)) {
                            let c=vec3u(vec3i(cell)&vec3i(3));
                            let idx=76u+128u*level+2u*(c.x+4u*c.y+16u*c.z);
                            let probe=frame.gi[payload+idx];
                            let delta=probe.xyz-p;
                            if !(probe.w==0. || dot(delta,normal)<0. || !gi_visible(payload,p,delta,normal,u32(probe.w)-1u,receiver)) {
                                let w=smoothstep(vec3f(0.),vec3f(1.),1.-abs(cell-grid));
                                // Fade grazing probes instead of abruptly dropping a bright
                                // neighbour when a sloped surface crosses its tangent plane.
                                let facing=smoothstep(0.,spacing*0.2,dot(delta,normal));
                                let f=w.x*w.y*w.z*facing;
                                let sample_gi=frame.gi[payload+idx+1u];
                                let packed=u32(sample_gi.w);
                                let direction=(vec3f(vec3u(packed,packed>>8u,packed>>16u)&vec3u(255))-127.)/127.;
                                sum+=sample_gi.rgb*f*max(0.,1.+dot(normal,direction));
                                weight+=f;
                                marked=frame.gi[offset+1].w==2. && length(delta-normal*dot(normal,delta))<spacing*0.065;
                            }
                        }
                    }
                    if weight>0.00001 && !marked {
                        let confidence=blend*smoothstep(0.,0.08,weight);
                        result+=sum*(remaining*confidence/weight);
                        remaining*=1.-confidence;
                    }
                }
            }
            sample=select(vec4f(result*frame.gi[offset+0].w,1.-remaining)*border,vec4f(1.,0.75,0.1,1.),marked);
        }
    }
    return sample;
}


// Use the finest grid containing this receiver. A column needs terrain
// and no mesh cells. Analytic boxes are tested against the upward ray.
fn terrain_sky(world:vec3f)->vec3f {
    var open=true;
    for(var i=0u;i<u32(frame.gi[3].x) && open;i++){
        let delta=world-frame.gi[4u+3u*i].xyz;
        let half_size=frame.gi[5u+3u*i].xyz;
        open=!(all(abs(delta.xz)<=half_size.xz) && delta.y<half_size.y);
    }
    var sky=vec3f(0.);
    var found=!open;
    for(var level=0u;level<2u && !found;level++){
        let base=level*348u;
        let grid=frame.gi[base+332u];
        if !(grid.w<=0.) {
            let local=(world-grid.xyz)/(2.*grid.w);
            if !(any(local<vec3f(0.)) || any(local>=vec3f(8.))) {
                let bit=u32(local.x)+8u*u32(local.z);
                let row=select(375u+bit/24u,419u,bit>=48u);
                let mask=u32(frame.gi[base+row].w);
                if (mask & (1u<<(bit%24u)))!=0u {sky=frame.gi[base+376u].rgb;}
                found=true;
            }
        }
    }
    return sky;
}

// A constant grid offset at each call.
fn gi_sample_split(world:vec3f,normal:vec3f)->vec3f {
    let first=gi_volume_sample(0u,world,normal);
    if frame.gi[423].y==0. { return first.rgb; }
    // Automatic far coverage fills exactly the portion left by the near
    // cascades. Both grids scroll without an authored boundary.
    if frame.gi[423].z>0. {
        if first.a>=1. {return first.rgb;}
        let far=gi_volume_sample(420u,world,normal);
        // Fill only the uncovered solid angle of a bare heightfield.
        // The cosine-weighted sky estimate vanishes on downward faces.
        let sky=terrain_sky(world)*frame.gi[0].w*max(0.,normal.y);
        return first.rgb+(1.-first.a)*(far.rgb+(1.-far.a)*sky);
    }
    let distance_inside=frame.gi[421].xyz-abs(world-frame.gi[420].xyz);
    let fade=smoothstep(0.,frame.gi[422].w,min(distance_inside.x,min(distance_inside.y,distance_inside.z)));
    if fade==0. {return first.rgb;}
    let second=gi_volume_sample(420u,world,normal);
    if second.a==0. {return first.rgb;}
    return first.rgb*(1.-fade*second.a)+second.rgb*fade;
}

// The same result through one call to `gi_volume_sample`.
fn gi_sample_shared(world:vec3f,normal:vec3f)->vec3f {
    // Automatic far coverage fills exactly the portion left by the near
    // cascades. Both grids scroll without an authored boundary.
    let automatic=frame.gi[423].z>0.;
    var first=vec4f(0.);
    var second=vec4f(0.);
    var fade=0.;
    var both=false;
    var more=true;
    for(var grid=0u;grid<select(2u,1u,frame.gi[423].y==0.) && more;grid++){
        if grid==1u {
            if automatic {
                more=!(first.a>=1.);
            } else {
                let distance_inside=frame.gi[421].xyz-abs(world-frame.gi[420].xyz);
                fade=smoothstep(0.,frame.gi[422].w,min(distance_inside.x,min(distance_inside.y,distance_inside.z)));
                more=fade!=0.;
            }
        }
        if more {
            let sample=gi_volume_sample(420u*grid,world,normal);
            if grid==0u {first=sample;} else {second=sample; both=true;}
        }
    }
    var gi=first.rgb;
    if both {
        if automatic {
            // Fill only the uncovered solid angle of a bare heightfield.
            // The cosine-weighted sky estimate vanishes on downward faces.
            let sky=terrain_sky(world)*frame.gi[0].w*max(0.,normal.y);
            gi=first.rgb+(1.-first.a)*(second.rgb+(1.-second.a)*sky);
        } else if second.a!=0. {
            gi=first.rgb*(1.-fade*second.a)+second.rgb*fade;
        }
    }
    return gi;
}

fn gi_sample(world:vec3f,normal:vec3f)->vec3f {
    if GI_SHARED_CALL { return gi_sample_shared(world,normal); }
    return gi_sample_split(world,normal);
}
