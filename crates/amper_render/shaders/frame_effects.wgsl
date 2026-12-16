struct FrameEffects {
    view_projection: mat4x4<f32>,
    inverse_view_projection: mat4x4<f32>,
    eye: vec4<f32>,
    ao_settings: vec4<f32>, // radius, intensity, falloff, samples
    contact: vec4<f32>, // towards the sun, ray length in metres
    contact_fade: vec4<f32>, // shadow strength, fade scale, bias, optional combined cap
    ao_flags: vec4<u32>, // reconstruction quality, packed scene depth
    multiply: vec4<f32>, // linear tint, alpha
    mask_uv: vec4<f32>, // scale, offset
    scene_focus_rim: vec4<f32>,
    scene_tint_strength: vec4<f32>,
    scene_multiply_params: vec4<f32>,
    previous_vp: mat4x4<f32>,
    previous_inverse: mat4x4<f32>,
}
@group(0) @binding(3) var<uniform> effects: FrameEffects;
