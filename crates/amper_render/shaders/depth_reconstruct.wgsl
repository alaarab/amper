fn world_at(uv: vec2<f32>, z: f32) -> vec3<f32> {
    let world = effects.inverse_view_projection * vec4(uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), z, 1.0);
    return world.xyz / world.w;
}

fn depth_pixel(uv: vec2<f32>, dims: vec2<i32>) -> vec2<i32> {
    return clamp(vec2<i32>(uv * vec2<f32>(dims)), vec2(0), dims - 1);
}

fn pixel_world(pixel: vec2<i32>, dims: vec2<i32>, z: f32) -> vec3<f32> {
    return world_at((vec2<f32>(pixel) + 0.5) / vec2<f32>(dims), z);
}

fn depth_tangent(pixel: vec2<i32>, step: vec2<i32>, dims: vec2<i32>, z: f32, center: vec3<f32>) -> vec3<f32> {
    let back = max(pixel - step, vec2(0));
    let ahead = min(pixel + step, dims - 1);
    let back_z = depth_at(back);
    let ahead_z = depth_at(ahead);
    var back_error = abs(back_z - z);
    var ahead_error = abs(ahead_z - z);
    if effects.ao_flags.x == 3u {
        // Extrapolate each side by one texel. Raw device depth is affine on a projected plane.
        let back2 = max(back - step, vec2(0));
        let ahead2 = min(ahead + step, dims - 1);
        if any(back2 != back) {
            back_error = abs(2.0 * back_z - depth_at(back2) - z);
        }
        if any(ahead2 != ahead) {
            ahead_error = abs(2.0 * ahead_z - depth_at(ahead2) - z);
        }
    }
    if any(back != pixel) && (all(ahead == pixel) || back_error < ahead_error) {
        return center - pixel_world(back, dims, back_z);
    }
    return pixel_world(ahead, dims, ahead_z) - center;
}
