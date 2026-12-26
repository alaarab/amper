use amper_assets::{
    AnimSidecar, Mip, Model, PackStep, PartMask, RustBlockEncoder, Texture, TextureFormat,
    TexturePacking, TextureUsage, Track, ZpakStream, import, import_lod, read_zpak, write_zpak,
};
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
mod support;

#[test]
fn glb_keeps_palette_order_and_bakes_named_clips() {
    let glb = fixture(false, 2);
    let sidecar = AnimSidecar::from_json(
        br#"{"version":1,"fps":30,"clips":{"take":{"frames":2,"loop":true,"events":[{"name":"cue","frame":1.5}]}}}"#,
    )
    .unwrap();
    let model = import(&glb, Some(sidecar), |_| unreachable!()).unwrap();
    let skin = model.skin.as_ref().unwrap();
    assert_eq!(skin.joints[0].bone, 1);
    assert_eq!(skin.bones[skin.joints[0].bone as usize].name, "Root");
    assert_eq!(skin.bones[skin.sockets[0].bone as usize].parent, Some(1));
    assert_eq!(skin.sockets[0].name, "socket_tip");
    let mesh = model.lod(1).next().unwrap();
    assert_eq!(mesh.lod, 2);
    assert_eq!(mesh.primitives[0].vertices[0].weights, [128, 127, 0, 0]);
    assert_eq!(model.materials[0].emissive_strength, 3.5);
    let clip = model.clip("take").unwrap();
    assert_eq!(clip.sample_count, 3);
    let Some(Track::Samples(translation)) = &clip.tracks[0].translation else {
        panic!("expected resampled translation");
    };
    assert_eq!(translation[1].to_array(), [0.0, 1.0, 0.0]);
    assert_eq!(
        model.sidecar.clips["take"].root_travel.unwrap().to_array(),
        [2.0, 0.0, 0.0]
    );
    assert_eq!(model.sidecar.clips["take"].events[0].frame, 1.5);

    let error = import(&fixture(true, 2), None, |_| unreachable!()).unwrap_err();
    assert!(error.to_string().contains("four influences"));
    assert!(import(&fixture(false, 255), None, |_| unreachable!()).is_ok());
    let error = import(&fixture(false, 256), None, |_| unreachable!()).unwrap_err();
    assert!(error.to_string().contains("1–255 distinct joints"));
}

#[test]
fn part_mask_capacity_counts_unique_names_across_lods() {
    let mut model = import(&fixture(false, 2), None, |_| unreachable!()).unwrap();
    let template = model.meshes.pop().unwrap();
    model.meshes = (0..64)
        .map(|index| {
            let mut mesh = template.clone();
            mesh.name = format!("part_{index:02}_LOD2");
            mesh
        })
        .collect();
    let mut finer = template.clone();
    finer.lod = 0;
    finer.name = "part_63_LOD0".into();
    model.meshes.push(finer);
    assert_eq!(model.part_mask(|_| true).unwrap(), PartMask::ALL);
    assert!(
        model
            .part_mask_prefix("part_63")
            .unwrap()
            .includes(Some(63))
    );

    let mut extra = template;
    extra.name = "part_64_LOD2".into();
    model.meshes.push(extra);
    assert!(model.part_mask(|_| false).is_err());
}

#[test]
fn zpak_exposes_small_mips_before_the_download_finishes() {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 5, 3);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255, 0, 0].repeat(15))
            .unwrap();
    }
    let mut model = import(&fixture(false, 2), None, |_| unreachable!()).unwrap();
    model
        .textures
        .push(Texture::from_png("paint".into(), TextureUsage::Color, &png).unwrap());
    let bytes = write_zpak(&model, 1024, &RustBlockEncoder).unwrap();
    let mut stream = ZpakStream::default();
    stream.push(&bytes[..bytes.len() - 1]).unwrap();
    let mut received = Vec::new();
    loop {
        match stream.advance().unwrap() {
            PackStep::NeedBytes => break,
            PackStep::Decoding => {}
            PackStep::Model => assert_eq!(stream.model().unwrap().meshes, model.meshes),
            PackStep::Mip { level, mip, .. } => received.push((level, mip.width, mip.height)),
            step => panic!("unexpected step {step:?}"),
        }
    }
    assert_eq!(received, [(2, 1, 1), (1, 2, 1)]);
    assert!(read_zpak(&bytes[..bytes.len() - 1]).is_err());
    stream.push(&bytes[bytes.len() - 1..]).unwrap();
    assert!(matches!(
        stream.advance().unwrap(),
        PackStep::Mip { level: 0, .. }
    ));
    assert!(matches!(stream.advance().unwrap(), PackStep::Texture));
    let packed = stream.finish().unwrap();
    let texture = &packed.textures[0];
    assert_eq!(texture.format, TextureFormat::Bc7Srgb);
    assert_eq!(
        texture.to_rgba8_half().unwrap().mips[0].bytes,
        [255, 0, 0, 255].repeat(2)
    );

    model.textures.clear();
    assert_eq!(
        Model {
            textures: Vec::new(),
            ..packed
        },
        model
    );
}

#[test]
fn color_packing_keeps_gradients_and_golden_pixels() {
    // Odd dimensions exercise edge padding. The tiled color and alpha ramps
    // exercise both independent alpha and partitioned opaque color blocks.
    let [width, height] = [193, 165];
    let bytes = (0..width * height)
        .flat_map(|i| {
            let (x, y) = (i % width, i / width);
            let (u, v) = ((x % 4) as u8, (y % 4) as u8);
            if x < 96 {
                [25 + 31 * u, 42 + 37 * u, 18 + 29 * u, 71 * v]
            } else if v < 2 {
                [16 + 41 * u, 85 + 33 * u, 24 + 27 * u, 255]
            } else {
                [213 - 17 * u, 42 + 18 * u, 220 - 23 * u, 255]
            }
        })
        .collect();
    let mip = Mip {
        width,
        height,
        bytes,
    };
    let texture = Texture {
        name: "color".into(),
        usage: TextureUsage::Color,
        format: TextureFormat::Rgba8Srgb,
        mips: vec![mip],
    };
    let model = Model {
        textures: vec![texture],
        ..Model::default()
    };
    let packed = write_zpak(&model, width, &RustBlockEncoder).unwrap();
    assert_eq!(
        packed,
        write_zpak(&model, width, &RustBlockEncoder).unwrap()
    );
    let baked = read_zpak(&packed).unwrap();
    assert_eq!(baked.textures[0].format, TextureFormat::Bc7Srgb);
    let base = &model.textures[0].mips[0].bytes;
    let decoded = baked.textures[0].to_rgba8_full().unwrap();
    let max_error = base
        .iter()
        .zip(&decoded.mips[0].bytes)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(max_error.unwrap() <= 8, "RGBA max error {max_error:?}");

    let golden = write_zpak(&model, width, &TexturePacking::UncompressedColor).unwrap();
    let golden = read_zpak(&golden).unwrap();
    assert_eq!(&golden.textures[0].mips[0].bytes, base);
    let golden_baked = write_zpak(&baked, width, &TexturePacking::UncompressedColor).unwrap();
    assert_eq!(read_zpak(&golden_baked).unwrap().textures[0], decoded);
}

#[test]
fn bc7_cpu_fallback_uses_the_authored_half_resolution_mip() {
    let texture = Texture {
        name: "blocks".into(),
        usage: TextureUsage::Data,
        format: TextureFormat::Bc7,
        mips: vec![
            Mip {
                width: 8,
                height: 8,
                bytes: vec![0; 64],
            },
            Mip {
                width: 4,
                height: 4,
                bytes: vec![
                    128, 115, 240, 112, 68, 104, 131, 52, 227, 91, 100, 151, 52, 166, 177, 57,
                ],
            },
        ],
    };
    let fallback = texture.to_rgba8_half().unwrap();
    assert_eq!(fallback.format, TextureFormat::Rgba8);
    // Mode 7 with two subsets, decoded independently with Pillow's DDS reader.
    assert_eq!(
        fallback.mips[0].bytes,
        [
            86, 137, 115, 142, 169, 135, 83, 105, 86, 137, 115, 142, 8, 138, 146, 178, 247, 134,
            52, 69, 130, 178, 24, 178, 86, 137, 115, 142, 247, 134, 52, 69, 130, 178, 24, 178, 130,
            178, 24, 178, 24, 8, 251, 89, 169, 135, 83, 105, 86, 137, 115, 142, 59, 64, 177, 118,
            247, 134, 52, 69, 8, 138, 146, 178
        ]
    );
}

#[test]
fn export_report_converts_repeated_contacts_to_zero_based_markers() {
    let sidecar = AnimSidecar::from_export_report(
        br#"{
      "feet": ["ankle_a", "ankle_b"], "toes": ["tip_a", "tip_b"],
      "clips": {"start": {
        "frames": 12, "contact_l": [1, 11], "toe_off_l": 5,
        "locomotion_markers": {"run_phase": [12]}
      }}
    }"#,
    )
    .unwrap();
    assert_eq!(sidecar.toes.unwrap(), ["tip_a", "tip_b"]);
    let clip = &sidecar.clips["start"];
    assert_eq!(clip.contacts["ankle_a"], [[0.0, 4.0], [10.0, 11.0]]);
    let footsteps: Vec<_> = clip
        .events
        .iter()
        .filter(|event| event.name == "footstep_l")
        .map(|event| event.frame)
        .collect();
    assert_eq!(footsteps, [0.0, 10.0]);
    assert!(
        clip.events
            .iter()
            .any(|event| event.name == "run_phase" && event.frame == 11.0)
    );
}

fn fixture(extra_influences: bool, joint_count: u32) -> Vec<u8> {
    fixture_with(extra_influences, joint_count, |_| {})
}

fn fixture_with(
    extra_influences: bool,
    joint_count: u32,
    edit: impl FnOnce(&mut Value),
) -> Vec<u8> {
    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut accessors = Vec::new();
    let mut add = |bytes: &[u8], component: u32, num: u32, ty: &str| {
        let index = accessors.len();
        bin.resize(bin.len().next_multiple_of(4), 0);
        views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": bytes.len()}));
        accessors.push(
            json!({"bufferView": index, "componentType": component, "count": num, "type": ty}),
        );
        bin.extend_from_slice(bytes);
        index
    };
    let positions = add(
        bytemuck::cast_slice(&[0.0_f32, 0., 0., 1., 0., 0., 0., 1., 0.]),
        5126,
        3,
        "VEC3",
    );
    let uv = add(&[0; 24], 5126, 3, "VEC2");
    let joint_indices = add(&[0_u8, 1, 0, 0].repeat(3), 5121, 3, "VEC4");
    let weights = add(
        bytemuck::cast_slice(&[0.5_f32, 0.5, 0., 0.].repeat(3)),
        5126,
        3,
        "VEC4",
    );
    let times = add(
        bytemuck::cast_slice(&[0.0_f32, 2.0 / 30.0]),
        5126,
        2,
        "SCALAR",
    );
    let values = add(
        bytemuck::cast_slice(&[0.0_f32, 0.0, 0.0, 2.0, 2.0, 0.0]),
        5126,
        2,
        "VEC3",
    );
    accessors[positions]["min"] = json!([0, 0, 0]);
    accessors[positions]["max"] = json!([1, 1, 0]);
    accessors[times]["min"] = json!([0.0]);
    accessors[times]["max"] = json!([2.0_f32 / 30.0]);
    let mut attributes =
        json!({"POSITION":positions,"TEXCOORD_0":uv,"JOINTS_0":joint_indices,"WEIGHTS_0":weights});
    if extra_influences {
        attributes["JOINTS_1"] = json!(joint_indices);
        attributes["WEIGHTS_1"] = json!(weights);
    }
    let mut nodes = vec![
        json!({"name":"Rig","children":[1, 4]}),
        json!({"name":"Root","children":[2,3]}),
        json!({"name":"tip"}),
        json!({"name":"socket_tip"}),
        json!({"mesh":0,"skin":0}),
    ];
    let mut joints = vec![1, 2];
    for joint in 2..joint_count {
        let index = nodes.len() as u32;
        nodes.push(json!({"name":format!("joint_{joint}")}));
        nodes[1]["children"]
            .as_array_mut()
            .unwrap()
            .push(json!(index));
        joints.push(index);
    }
    let doc = json!({
        "asset":{"version":"2.0"}, "scene":0, "scenes":[{"nodes":[0]}],
        "buffers":[{"byteLength":bin.len()}], "bufferViews":views, "accessors":accessors,
        "nodes":nodes,
        "skins":[{"joints":joints}],
        "meshes":[{"name":"test_LOD2","primitives":[{"attributes":attributes,"material":0}]}],
        "extensionsUsed":["KHR_materials_emissive_strength"],
        "materials":[{"extensions":{"KHR_materials_emissive_strength":{"emissiveStrength":3.5}}}],
        "animations":[{"name":"Rig|take","channels":[{"sampler":0,"target":{"node":1,"path":"translation"}}],
                       "samplers":[{"input":times,"output":values}]}],
    });
    let mut doc = doc;
    edit(&mut doc);
    glb(doc, bin)
}

fn glb(doc: Value, mut bin: Vec<u8>) -> Vec<u8> {
    let mut doc = serde_json::to_vec(&doc).unwrap();
    doc.resize(doc.len().next_multiple_of(4), b' ');
    bin.resize(bin.len().next_multiple_of(4), 0);
    let len = 28 + doc.len() + bin.len();
    let mut glb = b"glTF".to_vec();
    for value in [2, len as u32, doc.len() as u32] {
        glb.extend(value.to_le_bytes());
    }
    glb.extend(b"JSON");
    glb.extend(doc);
    glb.extend((bin.len() as u32).to_le_bytes());
    glb.extend(b"BIN\0");
    glb.extend(bin);
    glb
}

#[test]
fn shared_accessors_keep_referenced_vertices_in_source_order() {
    use amper_assets::Indices;
    let positions = [
        [0_f32, 0., 0.],
        [10., 0., 0.],
        [1., 0., 0.],
        [11., 0., 0.],
        [0., 1., 0.],
        [10., 1., 0.],
    ];
    let uv = [
        [0_f32, 0.],
        [2., 0.],
        [1., 0.],
        [3., 0.],
        [0., 1.],
        [2., 1.],
    ];
    let mut bin = bytemuck::cast_slice(&positions).to_vec();
    bin.extend_from_slice(bytemuck::cast_slice(&uv));
    for i in 0..6_u8 {
        bin.extend([i, 0, 0, 255]);
        bin.extend([i % 2, 1 - i % 2, 0, 0]);
        bin.extend([255 - i, i, 0, 0]);
    }
    bin.extend([0, 2, 4, 0, 5, 1, 3, 0, 5, 1, 3, 0, 2, 4]);
    let attributes =
        json!({"POSITION":0,"TEXCOORD_0":1,"TEXCOORD_1":1,"COLOR_0":2,"JOINTS_0":3,"WEIGHTS_0":4});
    let doc = json!({
        "asset":{"version":"2.0"}, "nodes":[{"mesh":0,"skin":0},{},{}], "skins":[{"joints":[1,2]}],
        "buffers":[{"byteLength":bin.len()}],
        "bufferViews":[{"buffer":0,"byteLength":72},{"buffer":0,"byteOffset":72,"byteLength":48},
            {"buffer":0,"byteOffset":120,"byteLength":72,"byteStride":12},
            {"buffer":0,"byteOffset":192,"byteLength":14}],
        "accessors":[
            {"bufferView":0,"componentType":5126,"count":6,"type":"VEC3","min":[0,0,0],"max":[11,1,0]},
            {"bufferView":1,"componentType":5126,"count":6,"type":"VEC2"},
            {"bufferView":2,"componentType":5121,"count":6,"type":"VEC4","normalized":true},
            {"bufferView":2,"byteOffset":4,"componentType":5121,"count":6,"type":"VEC4"},
            {"bufferView":2,"byteOffset":8,"componentType":5121,"count":6,"type":"VEC4","normalized":true},
            {"bufferView":3,"componentType":5121,"count":3,"type":"SCALAR"},
            {"bufferView":3,"byteOffset":4,"componentType":5121,"count":3,"type":"SCALAR"},
            {"bufferView":3,"byteOffset":8,"componentType":5121,"count":6,"type":"SCALAR"}
        ],
        "meshes":[{"primitives":[{"attributes":attributes,"indices":5},{"attributes":attributes,"indices":6},
            {"attributes":attributes,"indices":7},{"attributes":attributes}]}]
    });
    let model = import(&glb(doc, bin), None, |_| unreachable!()).unwrap();
    let parts = &model.meshes[0].primitives;
    assert_eq!(parts[0].indices, Indices::U16(vec![0, 1, 2]));
    assert_eq!(parts[1].indices, Indices::U16(vec![2, 0, 1]));
    assert_eq!(parts[2].indices, Indices::U16(vec![5, 1, 3, 0, 2, 4]));
    assert_eq!(
        parts[2]
            .vertices
            .iter()
            .map(|v| v.position)
            .collect::<Vec<_>>(),
        positions
    );
    assert_eq!(parts[2].colors, parts[3].colors);
    assert_eq!(parts[2].uv1, parts[3].uv1);
    for (part, source) in parts.iter().zip([[0, 2, 4], [1, 3, 5]]) {
        assert_eq!(part.vertices.len(), 3);
        assert_eq!(part.bounds.min.to_array(), positions[source[0]]);
        assert_eq!(
            part.bounds.max.to_array(),
            [positions[source[1]][0], 1., 0.]
        );
        assert_eq!(part.uv_scale, [uv[source[1]][0], 1.]);
        assert_eq!(part.uv1.as_ref().unwrap(), &source.map(|i| uv[i]));
        for (j, i) in source.into_iter().enumerate() {
            let vertex = part.vertices[j];
            assert_eq!(vertex.position, positions[i]);
            assert_eq!(vertex.joints[0], (i % 2) as u8);
            assert_eq!(vertex.weights, [255 - i as u8, i as u8, 0, 0]);
            assert_eq!(part.colors[0][j], [i as u8, 0, 0, 255]);
        }
    }
}

#[test]
fn rejects_invalid_index_and_position_accessors_instead_of_panicking() {
    let bin = bytemuck::cast_slice(&[0.0_f32; 12]).to_vec();
    let mut doc = json!({
        "asset":{"version":"2.0"}, "scenes":[{"nodes":[0]}], "nodes":[{"mesh":0}],
        "buffers":[{"byteLength":48}],
        "bufferViews":[{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":12}],
        "accessors":[
            {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[0,0,0]},
            {"bufferView":1,"componentType":5126,"count":3,"type":"SCALAR"}
        ],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}]
    });
    assert!(import(&glb(doc.clone(), bin.clone()), None, |_| unreachable!()).is_err());
    doc["meshes"][0]["primitives"][0]["attributes"]["POSITION"] = json!(2);
    let mut short = glb(doc, bin);
    assert!(import(&short, None, |_| unreachable!()).is_err());
    short[8..12].copy_from_slice(&11_u32.to_le_bytes());
    let error = import(&short, None, |_| unreachable!()).unwrap_err();
    assert!(error.to_string().contains("header"), "{error}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_glb_png_mips_match_packing_for_each_usage() {
    use amper_assets::{Assets, BlockEncoder, read_model};
    use amper_client_core::{DataPath, Error};

    // Compare filtered pixels before block compression.
    struct Rgba;
    impl BlockEncoder for Rgba {
        fn format(&self, texture: &Texture) -> TextureFormat {
            texture.format
        }

        fn encode_level(&self, _: TextureFormat, mip: &Mip) -> Result<Vec<u8>, Error> {
            Ok(mip.bytes.clone())
        }
    }

    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 4, 4);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[255, 128, 128, 255, 128, 255, 128, 64].repeat(8))
        .unwrap();
    let doc = json!({
        "asset":{"version":"2.0"}, "buffers":[{"byteLength":png.len()}],
        "bufferViews":[{"buffer":0,"byteLength":png.len()}],
        "images":[{"bufferView":0,"mimeType":"image/png"}], "textures":[{"source":0}],
        "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},
            "metallicRoughnessTexture":{"index":0}}, "normalTexture":{"index":0}}]
    });
    let bytes = glb(doc, png);
    let imported = import(&bytes, None, |_| unreachable!()).unwrap();
    assert_eq!(imported.textures.len(), 3);
    assert!(imported.textures.iter().all(|t| t.mips.len() == 1));
    let path = DataPath::from_bytes("surface.glb", bytes, 0);
    let source = read_model(&path, None).unwrap();
    assert_eq!(source, imported);
    let packed = write_zpak(&imported, 4, &Rgba).unwrap();
    assert_eq!(write_zpak(&source, 4, &Rgba).unwrap(), packed);

    let mut assets = Assets::default();
    let id = assets.request_path(path, None, false).unwrap();
    support::until("the textured GLB", || {
        assets.poll(|event| {
            if let amper_assets::AssetEvent::Failed { error, .. } = event {
                panic!("{error}");
            }
        });
        assets.model(id).is_some()
    });
    let loaded = assets.model(id).unwrap();
    assert!(loaded.textures.iter().all(|t| t.mips.len() == 3));
    assert_eq!(loaded.textures, read_zpak(&packed).unwrap().textures);
}

#[test]
fn selected_lod_resolves_only_its_material_images() {
    let doc = json!({
        "asset": {"version":"2.0"},
        "scene": 0, "scenes": [{"nodes":[0,1]}],
        "nodes": [{"mesh":0},{"mesh":1}],
        "buffers": [{"byteLength":60}],
        "bufferViews": [{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":24}],
        "accessors": [{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}],
        "meshes": [
            {"name":"test_LOD1","primitives":[{"attributes":{"POSITION":0,"TEXCOORD_0":1},"material":0}]},
            {"name":"test_LOD0","primitives":[{"attributes":{"POSITION":0,"TEXCOORD_0":1},"material":1}]}
        ],
        "images": [{"uri":"unavailable.png"},{"uri":"paint.png"}],
        "textures": [{"source":0},{"source":1}],
        "materials": [
            {"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
            {"pbrMetallicRoughness":{"baseColorTexture":{"index":1}}}
        ],
    });
    let positions = [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let uv = [0.0_f32, 0.0, 1.0, 0.0, 0.0, 1.0];
    let mut bin = bytemuck::cast_slice(&positions).to_vec();
    bin.extend(bytemuck::cast_slice(&uv));
    let bytes = glb(doc, bin);
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[15, 79, 141, 255])
        .unwrap();
    let resolve = |uri: &str| {
        if uri == "paint.png" {
            Ok(png.clone())
        } else {
            Err("image is missing".into())
        }
    };
    assert!(import(&bytes, None, resolve).is_err());
    let selected = import_lod(&bytes, 0, resolve).unwrap();
    assert_eq!(selected.meshes.len(), 1);
    let material = selected.meshes[0].primitives[0].material.unwrap() as usize;
    let paint = selected.materials[material]
        .base_color_texture
        .unwrap()
        .texture as usize;
    assert_eq!(selected.textures.len(), 1);
    assert_eq!(selected.textures[paint].mips[0].bytes, [15, 79, 141, 255]);
}

#[test]
fn rejects_images_without_a_usable_source() {
    for image in [json!({"bufferView":0}), json!({})] {
        let doc = json!({
            "asset":{"version":"2.0"}, "buffers":[{"byteLength":4}],
            "bufferViews":[{"buffer":0,"byteLength":4}],"images":[image],
            "textures":[{"source":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}]
        });
        assert!(import(&glb(doc, vec![0; 4]), None, |_| unreachable!()).is_err());
    }
}

fn texture_pack(texture_count: usize) -> Vec<u8> {
    let mut model = import(&fixture(false, 2), None, |_| unreachable!()).unwrap();
    model.textures = (0..texture_count)
        .map(|index| Texture {
            name: format!("paint_{index}"),
            usage: TextureUsage::Data,
            format: TextureFormat::Rgba8,
            mips: vec![Mip {
                width: 4,
                height: 4,
                bytes: vec![0; 64],
            }],
        })
        .collect();
    write_zpak(&model, 4, &RustBlockEncoder).unwrap()
}

fn texture_start(pack: &[u8]) -> usize {
    20 + u32::from_le_bytes(pack[8..12].try_into().unwrap()) as usize
}

#[test]
fn streams_first_texture_mip_before_later_texture_headers() {
    let pack = texture_pack(2);
    let start = texture_start(&pack);
    let next_header =
        start + u32::from_le_bytes(pack[start - 4..start].try_into().unwrap()) as usize;
    let mut stream = ZpakStream::default();
    // Even the last byte of texture 0 and the length prefix of texture 1 are still in flight.
    stream.push(&pack[..next_header - 1]).unwrap();
    loop {
        match stream.advance().unwrap() {
            PackStep::Model | PackStep::Decoding => {}
            PackStep::Mip {
                texture: 0,
                level: 2,
                mip,
                ..
            } => {
                assert_eq!([mip.width, mip.height], [1, 1]);
                break;
            }
            step => panic!("expected the first texture's smallest mip, got {step:?}"),
        }
    }
    stream.push(&pack[next_header - 1..]).unwrap();
    assert_eq!(stream.finish().unwrap(), read_zpak(&pack).unwrap());
}

#[test]
fn a_large_mip_decodes_in_steps_with_one_reservation() {
    let model = Model {
        textures: vec![Texture {
            name: "paint".into(),
            usage: TextureUsage::Data,
            format: TextureFormat::Bc7,
            mips: vec![Mip {
                width: 1024,
                height: 1024,
                bytes: vec![7; 1 << 20],
            }],
        }],
        ..Model::default()
    };
    let pack = write_zpak(&model, 1024, &RustBlockEncoder).unwrap();
    let expected = amper_assets::Ktx2::new(&pack[texture_start(&pack)..])
        .unwrap()
        .read_mip(0)
        .unwrap();
    let mut stream = ZpakStream::with_source_len(pack.len());
    let mut input = pack.as_slice();
    let mut reserved = false;
    let mut steps = 0;
    for _ in 0..256 {
        if let Some(bytes) = stream.next_mip_bytes() {
            assert!(!reserved, "a second charge for the same level");
            assert_eq!(bytes, expected.bytes.len());
            reserved = true;
        }
        match stream.advance().unwrap() {
            PackStep::NeedBytes => {
                assert!(!reserved);
                let (head, tail) = input.split_at(stream.input_needed());
                stream.push(head).unwrap();
                input = tail;
            }
            PackStep::Decoding if reserved => {
                assert!(stream.source_capacity() > 0);
                steps += 1;
            }
            PackStep::Model | PackStep::Decoding => {}
            PackStep::Mip { level: 0, mip, .. } => {
                assert!(steps >= 16, "only {steps} steps for one MiB");
                assert_eq!(mip, &expected);
                assert_eq!(stream.source_capacity(), 0);
                assert_eq!(stream.finish().unwrap().textures, model.textures);
                return;
            }
            other => panic!("unexpected step {other:?}"),
        }
    }
    panic!("the texture level did not finish in 256 steps");
}

#[test]
fn streams_padded_ktx_input_in_small_units_and_transfers_mips() {
    let mut pack = texture_pack(1);
    let expected = read_zpak(&pack).unwrap();
    let start = texture_start(&pack);
    let padding = 140 * 1024;
    let texture_len = pack.len() - start;
    let first_mip = u64::from_le_bytes(pack[start + 128..start + 136].try_into().unwrap()) as usize;
    for level in 0..3 {
        let offset = start + 80 + level * 24;
        let previous = u64::from_le_bytes(pack[offset..offset + 8].try_into().unwrap());
        pack[offset..offset + 8].copy_from_slice(&(previous + padding as u64).to_le_bytes());
    }
    pack[start - 4..start].copy_from_slice(&((texture_len + padding) as u32).to_le_bytes());
    pack.splice(
        start + first_mip..start + first_mip,
        std::iter::repeat_n(0, padding),
    );

    let mut input = pack.as_slice();
    let mut stream = ZpakStream::default();
    let mut geometry = None;
    let mut levels = Vec::new();
    loop {
        match stream.advance().unwrap() {
            PackStep::NeedBytes => {
                let size = stream.input_needed();
                assert!((1..=64 * 1024).contains(&size));
                let (head, tail) = input.split_at(size);
                stream.push(head).unwrap();
                input = tail;
            }
            PackStep::Model => geometry = stream.take_geometry(),
            PackStep::Mip { level, .. } => {
                let mip = stream.take_mip().unwrap();
                assert_eq!(mip, expected.textures[0].mips[level as usize]);
                assert_eq!(stream.source_capacity(), 0);
                levels.push(level);
            }
            PackStep::Complete => break,
            _ => {}
        }
    }
    assert_eq!(levels, [2, 1, 0]);
    assert!(input.is_empty());
    let mut geometry = geometry.unwrap();
    geometry.textures = stream.finish().unwrap().textures;
    assert!(
        geometry.textures[0]
            .mips
            .iter()
            .all(|mip| mip.bytes.is_empty())
    );
    for (mip, expected) in geometry.textures[0]
        .mips
        .iter_mut()
        .zip(&expected.textures[0].mips)
    {
        mip.bytes.clone_from(&expected.bytes);
    }
    assert_eq!(geometry, expected);
}

#[test]
fn rejects_overflowing_ktx_dfd_dimensions_before_any_mip() {
    let mut pack = texture_pack(1);
    let start = texture_start(&pack);
    let dfd = u32::from_le_bytes(pack[start + 48..start + 52].try_into().unwrap()) as usize;
    pack[start + dfd + 16] = 0xff;
    let ktx = &pack[start..];
    assert!(Texture::from_bytes("paint".into(), TextureUsage::Data, ktx).is_err());
    assert!(read_zpak(&pack).is_err());
    let mut stream = ZpakStream::default();
    stream.push(&pack).unwrap();
    loop {
        match stream.advance() {
            Err(_) => break,
            Ok(PackStep::Model | PackStep::Decoding) => {}
            other => panic!("invalid KTX2 reached {other:?}"),
        }
    }
}

#[test]
fn pack_decoders_agree_on_mip_order() {
    let mut pack = texture_pack(1);
    let start = texture_start(&pack);
    let first = start + 80;
    let second = first + 24;
    let mut offset = [0; 8];
    offset.copy_from_slice(&pack[first..first + 8]);
    pack.copy_within(second..second + 8, first);
    pack[second..second + 8].copy_from_slice(&offset);
    // At 4x4 and below the encoded mips each occupy one block, with identical content.
    let mut stream = ZpakStream::default();
    stream.push(&pack).unwrap();
    assert_eq!(read_zpak(&pack).is_ok(), stream.finish().is_ok());
}

#[test]
fn rejects_a_small_pack_with_oversized_total_decoded_mips() {
    let mut pack = texture_pack(4);
    let start = texture_start(&pack);
    // Four individually admissible 4K RGBA mip chains expand to 358 MB.
    // The zero-filled levels are valid zstd frames of 128 KiB RLE blocks.
    let header = ktx2::Header::from_bytes(pack[start..start + 80].try_into().unwrap()).unwrap();
    let format = ktx2::Format::R8G8B8A8_UNORM;
    let (dfd, _) = ktx2::dfd::Basic::from_format(format).unwrap();
    let dfd = ktx2::dfd::Block::Basic(dfd).to_vec();
    let dfd_offset = 80 + 13 * 24;
    let header = ktx2::Header {
        format: Some(format),
        pixel_width: 4096,
        pixel_height: 4096,
        level_count: 13,
        index: ktx2::Index {
            dfd_byte_offset: dfd_offset as u32,
            dfd_byte_length: 4 + dfd.len() as u32,
            ..header.index
        },
        ..header
    };
    let mut ktx = header.as_bytes().to_vec();
    ktx.resize(dfd_offset, 0);
    ktx.extend(header.index.dfd_byte_length.to_le_bytes());
    ktx.extend(dfd);
    for level in (0..13).rev() {
        let size = (4096_u32 >> level).pow(2) * 4;
        let offset = ktx.len();
        // 4-byte content size, 128 KiB window, followed by RLE blocks.
        ktx.extend([0x28, 0xb5, 0x2f, 0xfd, 0x80, 0x38]);
        ktx.extend(size.to_le_bytes());
        let mut remaining = size;
        while remaining > 0 {
            let block = remaining.min(128 * 1024);
            remaining -= block;
            let block_header = (block << 3) | 2 | u32::from(remaining == 0);
            ktx.extend(&block_header.to_le_bytes()[..3]);
            ktx.push(0);
        }
        let entry = ktx2::LevelIndex {
            byte_offset: offset as u64,
            byte_length: (ktx.len() - offset) as u64,
            uncompressed_byte_length: u64::from(size),
        };
        let at = 80 + 24 * level;
        ktx[at..at + 24].copy_from_slice(&entry.as_bytes());
    }
    pack.truncate(start - 4);
    for _ in 0..4 {
        pack.extend((ktx.len() as u32).to_le_bytes());
        pack.extend(&ktx);
    }
    assert!(pack.len() < 16 * 1024);
    let Err(error) = read_zpak(&pack) else {
        panic!("decoded mip chain must be capped");
    };
    assert!(error.to_string().contains("decoded"), "{error}");
    let mut stream = ZpakStream::default();
    stream.push(&pack).unwrap();
    let mut mips = 0;
    loop {
        match stream.advance() {
            Err(error) => {
                assert!(error.to_string().contains("decoded"), "{error}");
                assert_eq!(mips, 26);
                break;
            }
            Ok(PackStep::Model | PackStep::Decoding | PackStep::Texture) => {}
            Ok(PackStep::Mip { texture, .. }) => {
                assert!(texture < 2, "over-budget texture published a mip");
                mips += 1;
            }
            other => panic!("oversized APAK reached {other:?}"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn malformed_pack_fails_without_stranding_native_loader_jobs() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let valid = texture_pack(1);
    let mut malformed = valid.clone();
    let start = texture_start(&malformed);
    let dfd = u32::from_le_bytes(malformed[start + 48..start + 52].try_into().unwrap()) as usize;
    malformed[start + dfd + 16] = 0xff;
    let mut assets = Assets::default();
    let bad = assets
        .request_path(DataPath::from_bytes("bad.zpak", malformed, 0), None, false)
        .unwrap();
    let good = assets
        .request_path(DataPath::from_bytes("good.zpak", valid, 0), None, false)
        .unwrap();
    let (mut failed, mut ready) = (false, false);
    support::until("the malformed asset to fail and the next to load", || {
        assets.poll(|event| match event {
            AssetEvent::Failed { id, .. } if id == bad => failed = true,
            AssetEvent::Ready { id, .. } if id == good => ready = true,
            _ => {}
        });
        failed && ready
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn reserved_model_loads_only_when_asked() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let mut assets = Assets::default();
    let reserved = assets
        .reserve_path(
            DataPath::from_bytes("later.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();
    let marker = assets
        .request_path(
            DataPath::from_bytes("now.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();
    let mut published = Vec::new();
    let mut poll = |assets: &mut Assets, until: amper_assets::ModelId| {
        support::until(&format!("{until:?}"), || {
            assets.poll(|event| {
                if let AssetEvent::Ready { id, .. } = event {
                    published.push(id);
                }
            });
            published.contains(&until)
        });
    };
    poll(&mut assets, marker);
    assert!(assets.model(reserved).is_none());
    assets.load(reserved).unwrap();
    assets.load(reserved).unwrap();
    poll(&mut assets, reserved);
    assert_eq!(published.iter().filter(|&&id| id == reserved).count(), 1);
    assert_eq!(assets.revision(reserved), Some(1));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn replace_source_reloads_a_failed_model_under_the_same_id() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let mut assets = Assets::default();
    let id = assets
        .request_path(
            DataPath::from_bytes("broken.glb", b"not a model".to_vec(), 0),
            None,
            false,
        )
        .unwrap();
    let mut failed = false;
    support::until("the broken source to fail", || {
        assets.poll(|event| {
            if matches!(event, AssetEvent::Failed { id: event_id, .. } if event_id == id) {
                failed = true;
            }
        });
        failed
    });
    assert!(assets.error(id).is_some());

    let good = texture_pack(1);
    assets
        .replace_source(id, DataPath::from_bytes("good.zpak", good, 0), None, false)
        .unwrap();
    assert!(
        assets.error(id).is_none(),
        "the failed source's error survived the replacement"
    );
    let mut ready = false;
    support::until("the replaced source to publish", || {
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id: event_id, .. } if event_id == id) {
                ready = true;
            }
        });
        ready
    });
    assert!(assets.model(id).is_some());
    assert!(assets.model_complete(id));
    assert_eq!(assets.revision(id), Some(2));

    // A failed replacement keeps the previously published model visible.
    assets
        .replace_source(
            id,
            DataPath::from_bytes("broken.zpak", b"not a pack".to_vec(), 0),
            None,
            false,
        )
        .unwrap();
    support::until("the broken replacement to fail", || {
        assets.poll(|_| {});
        assets.error(id).is_some()
    });
    assert!(
        assets.model(id).is_some(),
        "the published model disappeared during a failed replacement"
    );
    assert_eq!(assets.revision(id), Some(2));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn replacing_a_reserved_source_stays_inert_until_load() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let mut assets = Assets::default();
    // The old source would fail to parse, so a stray read shows up as a Failed event.
    let reserved = assets
        .reserve_path(
            DataPath::from_bytes("later.zpak", b"not a pack".to_vec(), 0),
            None,
            false,
        )
        .unwrap();
    assets
        .replace_source(
            reserved,
            DataPath::from_bytes("fresh.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();

    // The native worker runs jobs in order, so a job the replacement queued
    // would have reported before this marker became ready.
    let marker = assets
        .request_path(
            DataPath::from_bytes("marker.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();
    let (mut events, mut marker_ready) = (0, false);
    support::until("the marker model", || {
        assets.poll(|event| match event {
            AssetEvent::Failed { id, .. } | AssetEvent::Ready { id, .. } if id == reserved => {
                events += 1;
            }
            AssetEvent::Ready { id, .. } if id == marker => marker_ready = true,
            _ => {}
        });
        marker_ready
    });
    assert_eq!(events, 0, "the replacement read a reserved model");
    assert!(assets.model(reserved).is_none());
    assert_eq!(assets.revision(reserved), None);
    assert_eq!(assets.error(reserved), None);

    assets.load(reserved).unwrap();
    let mut ready = false;
    support::until("the replaced source to load", || {
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id, .. } if id == reserved) {
                ready = true;
            }
        });
        ready
    });
    assert!(assets.model(reserved).is_some());
    assert_eq!(assets.revision(reserved), Some(1));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn polling_while_presenting_leaves_events_for_the_runtime() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let mut assets = Assets::default();
    let id = assets
        .request_path(
            DataPath::from_bytes("unit.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();
    // Every runtime poll follows a poll made while presenting. Whenever the
    // worker finishes, the presenting poll that comes next must leave its
    // event for the runtime poll behind it.
    let (mut while_presenting, mut ready) = (0, 0);
    support::until("the runtime poll to see the model", || {
        assets.set_presenting(true);
        assets.poll(|_| while_presenting += 1);
        assets.set_presenting(false);
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id: event_id, .. } if event_id == id) {
                ready += 1;
            }
        });
        ready != 0
    });
    assert_eq!(
        while_presenting, 0,
        "polling while presenting consumed events"
    );
    assert_eq!(ready, 1, "the runtime poll saw the Ready event once");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn reserved_model_never_loaded_stays_inert() {
    use amper_assets::{AssetEvent, Assets};
    use amper_client_core::DataPath;

    let mut assets = Assets::default();
    // Any read would fail to parse, so a mistaken job would show up as a Failed event.
    let reserved = assets
        .reserve_path(
            DataPath::from_bytes("never.zpak", b"not a pack".to_vec(), 0),
            None,
            false,
        )
        .unwrap();
    let mut events = 0;
    // The native worker runs jobs in order, so a job mistakenly queued for the reservation
    // would have delivered its Failed before this valid marker became ready.
    let marker = assets
        .request_path(
            DataPath::from_bytes("marker.zpak", texture_pack(1), 0),
            None,
            false,
        )
        .unwrap();
    let mut marker_ready = false;
    support::until("the marker model", || {
        assets.poll(|event| match event {
            AssetEvent::Failed { id, .. } | AssetEvent::Ready { id, .. } if id == reserved => {
                events += 1;
            }
            AssetEvent::Ready { id, .. } if id == marker => marker_ready = true,
            _ => {}
        });
        marker_ready
    });
    assert_eq!(events, 0, "a job was queued for the reserved model");
    assert!(assets.model(reserved).is_none());
    assert_eq!(assets.revision(reserved), None);
    assert_eq!(assets.error(reserved), None);
}

#[test]
fn mutated_glb_and_zpak_never_panic() {
    let exported = std::env::var_os("AMPER_FUZZ_GLB").map(|path| {
        let file = std::fs::File::open(path).unwrap();
        let mut bytes = Vec::new();
        use std::io::Read as _;
        file.take(32 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.len() <= 32 * 1024 * 1024);
        import(&bytes, None, |uri| {
            Err(format!("unexpected external URI: {uri}").into())
        })
        .unwrap();
        bytes
    });
    let glb_iterations = if exported.is_some() { 32 } else { 256 };
    let glb = exported.unwrap_or_else(|| fixture(false, 2));
    let pack = texture_pack(1);
    let mut random = 0x9b84_650a_u32;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random as usize
    };
    for (is_pack, seed, iterations) in [(false, glb, glb_iterations), (true, pack, 1024)] {
        let mut data = seed.clone();
        for i in 0..iterations {
            data.clear();
            data.extend_from_slice(&seed);
            let mutation_range = if i % 3 == 0 {
                data.len()
            } else {
                data.len().min(4096)
            };
            for _ in 0..1 + next() % 8 {
                data[next() % mutation_range] ^= 1 << (next() % 8);
            }
            if i % 8 == 0 {
                data.truncate(next() % data.len());
            }
            if is_pack {
                let full = read_zpak(&data);
                let mut stream = ZpakStream::default();
                for chunk in data.chunks(97) {
                    stream.push(chunk).unwrap();
                }
                let streamed = stream.finish();
                assert_eq!(full.is_ok(), streamed.is_ok(), "APAK mutation {i}");
                if let (Ok(full), Ok(streamed)) = (full, streamed) {
                    assert_eq!(full, streamed);
                }
            } else {
                let _ = import(&data, None, |uri| {
                    Err(format!("unexpected external URI: {uri}").into())
                });
            }
        }
    }
}

#[test]
fn zpak_retains_the_offline_block_formats() {
    let cases = [
        (
            TextureUsage::Color,
            255,
            TextureFormat::Bc7Srgb,
            TextureFormat::Bc1Srgb,
        ),
        (
            TextureUsage::Color,
            80,
            TextureFormat::Bc7Srgb,
            TextureFormat::Bc3Srgb,
        ),
        (
            TextureUsage::Data,
            80,
            TextureFormat::Bc7,
            TextureFormat::Bc3,
        ),
        (
            TextureUsage::Scalar,
            255,
            TextureFormat::Bc4,
            TextureFormat::Bc4,
        ),
        (
            TextureUsage::Normal,
            255,
            TextureFormat::Bc5,
            TextureFormat::Bc5,
        ),
    ];
    let model = Model {
        textures: cases
            .iter()
            .map(|&(usage, alpha, _, _)| Texture {
                name: format!("{usage:?}_{alpha}"),
                usage,
                format: if usage == TextureUsage::Color {
                    TextureFormat::Rgba8Srgb
                } else {
                    TextureFormat::Rgba8
                },
                mips: vec![Mip {
                    width: 4,
                    height: 4,
                    bytes: [128, 128, 255, alpha].repeat(16),
                }],
            })
            .collect(),
        ..Model::default()
    };
    for packing in [TexturePacking::Bc7, TexturePacking::LegacyBc] {
        let pack = write_zpak(&model, 4, &packing).unwrap();
        let baked = read_zpak(&pack).unwrap();
        let expected = cases.map(|(_, _, shipping, legacy)| {
            if packing == TexturePacking::Bc7 {
                shipping
            } else {
                legacy
            }
        });
        assert_eq!(
            baked
                .textures
                .iter()
                .map(|texture| texture.format)
                .collect::<Vec<_>>(),
            expected,
        );
    }
}

#[test]
fn split_lod_packs_keep_each_mesh_simplification_with_its_vertices() {
    use amper_assets::{Indices, MeshLod, write_zpak_lod};
    let mut model = read_zpak(&texture_pack(0)).unwrap();
    let mut mesh = model.meshes.remove(0);
    mesh.lod = 0;
    mesh.primitives[0].indices = Indices::U16(vec![0, 1, 2, 2, 1, 0]);
    model.meshes = vec![mesh.clone(), mesh];
    model.meshes[1].lod = 2;
    model.meshes[1].primitives[0].vertices[0].position[0] += 1.;
    for (i, indices) in [vec![0, 1, 2], vec![2, 1, 0]].into_iter().enumerate() {
        model.lods.insert(
            (i, 0),
            vec![MeshLod {
                error: 0.25,
                indices,
            }],
        );
    }
    for (i, level) in [0, 2].into_iter().enumerate() {
        let bytes = write_zpak_lod(&model, level, 4, &RustBlockEncoder).unwrap();
        let split = read_zpak(&bytes).unwrap();
        assert_eq!(split.lods[&(0, 0)], model.lods[&(i, 0)]);
        assert_eq!(
            split.meshes[0].primitives[0].vertices[0].position,
            model.meshes[i].primitives[0].vertices[0].position
        );
    }
}

#[test]
fn split_lod_packs_omit_far_geometry_and_textures_from_first_frame() {
    use amper_assets::{TextureRef, Wrap, write_zpak_lod};
    let mut model = read_zpak(&texture_pack(1)).unwrap();
    model.meshes.truncate(1);
    model.meshes[0].lod = 0;
    model.meshes[0].primitives[0].material = Some(0);
    let mut far = model.meshes[0].clone();
    far.lod = 2;
    far.primitives[0].material = Some(1);
    model.meshes.push(far);
    model.materials.truncate(1);
    model.materials.push(model.materials[0].clone());
    model.materials[1].metallic_roughness_texture = Some(TextureRef {
        texture: 0,
        uv_set: 0,
        min_filter: None,
        mag_filter: None,
        wrap: [Wrap::Repeat; 2],
    });
    let original = write_zpak(&model, 4, &RustBlockEncoder).unwrap();
    let pack = |level| write_zpak_lod(&model, level, 4, &RustBlockEncoder);
    let near = read_zpak(&pack(0).unwrap()).unwrap();
    assert_eq!(near.meshes.len(), 1);
    assert_eq!(near.meshes[0].lod, 0);
    assert!(near.textures.is_empty());
    assert!(pack(1).is_err());
    let far = read_zpak(&pack(2).unwrap()).unwrap();
    assert_eq!(far.meshes.len(), 1);
    assert_eq!(far.meshes[0].lod, 2);
    assert_eq!(far.textures.len(), 1);
    assert_eq!(original, write_zpak(&model, 4, &RustBlockEncoder).unwrap());
}

#[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
#[test]
fn watched_glb_texture_and_clip_each_recover_from_a_broken_save() {
    use amper_assets::Assets;
    use amper_client_core::DataRoot;
    use std::fs;
    let dir = std::env::temp_dir().join(format!("amper-live-model-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let image = dir.join("paint.png");
    let model = dir.join("actor.glb");
    let clip = dir.join("actor.anim.json");
    let paint = |red| {
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, 1, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header()
            .unwrap()
            .write_image_data(&[red, 0, 0])
            .unwrap();
        bytes
    };
    let actor = |name: &str| {
        fixture_with(false, 2, |doc| {
            doc["images"] = json!([{"uri":"paint.png"}]);
            doc["textures"] = json!([{"source":0}]);
            doc["materials"][0]["pbrMetallicRoughness"] = json!({"baseColorTexture":{"index":0}});
            doc["meshes"][0]["name"] = json!(name);
        })
    };
    let markers = |name: &str| {
        json!({"version":1,"fps":30,"clips":{"take":{"frames":2,"loop":true,"events":[{"name":name,"frame":1.5}]}}}).to_string().into_bytes()
    };
    fs::write(&image, paint(1)).unwrap();
    fs::write(&model, actor("before_LOD2")).unwrap();
    fs::write(&clip, markers("before")).unwrap();
    let mut assets = Assets::new(DataRoot::new(&dir));
    assets.watch_assets(&dir).unwrap();
    let id = assets.request("actor.glb").unwrap();
    support::until("initial model", || {
        assets.poll(|_| {});
        assert_eq!(assets.error(id), None);
        assets.model(id).is_some()
    });
    for (path, bytes) in [
        (&image, paint(222)),
        (&clip, markers("after")),
        (&model, actor("after_LOD2")),
    ] {
        let rev = assets.revision(id);
        fs::write(path, b"broken").unwrap();
        support::until("rejected edit", || {
            assets.poll(|_| {});
            assets.error(id).is_some()
        });
        assert_eq!(assets.revision(id), rev);
        assert!(assets.model(id).is_some());
        fs::write(path, bytes).unwrap();
        support::until("fixed edit", || {
            assets.poll(|_| {});
            assets.revision(id) != rev
        });
        assert_eq!(assets.error(id), None);
    }
    let loaded = assets.model(id).unwrap();
    assert_eq!(loaded.textures[0].mips[0].bytes[0], 222);
    assert_eq!(loaded.sidecar.clips["take"].events[0].name, "after");
    assert!(loaded.meshes[0].name.starts_with("after"));
    drop(assets);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn animation_extras_and_sidecar_share_the_packed_schedule() {
    let bytes = fixture_with(false, 2, |doc| {
        doc["animations"][0]["extras"] = json!({"events":[{"name":"hit","frame":1.5}]});
    });
    let data = AnimSidecar::from_json(br#"{"version":1,"fps":30,"clips":{"take":{"frames":2,"events":[{"name":"cast_point","frame":0}]}}}"#).unwrap();
    let model = import(&bytes, Some(data), |_| unreachable!()).unwrap();
    let packed = read_zpak(&write_zpak(&model, 4, &RustBlockEncoder).unwrap()).unwrap();
    let events = packed.sidecar.clip_events("take", 60, 1.0).unwrap();
    assert_eq!(
        (events[0].name, events[1].name, events[1].tick),
        ("cast_point", "hit", 3)
    );
    assert_eq!(packed.sidecar, model.sidecar);
    let duplicate = import(&bytes, Some(model.sidecar), |_| unreachable!()).unwrap_err();
    assert!(duplicate.to_string().contains("duplicate event"));
}

#[test]
fn ignored_texture_transforms_warn_once_per_affected_material() {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[128, 128, 255, 255])
        .unwrap();
    let transformed = json!({"index":0,"extensions":{"KHR_texture_transform":{"scale":[2,2]}}});
    let mut doc = json!({
        "asset":{"version":"2.0"}, "extensionsUsed":["KHR_texture_transform"],
        "buffers":[{"byteLength":png.len()}],
        "bufferViews":[{"buffer":0,"byteLength":png.len()}],
        "images":[{"bufferView":0,"mimeType":"image/png"}], "textures":[{"source":0}],
        "materials":[
            {"name":"Plain","emissiveTexture":{"index":0}},
            {"name":"Tiles","pbrMetallicRoughness":{"baseColorTexture":transformed},
             "emissiveTexture":transformed},
            {"name":"Grain","normalTexture":transformed},
            {"occlusionTexture":transformed}
        ]
    });
    let warnings = |doc: &Value| {
        import(&glb(doc.clone(), png.clone()), None, |_| unreachable!())
            .unwrap()
            .warnings
    };
    for listed in [true, false] {
        if !listed {
            doc["extensionsUsed"] = json!([]);
        }
        let messages = warnings(&doc);
        assert_eq!(messages.len(), 3);
        for (warning, name) in messages.iter().zip(["Tiles", "Grain", "Material 3"]) {
            assert!(warning.contains(name) && warning.contains("KHR_texture_transform"));
        }
    }
    doc["materials"].as_array_mut().unwrap().truncate(1);
    assert!(warnings(&doc).is_empty());
    doc["extensionsUsed"] = json!(["KHR_texture_transform"]);
    let messages = warnings(&doc);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("Plain") && messages[0].contains("KHR_texture_transform"));
}

#[test]
fn gltf_material_preserves_pbr_maps_and_uv_sets() {
    use amper_assets::{Shading, Wrap};
    let doc = json!({
        "asset": {"version":"2.0"},
        "scene":0, "scenes":[{"nodes":[0]}], "nodes":[{"mesh":0}],
        "buffers":[{"byteLength":84}],
        "bufferViews":[{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":24},
                       {"buffer":0,"byteOffset":60,"byteLength":24}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
                     {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                     {"bufferView":2,"componentType":5126,"count":3,"type":"VEC2"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0,"TEXCOORD_0":1,"TEXCOORD_1":2},"material":0}]}],
        "images":[{"uri":"surface.png"}],
        "samplers":[{"wrapS":33071,"wrapT":33648}],
        "textures":[{"source":0},{"source":0,"sampler":0}],
        "materials":[{
            "pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicRoughnessTexture":{"index":1,"texCoord":1},
                "metallicFactor":0.7,"roughnessFactor":0.3},
            "normalTexture":{"index":1,"texCoord":1,"scale":0.4},
            "occlusionTexture":{"index":0,"strength":0.6},
            "emissiveTexture":{"index":1},"emissiveFactor":[0.2,0.3,0.4]
        }]
    });
    let vertices = [
        0_f32, 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 0., 1., 1.,
    ];
    let bytes = glb(doc, bytemuck::cast_slice(&vertices).to_vec());
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[128, 79, 141, 255])
        .unwrap();
    let model = import(&bytes, None, |_| Ok(png.clone())).unwrap();
    let m = &model.materials[0];
    assert_eq!(m.shading, Shading::Stylized);
    assert_eq!(
        (
            m.metallic,
            m.roughness,
            m.normal_scale,
            m.occlusion_strength
        ),
        (0.7, 0.3, 0.4, 0.6)
    );
    assert_eq!(m.emissive, [0.2, 0.3, 0.4]);
    assert_eq!(
        model.meshes[0].primitives[0].uv1.as_ref().unwrap()[0],
        [1., 0.]
    );
    for (map, usage, set) in [
        (m.base_color_texture, TextureUsage::Color, 0),
        (m.metallic_roughness_texture, TextureUsage::Data, 1),
        (m.normal_texture, TextureUsage::Normal, 1),
        (m.occlusion_texture, TextureUsage::Data, 0),
        (m.emissive_texture, TextureUsage::Color, 0),
    ] {
        let map = map.unwrap();
        assert_eq!(map.uv_set, set);
        assert_eq!(model.textures[map.texture as usize].usage, usage);
    }
    assert_eq!(m.normal_texture.unwrap().wrap, [Wrap::Clamp, Wrap::Mirror]);
    assert_eq!(m.base_color_texture.unwrap().wrap, [Wrap::Repeat; 2]);
}
