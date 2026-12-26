struct Screen {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

fn fullscreen_triangle(index: u32) -> Screen {
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return Screen(vec4(uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), 0.0, 1.0), uv);
}

@vertex fn fullscreen(@builtin(vertex_index) index: u32) -> Screen {
    return fullscreen_triangle(index);
}
