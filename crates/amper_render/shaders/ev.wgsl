// WebGL2 lacks packUnorm4x8. Preserve the float bits through an RGBA8 target.
fn decode_ev(pixel: vec4<f32>) -> f32 {
    let b = vec4<u32>(round(pixel * 255.0));
    return bitcast<f32>(b.x | (b.y << 8u) | (b.z << 16u) | (b.w << 24u));
}
