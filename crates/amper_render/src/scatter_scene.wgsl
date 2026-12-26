// Phases the scene renderer reduced to one turn, see `phases` in multimesh.rs.
struct Environment {
    vp: mat4x4f,
    wind: vec4f,
    water: vec4f,
    waves: vec4f,
    gusts: vec4f,
}
fn wave_phase() -> vec4f { return env.waves; }
fn wind_phase() -> vec3f { return env.gusts.xyz; }
