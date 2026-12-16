use amper_client::{
    glam::Vec3,
    render::{
        Lighting, MaterialModule, MaterialPass, MaterialPhase, ModelId, RenderSetup, primitives,
    },
};
use std::borrow::Cow;

/// The floor, a unit square: its own shader draws the grid.
pub const ARENA: ModelId = ModelId(u32::MAX);
pub const CAPSULE: ModelId = ModelId(u32::MAX - 1);
/// A unit square in the instance colour.
pub const MARKER: ModelId = ModelId(u32::MAX - 2);

/// The colour an actor flashes towards when it acts.
const FLASH: [f32; 3] = [1.0, 0.93, 0.65];

pub fn register(render: &mut RenderSetup) {
    render.register_model(ARENA, primitives::plane());
    render.register_model(MARKER, primitives::plane());
    render.register_model(CAPSULE, primitives::capsule(0.34, 0.28, 24, 6));
    let mut arena = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("arena"));
    arena.cull = None;
    render.set_material_module(
        ARENA,
        MaterialModule {
            label: "arena".into(),
            source: Cow::Borrowed(include_str!("practice.wgsl")),
            passes: vec![arena],
            textures: Vec::new(),
        },
    );
    render.set_material_module(CAPSULE, primitives::lit_material(FLASH));
    render.set_material_module(MARKER, primitives::unlit_material(FLASH));
    render.set_lighting(&Lighting {
        sun_direction: -Vec3::new(-0.5, 1.0, 0.35),
        sun_color: [1.0; 3],
        sun_intensity: 0.64,
        ambient: [0.36; 3],
    });
    render.preset = amper_client::render::Preset::Medium;
    render.set_clear_color([0.019, 0.029, 0.046, 1.0]);
}
