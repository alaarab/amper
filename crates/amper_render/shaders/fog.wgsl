struct Volume {
    center_density: vec4<f32>,
    extent_shape: vec4<f32>,
    edge_noise: vec4<f32>,
}
struct Atmosphere {
    previous: mat4x4<f32>,
    previous_inverse: mat4x4<f32>,
    height: vec4<f32>, // density, base, falloff, range
    ambient: vec4<f32>, // rgb, sun gain
    control: vec4<f32>, // packed depth, history, jitter, volume count
    volumes: array<Volume, 8>,
}
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<uniform> fog: Atmosphere;

fn unproject(inv: mat4x4<f32>, uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let h = inv * vec4(uv * vec2(2.0,-2.0) + vec2(-1.0,1.0), depth, 1.0);
    return h.xyz / max(h.w, 1e-7);
}

fn height_density(y: f32) -> f32 {
    return fog.height.x * exp(clamp((fog.height.y-y)*fog.height.z,-40.0,10.0));
}

// Mean of exp(x) along a segment, including its constant-density tails.
// Integrate the tails explicitly so two saturated endpoints cannot cancel.
fn mean_density(y: f32, dy: f32) -> f32 {
    let x = (fog.height.y-y)*fog.height.z;
    let span = abs(dy*fog.height.z);
    if span < 0.001 { return height_density(y+0.5*dy); }
    let lo = min(x,x-dy*fog.height.z);
    let hi = max(x,x-dy*fog.height.z);
    if lo >= 10.0 || hi <= -40.0 { return height_density(y); }
    let body = exp(min(hi,10.0))-exp(max(lo,-40.0));
    let tails = max(hi-10.0,0.0)*exp(10.0) + max(-40.0-lo,0.0)*exp(-40.0);
    return fog.height.x*(body+tails)/span;
}
