use super::*;
use amper_render::{FogSettings, Reflections, gi};

pub fn setup(cx: &mut InitCx<'_>) -> Result<(), Error> {
    let r = &mut *cx.render;
    r.post.ssao = Some(amper_render::SsaoSettings {
        intensity: 0.5,
        samples: 20,
        ..Default::default()
    });
    r.post.bloom = Some(Default::default());
    r.reflections = Some(Reflections {
        screen_space: true,
        strength: 0.23,
        ..Default::default()
    });
    r.fog = Some(FogSettings {
        density: 0.0015,
        ambient: Vec3::new(0.09, 0.064, 0.05),
        ..Default::default()
    });
    let limestone = [0.28, 0.31, 0.36];
    r.register_model(
        ModelId(200),
        paint(primitives::cuboid(), limestone, 0.7, 0.),
    );
    r.register_model(
        ModelId(201),
        paint(primitives::cuboid(), [0.028, 0.053, 0.084], 0.17, 0.),
    );
    r.register_model(
        ModelId(202),
        finish(mesh(include_bytes!("arch.mesh")), "gold")?,
    );
    r.register_model(
        ModelId(203),
        paint(
            primitives::lathe(
                36,
                &[
                    (0., 0.59),
                    (0.18, 0.59),
                    (0.26, 0.48),
                    (0.39, 0.48),
                    (0.52, 0.34),
                    (3.54, 0.28),
                    (3.72, 0.47),
                    (3.84, 0.47),
                    (3.89, 0.56),
                    (4., 0.56),
                ],
            ),
            limestone,
            0.46,
            0.,
        ),
    );
    r.register_model(
        ModelId(204),
        finish(mesh(include_bytes!("silk.mesh")), "linen")?,
    );
    r.register_model(
        ModelId(205),
        paint(primitives::cylinder(24), [1., 0.52, 0.17], 0.4, 5.),
    );
    r.register_model(ModelId(206), finish(primitives::cuboid(), "gold")?);
    r.register_model(
        ModelId(207),
        paint(primitives::cuboid(), [1., 0.82, 0.51], 0.3, 3.),
    );
    r.register_model(
        ModelId(208),
        finish(mesh(include_bytes!("orb.mesh")), "chrome")?,
    );
    for id in [205, 207] {
        r.set_emissive_material(ModelId(id));
    }
    Ok(())
}

fn probes(s: &mut Scene) {
    s.gi_volume = Some((
        gi::Volume {
            center: Vec3::new(0., 4., 0.),
            half_extent: Vec3::new(8., 5., 18.),
            spacing: 1.9,
            gain: 3.5,
            ..Default::default()
        },
        Default::default(),
    ));
    // Match the solid surfaces with a conservative set of bounce proxies.
    let mut solid = |center: [f32; 3], half: [f32; 3], albedo: [f32; 3]| {
        s.gi_solids.push(gi::Solid {
            center: center.into(),
            half_extent: half.into(),
            albedo: albedo.into(),
        });
    };
    let stone = [0.28, 0.31, 0.36];
    solid([0., -0.15, 0.], [7.5, 0.15, 18.], [0.028, 0.053, 0.084]);
    solid([0., 7.5, -15.], [2., 1.5, 0.34], stone);
    for side in [-1., 1.] {
        solid([side * 7., 4.5, 0.], [0.19, 4.5, 18.], stone);
        solid([side * 5., 8.32, 0.], [2.5, 0.22, 18.], stone);
        solid([side * 4.65, 4.25, -15.], [2.75, 4.25, 0.34], stone);
        for i in 0..6 {
            solid(
                [side * 3.7, 2., 11. - 5. * i as f32],
                [0.29, 2., 0.29],
                stone,
            );
        }
    }
    // Thin, pleated fabric is a receiver. A solid box would block probes
    // across the open folds and leave rectangular patches on the cloth.
}

pub fn draw(s: &mut Scene, t: f32, gi: bool) -> (Vec3, Vec3, f32) {
    if gi {
        probes(s);
    }
    put(s, 201, [0., -0.3, 0.], [15., 0.3, 36.]);
    for sign in [-1., 1.] {
        put(s, 206, [sign * 1.62, 0.002, 0.], [0.045, 0.006, 34.]);
        put(s, 200, [sign * 7., 0., 0.], [0.38, 9., 36.]);
        put(s, 200, [sign * 5., 8.1, 0.], [5., 0.45, 36.]);
        put(s, 200, [sign * 4.65, 0., -15.], [5.5, 8.5, 0.68]);
        put(s, 206, [sign * 1.93, 0., -14.58], [0.12, 6., 0.2]);
    }
    put(s, 200, [0., 6., -15.], [4., 3., 0.68]);
    put(s, 207, [0., 0., -15.6], [4., 6.1, 0.1]);
    for x in [-1.27, 0., 1.27] {
        put(s, 201, [x, 0., -15.35], [0.06, 6., 0.09]);
    }
    for y in [0.12, 4.6, 5.72] {
        put(s, 201, [0., y, -15.35], [4., 0.085, 0.09]);
    }
    s.shadowed_spot_light(
        20,
        light([0., 3.2, -14.8], [1., 0.72, 0.45], 74., 16.),
        Vec3::new(0., -0.38, 1.).normalize(),
        0.91,
    );
    for i in 0..6 {
        let z = 11. - 5. * i as f32;
        put(s, 202, [0., 4., z], [3.45, 3.45, 2.]);
        put(s, 200, [0., 8., z], [14., 0.38, 0.68]);
        for sign in [-1., 1.] {
            let x = sign * 3.7;
            put(s, 203, [x, 0., z], [1.; 3]);
            for y in [0.43, 3.56] {
                put(s, 206, [x, y, z], [0.82, 0.07, 0.82]);
            }
            put(s, 204, [sign * 5.5, 4.22, z], [1.86, 6., 2.]);
            put(s, 206, [sign * 5.5, 7.2, z], [2.1, 0.095, 0.19]);
            for offset in [-0.78, 0.78] {
                put(s, 206, [sign * 5.5 + offset, 7.22, z], [0.04, 0.8, 0.04]);
            }
            let p = [sign * 2.75, 2.4, z];
            put(s, 205, p, [0.26, 1.12, 0.26]);
            put(s, 206, [p[0], 3.52, z], [0.035, 3.22, 0.035]);
            s.shadowed_point_light(
                i * 2 + u64::from(sign > 0.),
                light([p[0], 2.91, z], [1., 0.46, 0.16], 11., 6.),
            );
        }
    }
    for sign in [-1., 1.] {
        put(s, 200, [2.38 * sign, 0., -6.5], [1.2, 0.92, 1.2]);
        put(s, 208, [2.38 * sign, 1.58, -6.5], [0.66; 3]);
    }
    (
        Vec3::new(
            1.15 * (0.39 * t).sin(),
            1.48,
            9. - 6.5 * (1. - (0.23 * t).cos()),
        ),
        Vec3::new(0., 3., -12.),
        1.01,
    )
}
