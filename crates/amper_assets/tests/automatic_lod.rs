use amper_assets::{RustBlockEncoder, import, read_zpak, write_zpak};

#[test]
fn repeatable_import_and_pack_with_bounded_triangles() {
    let mut data = Vec::new();
    for y in 0..33 {
        for x in 0..33 {
            let x = x as f32 / 32.;
            let y = y as f32 / 32.;
            data.extend_from_slice(bytemuck::bytes_of(&[x, y, 0.2 * (x * x + y * y)]));
        }
    }
    let offset = data.len();
    for y in 0..32u16 {
        for x in 0..32 {
            let a = y * 33 + x;
            data.extend_from_slice(bytemuck::bytes_of(&[
                a,
                a + 1,
                a + 33,
                a + 1,
                a + 34,
                a + 33,
            ]));
        }
    }
    let scene = serde_json::json!({
        "asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
        "buffers":[{"uri":"grid.bin","byteLength":data.len()}],
        "bufferViews":[{"buffer":0,"byteLength":offset},{"buffer":0,"byteOffset":offset,"byteLength":data.len()-offset}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":1089,"type":"VEC3","min":[0,0,0],"max":[1,1,0.4]},
        {"bufferView":1,"componentType":5123,"count":6144,"type":"SCALAR"}]
    });
    let load = || import(scene.to_string().as_bytes(), None, |_| Ok(data.clone())).unwrap();
    let model = load();
    let levels = &model.lods[&(0, 0)];
    assert!(levels.len() >= 3);
    assert!(levels.last().unwrap().indices.len() <= 6144 / 4);
    assert!(levels.iter().map(|l| l.indices.len()).sum::<usize>() <= 6144);
    assert!(
        levels
            .windows(2)
            .all(|w| w[0].error <= w[1].error && w[0].indices.len() > w[1].indices.len())
    );
    let pack = |m| write_zpak(m, 4, &RustBlockEncoder).unwrap();
    let bytes = pack(&model);
    assert_eq!(bytes, pack(&load()));
    assert_eq!(read_zpak(&bytes).unwrap().lods, model.lods);

    for (node, mesh) in [
        ("Tree_LOD0", "Tree"),
        ("Tree", "Tree_LOD00"),
        ("Tree", "Tree_LOD1"),
    ] {
        let mut authored = scene.clone();
        authored["nodes"][0]["name"] = node.into();
        authored["meshes"][0]["name"] = mesh.into();
        let model = import(authored.to_string().as_bytes(), None, |_| Ok(data.clone())).unwrap();
        assert!(model.lods.is_empty(), "{node} / {mesh}");
    }
}
