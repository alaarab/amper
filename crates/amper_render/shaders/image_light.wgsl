// Sky reflections for a game's own material. Added when the source calls either function.
@group(1) @binding(26) var image_filter: sampler;
@group(1) @binding(30) var image_sky: texture_cube<f32>;

// Sky radiance along a unit ray, blurred for a perceptual roughness from 0 to 1.
// Black without a sky. Diffuse light from the same sky comes from sample_sh.
fn image_reflection(ray: vec3<f32>, roughness: f32) -> vec3<f32> {
    let lod = frame.sh[0].w;
    if lod > 0.0 {
        return textureSampleLevel(image_sky, image_filter, ray, clamp(roughness, 0.0, 1.0) * lod).rgb;
    }
    return select(sample_sh(ray), vec3(0.0), lod < 0.0);
}

// Reflected sky for a unit normal and a unit vector to the eye. `f0` is the colour facing the
// viewer: about 0.04 for paint, stone and cloth, the base colour for metal.
fn image_specular(n: vec3<f32>, view: vec3<f32>, f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    let rough = clamp(roughness, 0.0, 1.0);
    let nv = clamp(dot(n, view), 0.0001, 1.0);
    // Lazarov's fit of the split-sum table, as in the stock material.
    let c = rough * vec4(-1.0, -0.0275, -0.572, 0.022) + vec4(1.0, 0.0425, 1.04, -0.04);
    let a = min(c.x * c.x, exp2(-9.28 * nv)) * c.x + c.y;
    let ab = max(vec2(0.0), vec2(-1.04, 1.04) * a + c.zw);
    return image_reflection(reflect(-view, n), rough) * (f0 * ab.x + ab.y);
}
