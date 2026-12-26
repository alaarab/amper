#![cfg(not(target_arch = "wasm32"))]

mod support;

use amper_assets::{
    AlphaMode, AnimSidecar, Assets, Bounds, Clip, ClipMarkers, Indices, Material, Mesh, MeshLod,
    Mip, Model, ModelId, Primitive, RustBlockEncoder, Texture, TextureFormat, TextureRef,
    TextureSupport, TextureUsage, Vertex, Wrap, read_zpak, write_zpak,
};
use amper_client_core::{
    DataPath,
    glam::{Mat4, Vec3},
};

fn textured_model() -> Model {
    let vertices = [
        ([-0.5, 0.0, 0.0], [0, 0]),
        ([0.5, 0.0, 0.0], [65535, 0]),
        ([0.5, 1.0, 0.0], [65535, 65535]),
        ([-0.5, 1.0, 0.0], [0, 65535]),
    ]
    .into_iter()
    .map(|(position, uv)| Vertex {
        position,
        normal: [0; 2],
        tangent: [32766, 0],
        uv,
        joints: [0; 4],
        weights: [0; 4],
    })
    .collect();
    Model {
        meshes: vec![Mesh {
            name: "quad".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: Some(0),
                bounds: Bounds {
                    min: Vec3::new(-0.5, 0.0, 0.0),
                    max: Vec3::new(0.5, 1.0, 0.0),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        clips: vec![Clip {
            name: "idle".into(),
            fps: 30,
            duration: 1.0,
            sample_count: 31,
            tracks: vec![],
        }],
        sidecar: AnimSidecar {
            fps: 30,
            clips: [(
                "idle".into(),
                ClipMarkers {
                    frames: 30,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
        materials: vec![Material {
            shading: Default::default(),
            name: "paint".into(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            emissive_strength: 0.0,
            alpha: AlphaMode::Opaque,
            double_sided: true,
            base_color_texture: Some(TextureRef {
                texture: 0,
                uv_set: 0,
                wrap: [Wrap::Repeat; 2],
                min_filter: None,
                mag_filter: None,
            }),
            metallic_roughness_texture: None,
            normal_texture: None,
            lobes: Default::default(),
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
        }],
        textures: vec![Texture {
            name: "paint".into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width: 8,
                height: 8,
                bytes: vec![7; 8 * 8 * 4],
            }],
        }],
        ..Model::default()
    }
}

#[test]
fn a_format_the_device_lacks_arrives_as_the_renderer_would_convert_it() {
    let pixels = |edge: u32| -> Vec<u8> {
        (0..edge * edge * 4)
            .map(|i| if i % 4 == 3 { 255 } else { (i * 7 % 251) as u8 })
            .collect()
    };
    let mut model = textured_model();
    let map = |name: &str, usage, format, edge, bytes| Texture {
        name: name.into(),
        usage,
        format,
        mips: vec![Mip {
            width: edge,
            height: edge,
            bytes,
        }],
    };
    model.textures = vec![
        map(
            "paint",
            TextureUsage::Color,
            TextureFormat::Rgba8Srgb,
            64,
            pixels(64),
        ),
        map(
            "bumps",
            TextureUsage::Normal,
            TextureFormat::Rgba8,
            64,
            pixels(64),
        ),
        // Block textures keep the levels they have. A single one is halved.
        map(
            "mask",
            TextureUsage::Data,
            TextureFormat::Bc1,
            8,
            [0, 0xf8, 0x1f, 0, 0x1b, 0x2d, 0xe4, 0x72].repeat(4),
        ),
    ];
    let packed = write_zpak(&model, 64, &RustBlockEncoder).unwrap();
    let mut expected = read_zpak(&packed).unwrap();
    assert!(
        expected.textures[..2]
            .iter()
            .all(|texture| texture.format.is_block_compressed() && texture.mips.len() == 7)
    );
    for texture in &mut expected.textures {
        *texture = texture.to_rgba8_half().unwrap();
    }

    let mut assets = Assets::default();
    assets.set_texture_support(TextureSupport {
        bc: false,
        astc: false,
        max_edge: 8192,
    });
    let source = DataPath::from_bytes("quad.zpak", packed, 0);
    let id = assets.request_path(source, None, false).unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let loaded = assets.model(id).unwrap();
    assert_eq!(
        loaded
            .textures
            .iter()
            .map(|texture| texture.mips[0].width)
            .collect::<Vec<_>>(),
        [32, 32, 4]
    );
    assert!(*loaded == expected, "another picture");

    // So does a model whose pixels were released.
    let revision = assets.revision(id).unwrap();
    assets.release_uploaded(id, revision);
    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |assets| {
        assets.revision(id) != Some(revision)
    });
    assert!(*assets.model(id).unwrap() == expected, "after a reload");
}

#[test]
fn a_released_texture_leaves_the_others_and_a_reload_restores_it() {
    let mut model = textured_model();
    let mut second = model.textures[0].clone();
    second.name = "bumps".into();
    model.textures.push(second);
    let packed = write_zpak(&model, 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::from_bytes("quad.zpak", packed, 0), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let revision = assets.revision(id).unwrap();
    let loaded = assets.model(id).unwrap().textures.clone();

    // Another revision, texture or model releases nothing.
    assets.release_texture(id, revision + 1, 0);
    assets.release_texture(id, revision, 2);
    assets.release_texture(ModelId(u32::MAX), revision, 0);
    assert!(!assets.pixels_released(id));

    assets.release_texture(id, revision, 0);
    assert!(assets.pixels_released(id));
    let released = &assets.model(id).unwrap().textures;
    assert_eq!(released[0].mips.len(), loaded[0].mips.len());
    for (mip, old) in released[0].mips.iter().zip(&loaded[0].mips) {
        assert!(mip.bytes.is_empty());
        assert_eq!((mip.width, mip.height), (old.width, old.height));
    }
    assert!(released[1] == loaded[1], "the other texture stays");

    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |assets| {
        assets.revision(id) != Some(revision)
    });
    assert!(assets.model(id).unwrap().textures == loaded);
    assert!(!assets.pixels_released(id));
}

#[test]
fn released_pixels_empty_the_copy_and_a_reload_restores_them() {
    let packed = write_zpak(&textured_model(), 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::from_bytes("quad.zpak", packed, 0), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let revision = assets.revision(id).unwrap();
    let bytes = assets.cpu_texture_bytes();
    assert!(bytes > 0, "the loaded model holds no texture bytes");
    let loaded = assets.model(id).unwrap();
    let dims: Vec<(u32, u32)> = loaded.textures[0]
        .mips
        .iter()
        .map(|mip| (mip.width, mip.height))
        .collect();
    let meta = (
        loaded.textures[0].name.clone(),
        loaded.textures[0].usage,
        loaded.textures[0].format,
    );
    assert!(!dims.is_empty());

    assets.release_pixels(id);
    assert!(assets.pixels_released(id));
    assert_eq!(assets.cpu_texture_bytes(), 0);
    let released = assets.model(id).unwrap();
    assert_eq!(released.meshes.len(), 1);
    assert!(released.clip("idle").is_some());
    let texture = &released.textures[0];
    assert_eq!((texture.name.clone(), texture.usage, texture.format), meta);
    assert_eq!(
        texture
            .mips
            .iter()
            .map(|mip| (mip.width, mip.height))
            .collect::<Vec<_>>(),
        dims,
        "released mips keep their dimensions"
    );
    assert!(
        texture.mips.iter().all(|mip| mip.bytes.is_empty()),
        "released mips keep no bytes"
    );

    // Unknown ids release nothing and never panic.
    assets.release_pixels(ModelId(u32::MAX));
    assert!(!assets.pixels_released(ModelId(u32::MAX)));

    assets.reload(id).unwrap();
    wait_for(&mut assets, id, |assets| {
        assets
            .revision(id)
            .is_some_and(|current| current > revision)
    });
    assert!(!assets.pixels_released(id));
    assert_eq!(assets.cpu_texture_bytes(), bytes);
    let restored = assets.model(id).unwrap();
    assert!(restored.clip("idle").is_some());
    assert!(
        restored.textures[0]
            .mips
            .iter()
            .any(|mip| !mip.bytes.is_empty()),
        "the reload restored the pixels"
    );
}

#[test]
fn failed_replacement_pixel_recovery_uses_the_published_source() {
    let packed = write_zpak(&textured_model(), 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::from_bytes("quad.zpak", packed, 0), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let revision = assets.revision(id).unwrap();
    let bytes = assets.cpu_texture_bytes();
    assets.release_pixels(id);
    assert!(assets.pixels_released(id));

    // The replacement source fails, so the old model stays published but without pixels.
    assets
        .replace_source(
            id,
            DataPath::from_bytes("broken.zpak", b"not a pack".to_vec(), 0),
            None,
            false,
        )
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.error(id).is_some());
    assert_eq!(assets.revision(id), Some(revision));
    assert!(assets.pixels_released(id));

    // Recovery reloads the source that produced the published model, not the failed one.
    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |assets| {
        assets
            .revision(id)
            .is_some_and(|current| current > revision)
            && !assets.pixels_released(id)
    });
    assert_eq!(assets.error(id), None);
    assert_eq!(assets.cpu_texture_bytes(), bytes);
    assert!(
        assets.model(id).unwrap().textures[0]
            .mips
            .iter()
            .any(|mip| !mip.bytes.is_empty()),
        "recovery restored the pixels"
    );
}

/// Two renderers draw one model. Each takes a texture a turn, and drops the pixels it has
/// uploaded, which the other may still need.
#[test]
fn renderers_that_take_pixels_from_each_other_both_finish() {
    let mut model = textured_model();
    model.textures = vec![model.textures[0].clone(); 3];
    let packed = write_zpak(&model, 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let source = DataPath::from_bytes("shared.zpak", packed, 0);
    let id = assets.request_path(source, None, false).unwrap();
    wait_for(&mut assets, id, |assets| assets.model_complete(id));

    // The revision each one uploads, and how many of its textures are done.
    let mut renderers = [(0, 0); 2];
    for _ in 0..40 {
        for renderer in &mut renderers {
            let revision = assets.revision(id).unwrap();
            if renderer.0 != revision {
                *renderer = (revision, 0);
            }
            let textures = &assets.model(id).unwrap().textures;
            if renderer.1 == textures.len() {
                continue;
            }
            if textures[renderer.1].mips[0].bytes.is_empty() {
                assets.reload_released(id).unwrap();
                continue;
            }
            assets.release_texture(id, revision, renderer.1 as u32);
            renderer.1 += 1;
            if renderer.1 == 3 {
                assets.release_uploaded(id, revision);
            }
        }
        wait_for(&mut assets, id, |assets| {
            assets.revision(id) == assets.requested_revision(id)
        });
        if renderers == [(assets.revision(id).unwrap(), 3); 2] {
            return;
        }
    }
    panic!("the renderers reload the model without an end: {renderers:?}");
}

/// A recovery that failed is no sign of a second renderer, so the model still gives its memory
/// back after the one that succeeds.
#[test]
fn a_failed_recovery_does_not_keep_the_pixels_for_good() {
    let packed = write_zpak(&textured_model(), 8, &RustBlockEncoder).unwrap();
    let path = std::env::temp_dir().join(format!("amper-recovery-{}.zpak", std::process::id()));
    std::fs::write(&path, &packed).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::new(&path), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model_complete(id));
    let first = assets.revision(id).unwrap();
    assets.release_uploaded(id, first);

    std::fs::remove_file(&path).unwrap();
    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |assets| assets.error(id).is_some());
    std::fs::write(&path, &packed).unwrap();
    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |assets| assets.revision(id) != Some(first));
    std::fs::remove_file(&path).unwrap();
    assert!(assets.cpu_texture_bytes() > 0);

    assets.release_uploaded(id, assets.revision(id).unwrap());
    assert_eq!(assets.cpu_texture_bytes(), 0);
}

#[test]
fn a_model_without_texture_bytes_is_not_marked_released() {
    let mut model = textured_model();
    model.textures.clear();
    model.materials[0].base_color_texture = None;
    let packed = write_zpak(&model, 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::from_bytes("plain.zpak", packed, 0), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let revision = assets.revision(id).unwrap();
    assert!(assets.model_complete(id));

    assets.release_pixels(id);
    assert!(
        !assets.pixels_released(id),
        "nothing was dropped, so the model stays uploadable"
    );
    assert_eq!(assets.revision(id), Some(revision));
    assert_eq!(assets.cpu_texture_bytes(), 0);
}

fn wait_for(assets: &mut Assets, id: ModelId, reached: impl Fn(&Assets) -> bool) {
    support::until(&format!("{id:?}"), || {
        assets.poll(|_| {});
        reached(assets)
    });
}

#[test]
fn packed_emission_keeps_factor_strength_and_mask() {
    let mut model = textured_model();
    let paint = &mut model.materials[0];
    paint.emissive = [0.125, 0.5, 0.0];
    paint.emissive_strength = 8.0;
    paint.emissive_texture = paint.base_color_texture.take();
    let packed = write_zpak(&model, 8, &RustBlockEncoder).unwrap();
    let mut assets = Assets::default();
    let id = assets
        .request_path(DataPath::from_bytes("panel.zpak", packed, 0), None, false)
        .unwrap();
    wait_for(&mut assets, id, |assets| assets.model(id).is_some());
    let loaded = assets.model(id).unwrap();
    let material = &loaded.materials[0];
    assert_eq!(material.emissive, model.materials[0].emissive);
    assert_eq!(material.emissive_strength, 8.0);
    let mask = &loaded.textures[material.emissive_texture.unwrap().texture as usize];
    assert_eq!(mask.usage, TextureUsage::Color);
    assert!(!mask.mips[0].bytes.is_empty());
}

#[test]
fn external_reload_releases_source_pixels_and_mesh_staging() {
    for relative in [
        "../../tests/art/bobbin/export/bobbin.glb",
        "../amper_client/examples/browser_check/fixture.zpak",
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        let source: std::sync::Arc<[u8]> = std::fs::read(&path).unwrap().into();
        let weak = std::sync::Arc::downgrade(&source);
        let len = source.len();
        let mut assets = Assets::default();
        let id = assets
            .request_path(DataPath::from_bytes(&path, source, 0), None, false)
            .unwrap();
        wait_for(&mut assets, id, |a| {
            a.model_complete(id) || a.error(id).is_some()
        });
        assert_eq!(assets.error(id), None);
        let revision = assets.revision(id).unwrap();
        let pixels = assets.cpu_texture_bytes();
        let before = assets.model(id).unwrap().heap_bytes();
        assert!(!assets.release_uploaded_to_path(id, revision + 1));
        assert_eq!(assets.retained_model_source_bytes(), len);
        assert_eq!(assets.model(id).unwrap().heap_bytes(), before);
        assert!(assets.release_uploaded_to_path(id, revision));
        let model = assets.model(id).unwrap();
        let saved = before - model.heap_bytes();
        println!("{relative}: {len} source, {pixels} pixel payload, {saved} total model capacity");
        assert!(saved > pixels);
        assert!(
            model
                .textures
                .iter()
                .flat_map(|t| &t.mips)
                .all(|m| m.bytes.capacity() == 0)
        );
        for prim in model.meshes.iter().flat_map(|mesh| &mesh.primitives) {
            assert_eq!(prim.vertices.capacity(), 0);
            assert!(prim.indices.is_empty());
            assert!(prim.uv1.is_none());
            assert_eq!(prim.colors.capacity(), 0);
        }
        assert_eq!(assets.retained_model_source_bytes(), 0);
        assert!(weak.upgrade().is_none());
        assets.reload_released(id).unwrap();
        wait_for(&mut assets, id, |a| {
            a.revision(id) != Some(revision) || a.error(id).is_some()
        });
        assert_eq!(assets.error(id), None);
        assert_eq!(assets.cpu_texture_bytes(), pixels);
        assert_eq!(assets.model(id).unwrap().heap_bytes(), before);
        assert_eq!(assets.retained_model_source_bytes(), 0);
    }
}

#[test]
fn upload_retains_embedded_only_reload_by_default() {
    let mut model = textured_model();
    model.lods.insert(
        (0, 0),
        vec![MeshLod {
            error: 0.025,
            indices: vec![0, 1, 2],
        }],
    );
    let packed = write_zpak(&model, 8, &RustBlockEncoder).unwrap();
    let size = packed.len();
    let mut assets = Assets::default();
    let id = assets
        .request_path(
            DataPath::from_bytes("embedded.zpak", packed, 0),
            None,
            false,
        )
        .unwrap();
    wait_for(&mut assets, id, |a| a.model_complete(id));
    let revision = assets.revision(id).unwrap();
    let before = assets.model(id).unwrap().heap_bytes();
    assert_eq!(assets.model(id).unwrap().lods, model.lods);
    assets.release_uploaded(id, revision);
    assert!(assets.model(id).unwrap().lods.is_empty());
    assert_eq!(assets.retained_model_source_bytes(), size);
    assets.reload_released(id).unwrap();
    wait_for(&mut assets, id, |a| a.revision(id) != Some(revision));
    assert_eq!(assets.model(id).unwrap().lods, model.lods);
    assert_eq!(assets.model(id).unwrap().heap_bytes(), before);
}
