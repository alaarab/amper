struct Params { center: vec2f, scale: f32, t: f32, light: f32, opacity: f32, pad: vec2f }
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

@fragment fn fragment(@builtin(position) pixel:vec4f) -> @location(0) vec4f {
    let p=(pixel.xy-u.center)/u.scale;
    let t=u.t;
    let g=p+vec2f(0,65);
    let r=length(g*vec2f(.87,1.));
    let glow=smoothstep(.1,.45,t)*(1.-.18*smoothstep(.9,1.9,t));
    var c=mix(coal,mix(iron,raised,bell(r/155.)),glow*bell(r/390.));
    let hit=bell((t-.87)/.085);
    c+=vec3f(42,28,10)*hit*bell(r/121.);
    let shine=bell((p.x+p.y*.32-mix(-240.,240.,smoothstep(1.54,2.23,t)))/50.);
    if all(abs(g)<vec2f(100.)) {
        let d=sdf(g*2.5+256.)/2.5;
        let level=g.y-mix(83.,-91.,smoothstep(.25,.85,t));
        let hot=bell(level/8.)*(1.-smoothstep(.78,.85,t));
        let metal=mix(bronze,gold,.86+.14*smoothstep(0.,5.,d));
        let lit=mix(metal,glint,clamp(hot+hit+shine*.44,0.,1.));
        c+=vec3f(38,19,5)*hot*bell(min(d,0.)/6.)*smoothstep(.25,.37,t);
        c=mix(c,lit,edge(d)*smoothstep(-2.,2.,level));
    }
    let sweep=smoothstep(.81,1.11,t);
    c+=vec3f(96,68,33)*bell((g.y+7.)/1.45)*bell((g.x+220.-440.*sweep)/90.)*bell((t-.94)/.094);
    let reveal=smoothstep(.95,1.60,t);
    let y=p.y-91.-8.*(1.-reveal);
    if abs(y)<39. && reveal>0. {
        let widths=array<f32,9>(123,165,113,117,126,146,123,104,104);
        let gap=mix(75.,38.,reveal);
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
    let rule=smoothstep(1.04,1.60,t);
    let rp=vec2f(abs(p.x)-198.*rule,p.y-152.);
    if abs(rp.y)<9. {
        let width=max(.55,.45/u.scale);
        c=mix(c,bronze,rule*edge(width-abs(rp.y))*edge(-rp.x));
        if abs(rp.x)<8. {
            let outer=sdf(vec2f(1344,352)+rp*8.)/8.;
            let inner=sdf(vec2f(1472,352)+rp*8.)/8.;
            c=mix(c,coal,edge(outer)*rule);
            c=mix(c,bronze,edge(width-abs(outer))*rule);
            c=mix(c,gold,edge(inner)*rule);
        }
    }
    if abs(p.x)<310. && abs(p.y)<240. && t>.7 {
        for(var i=0;i<7;i++){
            let k=f32(i);
            let age=(t-.72-fract(k*.618)*.89);
            let ember=vec2f(sin(k*2.4+1.)*(131.+k*18.)+15.*age,18.-k*13.-age*(74.+k*7.));
            let v=p-ember;
            c+=gold*.54*exp(-dot(v,v)*.59)*smoothstep(0.,.3,age)*(1.-smoothstep(.45,1.05,age));
        }
    }
    let rgb=mix(coal,c,u.light)/255.;
    return vec4f(pow((rgb+.055)/1.055,vec3f(2.4)),u.opacity);
}
