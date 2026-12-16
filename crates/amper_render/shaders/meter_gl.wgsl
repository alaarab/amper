// Fold the first two reductions into sampling. Each fragment covers a 4x4
// tile of the same 16x16 grid used by the compute path.
@fragment fn sample_log(v: Screen) -> @location(0) vec4<f32> {
    let origin = floor(v.position.xy) * 4.0;
    var sum = 0.0;
    for (var i = 0; i < 16; i++) {
        let pixel = origin + vec2<f32>(f32(i % 4), f32(i / 4));
        sum += meter_log((pixel + 0.5) / 16.0);
    }
    // The fallback scene is LDR. Encode its mean log luminance in [-16, 0].
    return vec4(1.0 + sum / 256.0);
}

@fragment fn finish_log(v: Screen) -> @location(0) vec4<f32> {
    var sum = 0.0;
    for (var i = 0; i < 16; i++) {
        sum += textureLoad(scene, vec2(i % 4, i / 4), 0).r;
    }
    return adapt(sum - 16.0);
}
