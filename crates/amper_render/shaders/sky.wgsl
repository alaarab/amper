struct SkyView {
    inverse_clip: mat4x4<f32>,
    sun: vec4<f32>,
    energy_mode: vec4<f32>,
    zenith: vec4<f32>,
    horizon: vec4<f32>,
    ground: vec4<f32>,
    beta: vec4<f32>,
}
@group(0) @binding(0) var<uniform> sky: SkyView;
@group(0) @binding(1) var sky_map: texture_2d<f32>;
@group(0) @binding(2) var sky_sampler: sampler;

// On the far plane, so that everything drawn before it hides it.
@vertex fn behind(@builtin(vertex_index) index: u32) -> Screen {
    var screen = fullscreen_triangle(index);
    screen.position.z = 1.0;
    return screen;
}

@fragment fn background(input: Screen) -> @location(0) vec4<f32> {
    let xy = input.uv * vec2(2., -2.) + vec2(-1., 1.);
    let a = sky.inverse_clip * vec4(xy, 0., 1.);
    let b = sky.inverse_clip * vec4(xy, 1., 1.);
    let ray = normalize(b.xyz * a.w - a.xyz * b.w);
    let mu = clamp(dot(ray, sky.sun.xyz), -1., 1.);
    let edge = max(fwidth(mu), 1e-7);
    let disk = select(0., smoothstep(sky.sun.w-edge, sky.sun.w+edge, mu), ray.y > 0.);
    let light = sky.energy_mode.rgb;
    var c: vec3<f32>;
    if sky.energy_mode.w == 0. {
        let uv = vec2(0.5 + atan2(ray.x, -ray.z) / 6.2831853, acos(clamp(ray.y,-1.,1.)) / 3.14159265);
        c = textureSampleLevel(sky_map, sky_sampler, uv, 0.).rgb;
    } else if sky.energy_mode.w == 1. {
        let pole = select(sky.ground.rgb, sky.zenith.rgb, ray.y >= 0.);
        c = light * (mix(sky.horizon.rgb, pole, sqrt(abs(ray.y))) + vec3(8.*disk));
    } else {
        let y = max(ray.y, 0.);
        var scatter: vec3<f32>;
        if sky.energy_mode.w == 2. {
            scatter = textureSampleLevel(sky_map, sky_sampler, vec2((256.*y+0.5)/257.,0.5),0.).rgb;
        } else {
            scatter = vec3(1.) - exp(-sky.beta.rgb * inverseSqrt(y*y+0.0016));
        }
        let r = sky.zenith.rgb * 0.75 * (1.+mu*mu);
        let g = 0.76;
        let m = sky.beta.w*(1.-g*g)/pow(1.+g*g-2.*g*mu,1.5);
        let night = vec3(0.002,0.004,0.015);
        let air = night + light * scatter * (r+vec3(m)) / max(sky.beta.rgb,vec3(1e-6))*1.35;
        let ground = night*0.4 + light*vec3(0.075,0.058,0.047);
        c = mix(air,ground,clamp(-ray.y*6.,0.,1.)) + light*10.*disk;
    }
    // Scene attachments take linear radiance. Post applies exposure and
    // tonemapping before the presentation target encodes sRGB.
    return vec4(c, sky.ground.w);
}
