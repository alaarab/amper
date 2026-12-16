@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var bilinear: sampler;
@group(0) @binding(2) var spread: texture_2d<f32>;
@group(0) @binding(3) var<uniform> bloom: vec4<f32>; // radius, scale, scatter, clamp

fn read(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(image, bilinear, uv, 0.0).rgb;
}

@fragment fn downsample(v: Screen) -> @location(0) vec4<f32> {
    // At quarter resolution four bilinear taps cover a 4x4 tile uniformly.
    let h = 0.5 * bloom.y / vec2<f32>(textureDimensions(image));
    let k = vec2(h.x, -h.y);
    let sum = read(v.uv+h) + read(v.uv-h) + read(v.uv+k) + read(v.uv-k);
    return vec4(min(sum * 0.25, vec3(bloom.w)), 1.0);
}

fn coarse(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(spread, bilinear, uv, 0.0).rgb;
}

@fragment fn upsample(v: Screen) -> @location(0) vec4<f32> {
    let h = 0.5 * bloom.x / vec2<f32>(textureDimensions(spread));
    let k = vec2(h.x, -h.y);
    let x = vec2(2.0*h.x, 0.0);
    let y = vec2(0.0, 2.0*h.y);
    let sum = coarse(v.uv+x) + coarse(v.uv-x) + coarse(v.uv+y) + coarse(v.uv-y)
        + 2.0 * (coarse(v.uv+h) + coarse(v.uv-h) + coarse(v.uv+k) + coarse(v.uv-k));
    return vec4(mix(read(v.uv), sum / 12.0, bloom.z), 1.0);
}

// Filter before averaging so a one-pixel highlight survives every tile phase.
@fragment fn extract(v: Screen) -> @location(0) vec4<f32> {
    return highlights(v, false);
}

@fragment fn extract_weighted(v: Screen) -> @location(0) vec4<f32> {
    return highlights(v, true);
}

fn highlights(v: Screen, weighted: bool) -> vec4<f32> {
    let width = i32(bloom.y * 2.0);
    // Center partial tiles on the same normalized grid used for upsampling.
    let origin = vec2<i32>(floor(v.uv * vec2<f32>(textureDimensions(image)) - vec2(bloom.y) + 0.5));
    let last = vec2<i32>(textureDimensions(image)) - 1;
    var sum = vec3(0.0);
    for (var y = 0; y < width; y++) {
        for (var x = 0; x < width; x++) {
            let pixel = origin + vec2(x, y);
            if any(pixel < vec2(0)) || any(pixel > last) { continue; }
            let sample_color = textureLoad(image, pixel, 0);
            let rgb = sample_color.rgb;
            let mask = select(1.0, saturate(sample_color.a), weighted);
            let peak = max(max(rgb.r, rgb.g), rgb.b);
            let weight = clamp(peak - 0.75, 0.0, bloom.w) / max(peak, 0.75);
            sum += rgb * weight * mask;
        }
    }
    return vec4(sum / f32(width * width), 1.0);
}
