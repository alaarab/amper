// Opposite pairs keep the centroid fixed as the filter grows. The outer
// search ring spans the maximum penumbra, the inner one catches thin casters.
const BLOCKER_DISK = array<vec2<f32>, 4>(
    vec2(2.5, 1.9), vec2(-1.9, 2.5), vec2(1.5, 1.5), vec2(-1.5, 1.5));
const FILTER_DISK = array<vec2<f32>, 6>(
    vec2(1.0, 0.9), vec2(-0.9, 1.0), vec2(0.98, 0.05),
    vec2(-0.05, 0.98), vec2(0.68, -0.38), vec2(0.38, 0.68));

fn soft_visibility(uv: vec2<f32>, texel: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, z: f32, scale: f32) -> f32 {
    var separation = 0.0;
    var blockers = 0.0;
    let dims = vec2<f32>(textureDimensions(shadow_atlas));
    for (var i = 0u; i < 8u; i++) {
        let offset = BLOCKER_DISK[i / 2u] * select(-1.0, 1.0, (i & 1u) != 0u);
        let p = clamp(uv + offset * texel, lo, hi);
        let delta = z - textureLoad(shadow_atlas, vec2<i32>(p * dims), 0);
        if delta > 0.0 {
            separation += delta;
            blockers += 1.0;
        }
    }
    // For an orthographic sun, penumbra is proportional to the mean gap.
    let radius = clamp(scale * separation / max(blockers, 1.0), 0.35, 2.5);
    // Retain a small comparison footprint at contact to suppress aliasing.
    var lit = 0.0;
    for (var i = 0u; i < 6u; i++) {
        let offset = FILTER_DISK[i] * texel * radius;
        lit += textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv + offset, lo, hi), z);
        lit += textureSampleCompareLevel(shadow_atlas, shadow_sampler, clamp(uv - offset, lo, hi), z);
        if i == 1u && radius <= 0.75 { return lit * 0.25; }
    }
    return lit / 12.0;
}
