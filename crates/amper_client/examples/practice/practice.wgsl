@fragment fn arena(v: Fragment) -> @location(0) vec4<f32> {
    let cell = abs(fract(v.world.xz + 0.5) - 0.5);
    let grid = 1.0 - smoothstep(0.015, 0.055, min(cell.x, cell.y));
    let outer = max(abs(v.world.x), abs(v.world.z));
    let border = 1.0 - smoothstep(0.012, 0.07, abs(outer - 6.05));
    return vec4(vec3(0.035, 0.055, 0.075) + grid * 0.023 + border * vec3(0.12, 0.19, 0.23), 1.0);
}
