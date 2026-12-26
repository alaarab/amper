@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var previous: texture_2d<f32>;
struct Settings {
    // Lowest and highest EV, weight of this reading, unused.
    limits: vec4<f32>,
    // The measured part of the scene in pixels: left, top, width, height.
    area: vec4<f32>,
}
@group(0) @binding(2) var<uniform> settings: Settings;

fn meter_log(uv: vec2<f32>) -> f32 {
    let pixel = vec2<i32>(settings.area.xy + uv * settings.area.zw);
    let rgb = textureLoad(scene, pixel, 0).rgb;
    return log2(max(dot(rgb, vec3(0.2126, 0.7152, 0.0722)), 0.0000152587890625));
}

// Keep all 32 bits of EV across frames, including on RGBA8-only adapters.
// The first frame has weight one and a zero-initialized history texture.
fn adapt(mean_log: f32) -> vec4<f32> {
    let old = decode_ev(textureLoad(previous, vec2(0), 0));
    let desired = clamp(log2(0.18) - mean_log, settings.limits.x, settings.limits.y);
    let ev = old + (desired - old) * settings.limits.z;
    let b = bitcast<u32>(ev);
    let bytes = vec4(b, b >> 8u, b >> 16u, b >> 24u) & vec4(255u);
    return vec4<f32>(bytes) / 255.0;
}
