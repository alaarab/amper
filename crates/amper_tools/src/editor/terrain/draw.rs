use super::*;
impl Shared {
    // Keep every visible cell at authoring resolution, including one-cell holes.
    pub(in crate::editor) fn region(&self, cx: &PresentCx<'_>, target: Vec3) {
        use amper_client::render::Preset;
        let mut state = self.0.borrow_mut();
        if !state.visible {
            return;
        }
        let target = state.transform.inverse().transform_point3(target);
        let Some(panel) = &mut state.panel else {
            return;
        };
        let cells = match cx.render.preset().unwrap_or_default() {
            Preset::High => 96,
            Preset::Medium => 64,
            _ => 32,
        };
        let dims = panel.field.dimensions();
        panel.region = std::array::from_fn(|i| {
            let center = ([target.x, target.z][i] / panel.field.spacing()) as usize;
            let start = center
                .saturating_sub(cells / 2)
                .min((dims[i] - 1).saturating_sub(cells));
            start..(start + cells).min(dims[i] - 1)
        });
    }
    pub(in crate::editor) fn draw(&self, cx: &mut PresentCx<'_>, vp: glam::Mat4, voxelize: bool) {
        let state = self.0.borrow();
        if !state.visible {
            return;
        }
        let Some(panel) = &state.panel else {
            return;
        };
        let t = &panel.field;
        let [w, d] = t.dimensions();
        let s = t.spacing();
        let point = |x, z| Vec3::new(x as f32 * s, t.sample(x, z), z as f32 * s);
        let clip = vp * glam::Mat4::from(state.transform);
        let mask = |p: glam::Vec4| {
            let q = clip * p;
            [
                q.x < -q.w,
                q.x > q.w,
                q.y < -q.w,
                q.y > q.w,
                q.z < 0.,
                q.z > q.w,
            ]
            .into_iter()
            .fold(0u8, |a, b| (a << 1) | u8::from(b))
        };
        for z in panel.region[1].clone() {
            for x in panel.region[0].clone() {
                let (x1, z1) = (x + 1, z + 1);
                let a = point(x, z);
                let b = point(x1, z);
                let c = point(x, z1);
                let e = point(x1, z1);
                if t.hole(x, z) {
                    continue;
                }
                if voxelize {
                    let rgb = amper_render::terrain::Landscape::gi_albedo(t, x, z);
                    for tri in [[a, b, c], [e, c, b]] {
                        cx.scene
                            .gi_terrain
                            .push((tri.map(|p| state.transform.transform_point3(p)), rgb));
                    }
                }
                if [a, b, c, e]
                    .into_iter()
                    .fold(63, |m, p| m & mask(p.extend(1.)))
                    != 0
                {
                    continue;
                }

                // Keep the four strongest contributors in the two instance vectors.
                let mut weights = [0.; 4];
                let mut ids = [0.; 4];
                for i in 0..t.layers().len() {
                    let map = &t.splats()[i / 4].mips[0];
                    let index = 4
                        * ((z * map.height as usize / d) * map.width as usize
                            + x * map.width as usize / w)
                        + i % 4;
                    let weight = map.bytes[index] as f32;
                    if weight <= weights[3] {
                        continue;
                    }
                    let slot = weights.partition_point(|w| *w >= weight);
                    weights[slot..].rotate_right(1);
                    ids[slot..].rotate_right(1);
                    weights[slot] = weight;
                    ids[slot] = i as f32;
                }
                if weights[0] == 0. {
                    weights[0] = 1.;
                }
                for (o, u, v) in [(a, b, c), (e, c, b)] {
                    let xf = glam::Affine3A::from_mat3_translation(
                        glam::Mat3::from_cols(u - o, Vec3::Y, v - o),
                        o,
                    );
                    cx.scene.mesh_with_payload(
                        ModelId(3),
                        amper_client::render::Lod::Lod0,
                        state.transform * xf,
                        &Look::default(),
                        [weights, ids],
                    );
                }
            }
        }
    }
}

// Upload immutable layer colours once. Only weights and geometry change during a stroke.
impl Shared {
    pub(in crate::editor) fn register_material(&self, cx: &mut InitCx<'_>) {
        use amper_assets::{Mip, Texture, TextureFormat, TextureUsage};
        use amper_client::render::{MaterialModule, MaterialPass, MaterialPhase};
        let state = self.0.borrow();
        let source = std::fs::read_to_string(&state.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Manifest>(&s).ok());
        let mut atlas = Texture {
            name: "editor/terrain".into(),
            format: TextureFormat::Rgba8Srgb,
            usage: TextureUsage::Color,
            mips: vec![Mip {
                width: 1024,
                height: 512,
                bytes: vec![0; 1024 * 512 * 4],
            }],
        };
        let mut periods = vec![];
        let mut insert = |m: &Mip, period: f32| {
            let i = periods.len();
            periods.push(period);
            for y in 0..128usize {
                for x in 0..128usize {
                    let dst = ((i / 8 * 128 + y) * 1024 + i % 8 * 128 + x) * 4;
                    let src = ((y * m.height as usize / 128) * m.width as usize
                        + x * m.width as usize / 128)
                        * 4;
                    atlas.mips[0].bytes[dst..dst + 4].copy_from_slice(&m.bytes[src..src + 4]);
                }
            }
        };
        if let Some(m) = source.filter(|m| !m.layers.is_empty() && m.layers.len() <= 32) {
            for (i, name) in m.layers.iter().enumerate() {
                let tile = std::fs::read(state.path.parent().unwrap().join(name))
                    .ok()
                    .and_then(|bytes| {
                        Texture::from_png(name.clone(), TextureUsage::Color, &bytes).ok()
                    });
                let period = m
                    .periods
                    .get(i)
                    .copied()
                    .unwrap_or(m.tile_metres)
                    .max(0.0001);
                if let Some(tile) = tile {
                    insert(&tile.mips[0], period);
                } else {
                    insert(
                        &Mip {
                            width: 1,
                            height: 1,
                            bytes: vec![180; 4],
                        },
                        period,
                    );
                }
            }
        } else {
            for (_, bytes) in starter_tiles() {
                insert(
                    &Mip {
                        width: 32,
                        height: 32,
                        bytes,
                    },
                    3.,
                );
            }
        }
        atlas.generate_mips();
        let source = include_str!("preview.wgsl").replace(
            "PERIODS",
            &periods
                .iter()
                .map(|p| format!("{p:?}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        let mut pass = MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("terrain_preview"),
        );
        pass.cull = None;
        cx.render.set_material_module_with_textures(
            ModelId(3),
            MaterialModule {
                label: "terrain brush preview".into(),
                source: source.into(),
                passes: vec![pass],
                textures: vec![],
            },
            vec![std::sync::Arc::new(atlas)],
        );
    }
}
