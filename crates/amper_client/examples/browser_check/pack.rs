use amper_client::{
    Error,
    assets::{
        self, AlphaMode, Bounds, Indices, Material, Mesh, Mip, Model, Primitive, Texture,
        TextureFormat, TextureRef, TextureUsage, Vertex, Wrap,
    },
    glam::{Mat4, Vec3},
};

/// The colour the middle of the page's quad shows once the pack's texture has streamed in.
const COLOR: [u8; 4] = [72, 163, 232, 255];
const EDGE: u32 = 256;

/// One colour in the middle half and noise around it, so the pack is too large for one network chunk.
fn pixels() -> Vec<u8> {
    let mut seed = 0x9e37_79b9u32;
    let mut bytes = Vec::with_capacity((EDGE * EDGE * 4) as usize);
    for y in 0..EDGE {
        for x in 0..EDGE {
            let middle =
                (EDGE / 4..EDGE * 3 / 4).contains(&x) && (EDGE / 4..EDGE * 3 / 4).contains(&y);
            if middle {
                bytes.extend(COLOR);
            } else {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let [r, g, b, _] = seed.to_le_bytes();
                bytes.extend([r, g, b, 255]);
            }
        }
    }
    bytes
}

pub fn run() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let (Some(flag), Some(path), None) = (args.next(), args.next(), args.next()) else {
        return Err(
            "usage: browser_check --write-pack FILE | --serve (with the net-server feature)".into(),
        );
    };
    if flag != "--write-pack" {
        return Err(
            "usage: browser_check --write-pack FILE | --serve (with the net-server feature)".into(),
        );
    }
    let bytes = assets::write_zpak(&model(), EDGE, &assets::RustBlockEncoder)?;
    std::fs::write(&path, &bytes)?;
    println!("{path}: {} bytes", bytes.len());
    Ok(())
}

/// One textured quad in clip space: x in [-0.35, 0.35], y in [0, 0.8].
fn model() -> Model {
    let (width, height) = (0.35, 0.8);
    let vertices = [
        [-width, 0.0, 0.0],
        [width, 0.0, 0.0],
        [width, height, 0.0],
        [-width, height, 0.0],
    ]
    .into_iter()
    .zip([[0, 65535], [65535, 65535], [65535, 0], [0, 0]])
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
                    min: Vec3::new(-width, 0.0, 0.0),
                    max: Vec3::new(width, height, 0.0),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        materials: vec![Material {
            shading: Default::default(),
            double_sided: true,
            base_color_texture: Some(TextureRef {
                texture: 0,
                uv_set: 0,
                min_filter: None,
                mag_filter: None,
                wrap: [Wrap::Repeat; 2],
            }),
            name: "quad".into(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            emissive_strength: 0.0,
            alpha: AlphaMode::Opaque,
            metallic_roughness_texture: None,
            normal_texture: None,
            lobes: Default::default(),
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
        }],
        textures: vec![Texture {
            name: "quad color".into(),
            format: TextureFormat::Rgba8Srgb,
            usage: TextureUsage::Color,
            mips: vec![Mip {
                width: EDGE,
                height: EDGE,
                bytes: pixels(),
            }],
        }],
        ..Model::default()
    }
}

#[test]
fn browser_pack_encodings_and_cpu_fallback() -> Result<(), Error> {
    use assets::TexturePacking::{Bc7, LegacyBc, UncompressedColor};
    let source = model();
    let original = assets::write_zpak(&source, EDGE, &assets::RustBlockEncoder)?;
    for (packing, format, base_bytes) in [
        (Bc7, TextureFormat::Bc7Srgb, 65536),
        (LegacyBc, TextureFormat::Bc1Srgb, 32768),
        (UncompressedColor, TextureFormat::Rgba8Srgb, 262144),
    ] {
        let pack = assets::write_zpak(&source, EDGE, &packing)?;
        if packing == Bc7 {
            assert_eq!(pack, original);
        }
        let decoded = assets::read_zpak(&pack)?;
        let image = &decoded.textures[0];
        assert_eq!(image.format, format);
        assert_eq!(image.mips[0].bytes.len(), base_bytes);
        let fallback = image.to_rgba8_half()?;
        let mip = &fallback.mips[0];
        assert_eq!(fallback.format, TextureFormat::Rgba8Srgb);
        if packing == UncompressedColor {
            assert_eq!(image, &fallback);
            assert_eq!(mip.bytes, pixels());
        } else {
            assert_eq!(mip.width, EDGE / 2);
        }
        let center = (mip.width * (mip.height / 2) + mip.width / 2) as usize * 4;
        assert!(
            mip.bytes[center..center + 4]
                .iter()
                .zip(COLOR)
                .all(|(a, b)| a.abs_diff(b) <= 16)
        );
        println!(
            "{packing:?}: {} pack bytes, {base_bytes} base mip bytes",
            pack.len()
        );
    }
    Ok(())
}
