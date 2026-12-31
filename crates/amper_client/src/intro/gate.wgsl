struct Params { center: vec2f, scale: f32, t: f32, light: f32, opacity: f32, cue: f32, pad: f32, corner: vec2f, spare: vec2f }
@group(0) @binding(0) var<uniform> u: Params;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

@vertex fn vertex(@builtin(vertex_index) i:u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u)*4.-1.,f32(i & 2u)*2.-1.,0.,1.);
}

const coal = vec3f(18,15,14);
const iron = vec3f(33,27,24);
const raised = vec3f(51,40,32);
const bronze = vec3f(168,135,96);
const gold = vec3f(237,187,112);
const glint = vec3f(255,218,152);
const paper = vec3f(246,239,222);
fn sdf(p:vec2f) -> f32 {
    return (textureSampleLevel(atlas,linear_sampler,p/vec2f(1536,512),0.).r*255.-128.)/8.;
}
fn edge(d:f32) -> f32 { return smoothstep(-.68,.68,d*u.scale); }
fn bell(x:f32) -> f32 { return exp(-x*x); }

fn linear(c:vec3f) -> vec3f {
    return pow((c/255.+.055)/1.055,vec3f(2.4));
}
fn rivet(base:vec3f, q:vec2f, radius:f32, opacity:f32) -> vec3f {
    let d=(radius-abs(q.x)-abs(q.y))*.7071;
    let rim=max(.65*radius/8.,.55/u.scale);
    let face=mix(coal,gold,edge(d-radius*.39));
    return mix(base,mix(face,bronze,edge(rim-abs(d))),opacity*edge(d+rim));
}

@fragment fn fragment(@builtin(position) pixel:vec4f) -> @location(0) vec4f {
    let p=(pixel.xy-u.center)/u.scale;
    let t=u.t;
    if u.light<=0. { return vec4f(linear(coal),u.opacity); }
    let g=p+vec2f(0,65);
    let r=length(g*vec2f(.87,1.));
    let glow=smoothstep(.1,.45,t)*(1.-.18*smoothstep(.9,1.9,t));
    let halo=mix(linear(iron),linear(raised),bell(r/155.));
    let bg=mix(linear(coal),halo,glow*bell(r/390.));
    var c=255.*(1.055*pow(bg,vec3f(1./2.4))-.055);
    let shine=bell((p.x+p.y*.32-mix(-240.,240.,smoothstep(1.54,2.23,t)))/50.);
    if all(abs(g)<vec2f(102.)) {
        let field=textureSampleLevel(atlas,linear_sampler,(g*2.5+256.)/vec2f(1536,512),0.).rg;
        let d=(field.r*255.-128.)/7.5;
        let forged=t-(.21+field.g*255./400.);
        // Project onto the 3:2 roof. Keep the two lips apart through
        // frame 50, with 12 physical pixels per side left at 1080p on 48.
        let along=abs(g.x)*1.20185;
        let depth=(g.y+81.6-abs(g.x)*.666667)*.83205;
        let lip=along/(1.+.18*bell((depth-18.)/12.));
        let join=t-.850+lip*.0045+.25*smoothstep(38.,62.,along);
        // Separate the two arches in slope coordinates, including the
        // underside of the roof. Crossfade only the spill in the open gap.
        let outer=min(forged,join);
        let age=select(forged,outer,depth<47.);

        let front=age*360.;
        let coverage=edge(d);
        let ghost=edge(.695-abs(d))*smoothstep(.145,.235,t);
        c=mix(c,bronze,.31*ghost);
        let heat=mix(bell(outer*360./11.),bell(forged*360./11.),smoothstep(42.,52.,depth));
        let spill=bell(min(d,0.)/9.)*heat*smoothstep(-16.,-5.,d);
        c+=vec3f(56,31,11)*spill;
        // A four-pixel glint travels out from the weld. Feather the leading
        // edge along each slope, then let the light ring for 55 ms.
        let strike=t-.850-.050*clamp(along/103.84,0.,1.);
        let roof=1.-smoothstep(-28.,-12.,g.y);
        let seam=edge(3.7037-depth);
        let wave=smoothstep(-.007,0.,strike)*exp(-max(strike,0.)/.055);
        let hit=select(0.,wave*roof*mix(.28,1.,seam),t>=.850);
        let base=mix(gold,bronze,.25*smoothstep(-82.,77.,g.y));
        let slope=abs(g.y+81.6+g.x*.666667)*.832;
        let lintel=abs(g.y-33.6);
        let bevel=max(edge(1.85-slope)*step(g.x,0.)*roof,
                      edge(1.85-lintel)*step(abs(g.x),10.));
        let metal=mix(base,glint,.55*bevel);
        let cooling=1.-smoothstep(.010,.080,age);
        let face=mix(metal,glint,max(max(cooling,hit),shine*.28));
        c=mix(c,face,coverage*edge(front));
    }
    let flash=t-.850;
    if flash>=0. && flash<.15 {
        let apex=g+vec2f(0,81.6);
        let streak=bell(apex.y/1.1)*bell(apex.x/45.5);
        let bloom=bell(length(apex)/23.);
        let flare=exp(-flash/.055)*(1.-smoothstep(.095,.15,flash));
        c=mix(c,glint,flare*(.48*streak+.44*bloom));
    }
    let reveal=smoothstep(1.,1.45,t);
    let y=p.y-91.-8.*(1.-reveal);
    if abs(y)<39. && reveal>0. {
        let widths=array<f32,9>(123,165,113,117,126,146,123,104,104);
        let gap=38.*(1.+.04*pow(clamp((1.35-t)/.4,0.,1.),3.));
        var x=-(1121.+8.*gap)*.5;
        for(var i=0;i<9;i++){
            let dx=p.x/.34-x-widths[i]*.5;
            if abs(dx)<95. {
                let uv=vec2f(512.+f32(i%5)*192.+96.+dx,f32(i/5)*224.+112.+y/.34);
                c=mix(c,mix(paper,glint,.25*shine),edge(sdf(uv)*.34)*reveal);
            }
            x+=widths[i]+gap;
        }
    }
    let rule=smoothstep(1.04,1.55,t);
    let rp=vec2f(abs(p.x)-198.*rule,p.y-152.);
    let width=max(1.1574,1./u.scale);
    c=mix(c,bronze,.75*rule*edge(width-abs(rp.y))*edge(-rp.x));
    c=rivet(c,rp,7.407,rule);
    if abs(p.x)<310. && abs(p.y)<240. && t>.7 && t<1.55 {
        for(var i=0;i<7;i++){
            let k=f32(i);
            let age=(t-.72-fract(k*.618)*.33);
            let ember=vec2f(sin(k*2.4+1.)*(131.+k*18.)+15.*age,18.-k*13.-age*(74.+k*7.));
            let v=p-ember;
            c+=gold*.54*(1.-smoothstep(1.20,1.55,t))*exp(-dot(v,v)*.59)*smoothstep(0.,.3,age)*(1.-smoothstep(.45,1.05,age));
        }
    }
    // The logo stands still while a game takes long. The rivet in the corner breathes.
    let q=(pixel.xy-u.corner)/u.scale;
    c=rivet(c,q,9.135,u.cue*(.79+.21*cos(6.2831853*(t-3.18)/1.9)));
    // Sample fixed blue noise at physical resolution, after scaling.
    // Limit it to one display code and preserve the flat coal endpoints.
    let tile=vec2i(1440,0)+vec2i(pixel.xy)%vec2i(64);
    let noise=textureLoad(atlas,tile,0).g;
    let dither=(2.*noise-1.)*glow*u.light*(1.-smoothstep(300.,730.,r));
    return vec4f(linear(mix(coal,c,u.light)+dither),u.opacity);
}
