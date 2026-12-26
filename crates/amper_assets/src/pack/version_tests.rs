//! Pins the serialized layout to `PACK_VERSION`. Every other pack test writes and reads with the same build, so
//! without these a layout change would pass them all and misread packs already shipped.

use std::collections::BTreeMap;

use amper_client_core::glam::{Mat4, Quat, Vec3};

use super::{PACK_VERSION, ZpakStream, binary, identifier, read_zpak, write_zpak};
use crate::{
    AlphaMode, AnimSidecar, Bone, BoneTrack, Bounds, Clip, ClipMarkers, Filter, Indices, Joint,
    Marker, Material, Mesh, Mip, Model, PackStep, Primitive, RustBlockEncoder, Skin, Socket,
    Texture, TextureFormat, TextureRef, TextureUsage, Track, Trs, Vertex, Wrap,
};

/// The version and the fingerprint of the layout it names. When `layout_changes_need_a_version_bump` fails, the
/// layout changed: bump `PACK_VERSION`, set both numbers here, and regenerate the checked-in pack with
/// `AMPER_WRITE_GOLDEN_PACK=1 cargo test -p amper_assets version_tests`.
const PINNED: (u8, u64) = (3, 0x92dc_50dd_1988_d0fd);
/// Fingerprint of the mip bytes the checked-in pack decodes to.
const GOLDEN_PIXELS: u64 = 0xc8b3_66cd_efba_a3db;

fn golden_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/v{}.zpak", PINNED.0))
}

/// FNV-1a, written out so the pinned numbers depend on no hasher's implementation.
fn fingerprint(parts: &[&[u8]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in parts.iter().flat_map(|part| part.iter()) {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A model that uses every serialized field, each with a value no other field has, so swapping two fields of one
/// size changes the bytes.
fn fixture() -> Model {
    let reference = |uv_set, wrap, min_filter, mag_filter| {
        Some(TextureRef {
            texture: 0,
            uv_set,
            wrap,
            min_filter,
            mag_filter,
        })
    };
    let vertex = |x: f32, joint: u8, weight: u8| Vertex {
        position: [x, x + 0.25, x + 0.5],
        normal: [101, -202],
        tangent: [303, -404],
        uv: [505, 606],
        joints: [joint, 1 - joint, 0, 0],
        weights: [weight, 255 - weight, 0, 0],
    };
    let vertices = vec![vertex(1.0, 0, 255), vertex(2.0, 1, 128), vertex(3.0, 0, 7)];
    let bounds = Bounds {
        min: Vec3::new(1.0, 1.25, 1.5),
        max: Vec3::new(3.0, 3.25, 3.5),
    };
    Model {
        meshes: vec![Mesh {
            name: "body".into(),
            lod: 1,
            transform: Mat4::from_translation(Vec3::new(4.0, 5.0, 6.0)),
            skinned: true,
            primitives: vec![
                Primitive {
                    material: Some(0),
                    bounds,
                    vertices: vertices.clone(),
                    indices: Indices::U16(vec![0, 1, 2, 2, 1, 0]),
                    uv_scale: [0.5, 0.25],
                    uv_offset: [0.125, 0.0625],
                    uv1: Some(vec![[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]]),
                    colors: vec![vec![[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]]],
                },
                Primitive {
                    material: None,
                    bounds,
                    vertices,
                    indices: Indices::U32(vec![2, 1, 0]),
                    uv_scale: [1.0, 1.0],
                    uv_offset: [0.0, 0.0],
                    uv1: None,
                    colors: Vec::new(),
                },
            ],
        }],
        skin: Some(Skin {
            bones: vec![
                Bone {
                    name: "root".into(),
                    parent: None,
                    rest: Trs {
                        translation: Vec3::new(0.5, 1.5, 2.5),
                        rotation: Quat::from_xyzw(0.0, 0.6, 0.0, 0.8),
                        scale: Vec3::new(1.0, 2.0, 3.0),
                    },
                },
                Bone {
                    name: "hand".into(),
                    parent: Some(0),
                    rest: Trs {
                        translation: Vec3::new(7.0, 8.0, 9.0),
                        rotation: Quat::IDENTITY,
                        scale: Vec3::ONE,
                    },
                },
            ],
            joints: vec![
                Joint {
                    bone: 1,
                    inverse_bind: Mat4::from_translation(Vec3::new(-1.0, -2.0, -3.0)),
                },
                Joint {
                    bone: 0,
                    inverse_bind: Mat4::from_scale(Vec3::new(2.0, 4.0, 8.0)),
                },
            ],
            sockets: vec![Socket {
                name: "grip".into(),
                bone: 1,
            }],
        }),
        clips: vec![Clip {
            name: "idle".into(),
            fps: 24,
            duration: 0.0625,
            sample_count: 2,
            tracks: vec![
                BoneTrack {
                    bone: 0,
                    rotation: Some(Track::Constant(Quat::from_xyzw(0.6, 0.0, 0.0, 0.8))),
                    translation: Some(Track::Samples(vec![
                        Vec3::new(0.1, 0.2, 0.3),
                        Vec3::new(0.4, 0.5, 0.6),
                    ])),
                },
                BoneTrack {
                    bone: 1,
                    rotation: Some(Track::Samples(vec![
                        Quat::IDENTITY,
                        Quat::from_xyzw(0.0, 0.0, 0.6, 0.8),
                    ])),
                    translation: None,
                },
            ],
        }],
        sidecar: AnimSidecar {
            version: 1,
            fps: 24,
            feet: Some(["foot.l".into(), "foot.r".into()]),
            toes: Some(["toe.l".into(), "toe.r".into()]),
            clips: BTreeMap::from([(
                "idle".to_owned(),
                ClipMarkers {
                    tracks: Vec::new(),
                    frames: 2,
                    looped: true,
                    root_travel: Some(Vec3::new(0.0, 0.0, 1.5)),
                    cycle_speed: Some(2.5),
                    contacts: BTreeMap::from([("left".to_owned(), vec![[0.0, 1.0]])]),
                    events: vec![Marker {
                        name: "step".into(),
                        frame: 1.5,
                    }],
                    strike: Some([0.5, 2.0]),
                    run_phase: Some(0.25),
                },
            )]),
        },
        materials: vec![Material {
            shading: Default::default(),
            name: "paint".into(),
            base_color: [0.1, 0.2, 0.3, 0.4],
            metallic: 0.5,
            roughness: 0.6,
            emissive: [0.7, 0.8, 0.9],
            emissive_strength: 1.5,
            alpha: AlphaMode::Mask(0.35),
            double_sided: true,
            base_color_texture: reference(0, [Wrap::Repeat, Wrap::Mirror], None, None),
            metallic_roughness_texture: reference(
                1,
                [Wrap::Clamp, Wrap::Repeat],
                Some(Filter::Nearest),
                Some(Filter::Linear),
            ),
            normal_texture: reference(
                0,
                [Wrap::Mirror, Wrap::Clamp],
                Some(Filter::LinearMipmapLinear),
                Some(Filter::Nearest),
            ),
            lobes: Default::default(),
            normal_scale: 0.75,
            occlusion_texture: reference(
                1,
                [Wrap::Repeat, Wrap::Repeat],
                Some(Filter::NearestMipmapLinear),
                None,
            ),
            occlusion_strength: 0.85,
            emissive_texture: reference(
                0,
                [Wrap::Clamp, Wrap::Clamp],
                Some(Filter::LinearMipmapNearest),
                Some(Filter::Linear),
            ),
        }],
        textures: vec![Texture {
            name: "paint".into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width: 4,
                height: 4,
                bytes: (0..64).map(|i| i * 3).collect(),
            }],
        }],
        warnings: vec!["a warning".into()],
        lods: BTreeMap::from([(
            (0, 0),
            vec![crate::MeshLod {
                error: 0.025,
                indices: vec![0, 1, 2],
            }],
        )]),
    }
}

fn golden() -> Vec<u8> {
    let path = golden_path();
    if std::env::var_os("AMPER_WRITE_GOLDEN_PACK").is_some() {
        std::fs::write(&path, write_zpak(&fixture(), 4, &RustBlockEncoder).unwrap()).unwrap();
    }
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn stream(bytes: &[u8]) -> Result<Model, String> {
    let mut pack = ZpakStream::default();
    pack.push(bytes).map_err(|error| error.to_string())?;
    loop {
        match pack.advance().map_err(|error| error.to_string())? {
            PackStep::Complete | PackStep::NeedBytes => {
                return pack.finish().map_err(|error| error.to_string());
            }
            _ => {}
        }
    }
}

#[test]
fn layout_changes_need_a_version_bump() {
    let payload = binary::write_model(&fixture()).unwrap();
    let layout = fingerprint(&[&identifier(), &payload]);
    assert_eq!(
        (PACK_VERSION, layout),
        PINNED,
        "the serialized pack layout is {layout:#018x}, which is not what version {} was pinned to. Packs already \
         built would be misread: bump PACK_VERSION and update PINNED and the checked-in pack (see PINNED)",
        PINNED.0
    );
}

#[test]
fn named_parts_survive_full_and_streamed_pack_loads() {
    let mut model = fixture();
    let mut coarse = model.meshes[0].clone();
    model.meshes[0].name = "armor_LOD0".into();
    coarse.name = "armor_LOD1".into();
    coarse.lod = 1;
    model.meshes.push(coarse);
    let mut other = model.meshes[0].clone();
    other.name = "body".into();
    model.meshes.push(other);
    let bytes = write_zpak(&model, 4, &RustBlockEncoder).unwrap();
    for loaded in [read_zpak(&bytes).unwrap(), stream(&bytes).unwrap()] {
        let armor = loaded.part_mask_prefix("armor").unwrap();
        assert_eq!(loaded.part_names().collect::<Vec<_>>(), ["armor", "body"]);
        assert!(armor.includes(Some(0)));
        assert!(!armor.includes(Some(1)));
        assert_eq!(
            loaded
                .meshes
                .iter()
                .map(|mesh| mesh.name.as_str())
                .collect::<Vec<_>>(),
            ["armor_LOD0", "armor_LOD1", "body"],
        );
    }
}

#[test]
fn model_paths_accept_both_pack_extensions() {
    let bytes = golden();
    let expected = read_zpak(&bytes).unwrap();
    for path in ["pilot.apak", "pilot.APAK", "pilot.zpak"] {
        let source = amper_client_core::DataPath::from_bytes(path, bytes.clone(), 0);
        assert_eq!(crate::read_model(&source, None).unwrap(), expected);
    }
}

#[test]
fn the_checked_in_pack_still_decodes_to_its_known_model() {
    let bytes = golden();
    let legacy = include_bytes!("../../tests/fixtures/v1.zpak");
    assert_eq!(&bytes[..8], b"APAK\x03\0\0\0");
    let expected = fixture();
    let mut old = expected.clone();
    old.lods.clear();
    old.meshes[0].primitives[0].indices = Indices::U16(vec![0, 1, 2]);
    for (source, expected) in [
        (bytes.as_slice(), &expected),
        (legacy.as_slice(), &old),
        (
            include_bytes!("../../tests/fixtures/v2.zpak").as_slice(),
            &old,
        ),
    ] {
        for model in [read_zpak(source).unwrap(), stream(source).unwrap()] {
            let pixels: Vec<&[u8]> = model
                .textures
                .iter()
                .flat_map(|texture| &texture.mips)
                .map(|mip| mip.bytes.as_slice())
                .collect();
            assert_eq!(
                fingerprint(&pixels),
                GOLDEN_PIXELS,
                "{:#018x}",
                fingerprint(&pixels)
            );
            let shapes: Vec<_> = model
                .textures
                .iter()
                .map(|texture| {
                    let sizes: Vec<_> = texture
                        .mips
                        .iter()
                        .map(|mip| (mip.width, mip.height))
                        .collect();
                    (
                        texture.name.as_str(),
                        texture.usage,
                        texture.format.is_srgb(),
                        sizes,
                    )
                })
                .collect();
            assert_eq!(
                shapes,
                [(
                    "paint",
                    TextureUsage::Color,
                    true,
                    vec![(4, 4), (2, 2), (1, 1)]
                )]
            );
            assert_eq!(
                Model {
                    textures: Vec::new(),
                    ..model
                },
                Model {
                    textures: Vec::new(),
                    ..expected.clone()
                }
            );
        }
    }
}

#[test]
fn a_changed_checksum_in_the_model_or_the_last_mip_fails_the_pack() {
    let bytes = golden();
    let model_end = super::payload_bounds(&bytes[..super::HEADER_SIZE])
        .unwrap()
        .0;
    for end in [model_end, bytes.len()] {
        let mut damaged = bytes.clone();
        damaged[end - 1] ^= 1;
        let errors = [
            read_zpak(&damaged).unwrap_err().to_string(),
            stream(&damaged).unwrap_err(),
        ];
        assert!(errors.iter().all(|e| e.contains("checksum")), "{errors:?}");
    }
}

#[test]
fn a_model_with_impossible_bounds_or_numbers_is_refused() {
    let read = |model: &Model, from: &[u8], to: &[u8]| {
        let mut payload = binary::write_model(model).unwrap();
        let at = payload.windows(from.len()).position(|part| part == from);
        payload[at.unwrap()..][..to.len()].copy_from_slice(to);
        binary::read_model(&payload)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    let mut model = fixture();
    model.materials[0].emissive_strength = 7.25;
    assert_eq!(read(&model, b":7.25", b":7.25"), Ok(()));
    // Too large for an `f32`. The JSON reader refuses it, so no infinity gets through.
    let error = read(&model, b":7.25", b":9e99").unwrap_err();
    assert!(error.contains("out of range"), "{error}");

    let mut model = fixture();
    model.meshes[0].primitives[0].uv_offset[0] = 7.25;
    let error = read(&model, b"[7.25", b"[9e99").unwrap_err();
    assert!(error.contains("out of range"), "{error}");

    let mut model = fixture();
    model.meshes[0].primitives[0].bounds.max.y = 0.0;
    let error = read(&model, b"body", b"body").unwrap_err();
    assert!(error.contains("bounds"), "{error}");
}

#[test]
fn a_pack_of_another_version_fails_naming_both_versions() {
    let mut bytes = golden();
    for other in [0, 1, PACK_VERSION + 1, 255] {
        bytes[4] = other;
        let expected = format!(
            "APAK version {other} is not supported: this build reads version {PACK_VERSION}"
        );
        let whole = read_zpak(&bytes).unwrap_err().to_string();
        assert!(whole.contains(&expected), "{whole}");
        let streamed = stream(&bytes).unwrap_err();
        assert!(streamed.contains(&expected), "{streamed}");
    }
    bytes[4] = PACK_VERSION;
    bytes[0] = b'Z';
    assert!(read_zpak(&bytes).is_err());
    assert!(stream(&bytes).is_err());
    bytes[0] = b'X';
    assert!(
        read_zpak(&bytes)
            .unwrap_err()
            .to_string()
            .contains("not an APAK file")
    );
}

#[test]
fn pbr_material_round_trip() {
    let mut model = fixture();
    model.materials[0].shading = crate::Shading::Pbr;
    let bytes = write_zpak(&model, 4, &RustBlockEncoder).unwrap();
    for loaded in [read_zpak(&bytes).unwrap(), stream(&bytes).unwrap()] {
        assert_eq!(loaded.materials, model.materials);
    }
}
