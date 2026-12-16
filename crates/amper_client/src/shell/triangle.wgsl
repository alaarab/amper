struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
}

@group(0) @binding(0) var<uniform> view_projection: mat4x4<f32>;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Vertex {
    let positions = array(vec2<f32>(-0.8, -0.7), vec2<f32>(0.8, -0.7), vec2<f32>(0.0, 0.8));
    let colors = array(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, 1.0));
    return Vertex(view_projection * vec4<f32>(positions[index], 0.0, 1.0), colors[index]);
}

@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    return vec4<f32>(input.color, 1.0);
}
