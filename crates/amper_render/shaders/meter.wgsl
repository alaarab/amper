@group(0) @binding(3) var result: texture_storage_2d<rgba8unorm, write>;
var<workgroup> logs: array<f32, 256>;

@compute @workgroup_size(16, 16)
fn meter(@builtin(local_invocation_index) i: u32, @builtin(local_invocation_id) id: vec3<u32>) {
    logs[i] = meter_log((vec2<f32>(id.xy) + 0.5) / 16.0);
    for (var step = 128u; step > 0u; step >>= 1u) {
        workgroupBarrier();
        if i < step { logs[i] += logs[i + step]; }
    }
    if i == 0u { textureStore(result, vec2(0), adapt(logs[0] / 256.0)); }
}
