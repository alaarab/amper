@group(0) @binding(0) var mask: texture_2d<f32>;

@fragment fn multiply(v: Screen) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(mask));
    let uv = clamp(v.uv * effects.mask_uv.xy + effects.mask_uv.zw, vec2(0.0), vec2(1.0));
    let pixel = min(vec2<i32>(uv * vec2<f32>(dims)), dims - 1);
    let coverage = clamp(textureLoad(mask, pixel, 0).r, 0.0, 1.0);
    let amount = clamp(effects.multiply.a, 0.0, 1.0) * coverage;
    return vec4(mix(vec3(1.0), effects.multiply.rgb, amount), 1.0);
}
