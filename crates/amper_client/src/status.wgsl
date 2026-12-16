// Signed distances in fractions of the pip radius. Y points up.
fn spark(p: vec2<f32>) -> f32 {
    let a = abs(p);
    return max(a.x,a.y) + 2.35 * min(a.x,a.y);
}

fn icon(id: i32, p: vec2<f32>) -> f32 {
    let x = abs(p.x);
    let y = p.y;
    switch id {
        case 0: { // stun
            return min(spark(p+vec2(0.21,0.02))-0.46,
                min(spark(p-vec2(0.28,0.31))-0.34, spark(p-vec2(0.32,-0.28))-0.28));
        }
        case 1: { // taunt: punch the exclamation out of a jagged badge
            let a = atan2(p.y,p.x);
            let d = length(p)-0.565-0.09*cos(7.0*a+1.5708);
            let cut = min(sd_box(p-vec2(0.0,0.17),vec2(0.125,0.22)),length(p+vec2(0.0,0.28))-0.13);
            return max(d,-cut);
        }
        case 2: {
            let diag = vec2(p.x+y,p.x-y)*0.7071;
            return min(spark(p)-0.68,spark(diag)-0.57);
        }
        case 3: { // crest with a ridge
            let d = max(max(x-0.51, y+0.32*x-0.6), max(-y+0.78*x-0.62,x-0.25*y-0.48));
            return max(d, -sd_box(p-vec2(0.0,0.08),vec2(0.065,0.32)));
        }
        case 4: { return min(sd_box(p,vec2(0.19,0.57)),sd_box(p,vec2(0.57,0.19))); }
        case 5: {
            return select(length(p+vec2(0.0,0.16))-0.45,0.84*x+0.54*y-0.364,y>0.08);
        }
        case 6,7: {
            let h = select(-y,y,id==7);
            return max(x-0.54,abs(h+0.84*x-0.24)-0.22);
        }
        default: { // depleted heal
            return abs(min(sd_box(p,vec2(0.15,0.52)),sd_box(p,vec2(0.52,0.15))))-0.065;
        }
    }
}

fn ground(v: Fragment,p: vec2<f32>,id: i32) -> vec4<f32> {
    let r = length(p);
    // Depth discontinuities at feet are not the width of a ground pixel.
    let aa = clamp(fwidth(r),0.001,0.036);
    let width = max(0.022,1.15*aa);
    var distance = abs(r-0.86)-width;
    if id == 3 {
        distance = min(distance,abs(r-0.735)-width*0.74);
    }
    if id == 5 {
        let phase = atan2(p.y,p.x)*2.54648;
        distance = max(distance, (abs(fract(phase)-0.5)-0.32)*0.34);
    }
    let ink = 1.0-smoothstep(-aa*0.55,aa*0.55,distance);
    let border = 1.0-smoothstep(-aa*0.65,aa*0.65,distance-max(aa*1.25,0.017));
    let fill = (1.0-smoothstep(0.86-aa,0.86+aa,r))*0.085;
    let alpha = mix(fill,0.97,border)*v.tint.a;
    let colour = mix(v.tint.rgb,vec3(0.004,0.007,0.015),border-ink);
    return vec4(colour*alpha,alpha);
}

fn shade(v: Fragment) -> vec4<f32> {
    let p = local_uv(v)*vec2(2.0,-2.0)+vec2(-1.0,1.0);
    let id = i32(v.data.x);
    if v.data.y>0.5 { return ground(v,p,id); }
    let aa = 0.55*fwidth(p.x);
    let r = length(p);
    let alpha = 1.0-smoothstep(0.96-aa,0.96+aa,r);
    let rim = 1.0-smoothstep(0.055-aa,0.055+aa,abs(r-0.845));
    let mark = 1.0-smoothstep(-aa,aa,icon(id,p));
    let plate = vec3(0.006,0.01,0.021);
    let colour = mix(mix(plate,v.tint.rgb,rim),v.tint.rgb,mark);
    return vec4(colour*alpha,alpha);
}
