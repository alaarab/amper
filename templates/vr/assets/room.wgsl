// A 5 m square training court with 50 cm floor markings and padded rails.
fn court(origin: vec3f, dir: vec3f) -> vec4f {
    let side = select(vec3f(-2.5,0,-2.5),vec3f(2.5,3.2,2.5),dir>vec3f(0));
    let t = (side-origin)/dir;
    let depth = min(min(t.x,t.y),t.z);
    let p = origin + dir*depth;
    let aqua = vec3f(.03,.63,.6);
    var color = vec3f(.075,.21,.29);
    if depth == t.y {
        let g = abs(fract(p.xz*2.+.5)-.5);
        let line = 1.-smoothstep(.006,.014+depth*.002,min(g.x,g.y));
        let radius = length(p.xz);
        color = mix(vec3f(.025,.072,.14),vec3f(.05,.23,.27),line);
        if abs(radius-1.55)<.023 || abs(radius-1.67)<.009 { color = aqua; }
        for(var n=0;n<3;n++) {
            color *= .54 + .46*smoothstep(.03,.24,distance(p.xz,scene.spheres[n].xz));
        }
        if dir.y>0. { color = vec3f(.5,.72,.79); }
    } else {
        let u = select(p.x,p.z,depth==t.x);
        let frame = abs(fract(u+.5)-.5);
        if p.y>.85 && p.y<2.86 && frame<.46 {
            color = mix(vec3f(.8,.96,.95),vec3f(.1,.54,.81),smoothstep(.9,2.8,p.y));
            let ridge = 1.17+.38*abs(sin(u*3.4))+ .12*cos(u*6.);
            if p.y<ridge {color = vec3f(.1,.46,.53);}
        }
        if p.y<.78 {color = vec3f(.025,.082,.15)+.03*step(.02,frame);}
        if abs(p.y-.73)<.027 || p.y<.06 {color=mix(aqua,vec3f(1.,.5,.02),scene.feedback.x);}
        if depth==t.z && p.z<0. {
            let r=distance(vec2f(u,p.y),vec2f(0.,1.48));
            if r<.59 { color=vec3f(.015,.055,.12); }
            if abs(r-.46)<.025 || abs(r-.29)<.014 || r<.11 {color=mix(aqua,vec3f(1.,.5,.02),scene.feedback.x);}
        }
    }
    return vec4f(color,depth);
}
