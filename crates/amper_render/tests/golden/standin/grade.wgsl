fn game_grade(color: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    return mix(color, color.bgr, smoothstep(0.0, 1.0, uv.x));
}
