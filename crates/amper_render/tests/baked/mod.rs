use amper_assets::{Model, bake::BakedGi};
use amper_render::{Lighting, Look, ModelId, Preset, RenderSetup, Scene, primitives};
use glam::{Affine3A, Vec3};
use std::sync::Arc;
const GROUND: ModelId = ModelId(0xff40);
const BALL: ModelId = ModelId(0xff41);

pub fn setup(
    preset: Preset,
    metal: u8,
) -> std::io::Result<(RenderSetup, Arc<BakedGi>, Arc<BakedGi>)> {
    setup_at_size(preset, metal, 8)
}

pub fn setup_at_size(
    preset: Preset,
    metal: u8,
    side: usize,
) -> std::io::Result<(RenderSetup, Arc<BakedGi>, Arc<BakedGi>)> {
    use amper_assets::bake::{Layout, Volume};

    let layout = Layout {
        volumes: vec![Volume {
            min: -Vec3::ONE,
            max: Vec3::ONE,
            spacing: 2.,
        }],
        side,
        tile: side / 2,
        charts: [("wall".into(), [0, 2])].into(),
    };
    // A black room at zero bounces. One bounce lights the wall green
    // and the +X side of the probe grid red.
    let bake = |gain: u8| {
        let probes = (0..8)
            .map(|i| {
                let mut sh = [Vec3::ZERO; 4];
                if i % 2 == 1 {
                    sh[0] = Vec3::X * f32::from(gain);
                }
                sh
            })
            .collect();
        // Separate the two triangle charts and poison unused tiles blue.
        let mut atlas = Vec::with_capacity(side * side * 4);
        for y in 0..side {
            for x in 0..side {
                let rgbm = if y >= side / 2 {
                    [0, 0, 255, 16]
                } else if x < side / 2 {
                    [0, 192 * gain, 0, 16]
                } else {
                    [0, 128 * gain, 0, 16]
                };
                atlas.extend(rgbm);
            }
        }
        Arc::new(BakedGi::new(layout.clone(), probes, atlas).unwrap())
    };
    let zero = bake(0);
    let lit = bake(1);

    let mut setup = RenderSetup::default();
    setup.preset = preset;
    setup.set_lighting(
        &Lighting {
            sun_intensity: 0.22,
            ambient: [0.12; 3],
            sun_color: [1.; 3],
            ..Lighting::default()
        }
        .sun_toward(Vec3::new(-1., 1., -0.6)),
    );
    let mut wall = panel(0.);
    let m = &mut wall.materials[0];
    m.shading = amper_assets::Shading::Pbr;
    m.base_color = [0.6, 0.6, 0.6, 1.];
    m.metallic = f32::from(metal);
    m.roughness = 0.55;
    let mut ball = primitives::sphere_radius(0.32, 32, 16);
    ball.materials = wall.materials.clone();
    ball.meshes[0].primitives[0].material = Some(0);
    layout.prepare_static("wall", &mut wall)?;
    setup.register_model(GROUND, wall);
    setup.register_model(BALL, ball);
    Ok((setup, zero, lit))
}
pub fn scene(x: i32) -> Scene {
    let mut scene = Scene::default();
    scene.lightmapped_mesh(
        GROUND,
        Affine3A::from_scale(Vec3::splat(2.)),
        &Look::default(),
    );
    scene.mesh(
        BALL,
        Affine3A::from_translation(Vec3::X * (x as f32 / 32.)),
        &Look::default(),
    );
    scene
}
pub fn panel(strength: f32) -> Model {
    let mut model = primitives::plane();
    let part = &mut model.meshes[0].primitives[0];
    part.material = Some(0);
    for v in &mut part.vertices {
        v.uv = [v.position[0], v.position[2]].map(|x| ((x + 0.5) * 65535.0) as u16);
    }
    model.materials.push(amper_assets::Material {
        lobes: Default::default(),
        shading: Default::default(),
        name: "panel".into(),
        base_color: [0., 0., 0., 1.],
        metallic: 0.,
        roughness: 1.,
        emissive: [0.125, 0.25, 0.],
        emissive_strength: strength,
        alpha: amper_assets::AlphaMode::Opaque,
        double_sided: false,
        base_color_texture: None,
        metallic_roughness_texture: None,
        normal_texture: None,
        normal_scale: 1.,
        occlusion_texture: None,
        occlusion_strength: 1.,
        emissive_texture: None,
    });
    model
}
