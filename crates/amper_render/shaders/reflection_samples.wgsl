// High reconstructs from the current coverage sample, even at silhouettes.
@group(0) @binding(1) var depth: texture_depth_multisampled_2d;
var<private> coverage_sample: u32;

fn depth_at(pixel: vec2<i32>) -> f32 {
    return textureLoad(depth, pixel, i32(coverage_sample));
}
