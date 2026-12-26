// Phases from the seconds in `Environment`, for batches drawn outside the scene renderer.
struct Environment {
    vp: mat4x4f,
    wind: vec4f,
    water: vec4f,
}
// The three swells and the foam edge.
fn wave_phase() -> vec4f {
    return vec4f(sqrt(9.81*vec3f(1.4,3.1,6.2)),1.)*env.water.x;
}
// Gust, sway and flutter.
fn wind_phase() -> vec3f {
    return vec3f(0.7,1.,9.)*(env.water.x*env.wind.z);
}
