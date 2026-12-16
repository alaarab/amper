@group(0) @binding(1) var depth: texture_2d<f32>;
fn unpack_depth(value: vec3<f32>) -> f32 {
    if effects.ao_flags.y != 0u {
        return dot(value, vec3(16711680.0, 65280.0, 255.0)) / 16777215.0;
    }
    return value.r;
}

fn depth_at(pixel: vec2<i32>) -> f32 {
    return unpack_depth(textureLoad(depth, pixel, 0).rgb);
}
