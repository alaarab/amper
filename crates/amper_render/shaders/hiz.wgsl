@fragment fn base(v: Screen) -> @location(0) f32 {
    return depth_at(vec2<i32>(v.position.xy));
}
@fragment fn reduce(v: Screen) -> @location(0) f32 {
    let size = vec2<i32>(textureDimensions(depth));
    let start = 2 * vec2<i32>(v.position.xy);
    // Odd source dimensions require overlapping footprints.
    let end = min(size, start + 2 + size % vec2(2));
    var z = 1.0;
    for (var y = start.y; y < end.y; y++) {
        for (var x = start.x; x < end.x; x++) {
            z = min(z, textureLoad(depth,vec2(x,y),0).r);
        }
    }
    return z;
}

// Keep thin occluders even when the first coverage sample sees the sky.
@group(0) @binding(4) var ms_depth: texture_depth_multisampled_2d;
@fragment fn base_msaa(v: Screen) -> @location(0) f32 {
    let pixel = vec2<i32>(v.position.xy);
    var z = 1.0;
    for (var i = 0; i < 4; i++) {
        z = min(z, textureLoad(ms_depth, pixel, i));
    }
    return z;
}

@group(0) @binding(5) var ms_color: texture_multisampled_2d<f32>;

// The ordinary MSAA resolve averages in uncovered samples at silhouettes.
// Trace against the color belonging to the minimum-depth surface instead.
struct OpaqueSamples {
    @location(0) color: vec4<f32>,
    @location(1) receivers: vec4<f32>,
}
@fragment fn nearest_color(v: Screen) -> OpaqueSamples {
    let pixel = vec2<i32>(v.position.xy);
    var z = 1.0;
    var nearest = 0;
    for (var i = 0; i < 4; i++) {
        let sample_z = textureLoad(ms_depth, pixel, i);
        if sample_z < z {
            z = sample_z;
            nearest = i;
        }
    }
    var receivers: vec4<f32>;
    var color: vec4<f32>;
    for (var i = 0; i < 4; i++) {
        let sample_color = textureLoad(ms_color, pixel, i);
        if i == nearest { color = sample_color; }
        var tag = sample_color.a;
        // Low six bits of a packed diffusion tag hold perceptual roughness. The mask drops the
        // sign bit, so the tag is not negated first: FXC cannot compile the bits of a negation
        // ("Negate modifier not allowed"), which failed this pipeline on D3D12.
        if tag < 0.0 {
            let rough = (bitcast<u32>(tag) >> 13u) & 63u;
            tag = f32(rough) / 63.0 * (254.0/255.0);
        }
        receivers[i] = tag;
    }
    return OpaqueSamples(color, receivers);
}
