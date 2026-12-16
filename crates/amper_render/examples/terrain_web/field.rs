use amper_assets::terrain::{Manifest, Terrain};
use amper_client_core::Error;
pub fn png(out: impl std::io::Write, size: u32, gray: bool, data: &[u8]) -> Result<(), Error> {
    let mut encoder = png::Encoder::new(out, size, size);
    encoder.set_color(if gray {
        png::ColorType::Grayscale
    } else {
        png::ColorType::Rgba
    });
    encoder.write_header()?.write_image_data(data)?;
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "Offline example art has no simulation state"
)]
pub fn field(reduced: bool) -> Result<Terrain, Error> {
    let mut manifest = Manifest {
        heightmap: "height".into(),
        spacing: 1.,
        elevation: [0., 64.],
        splats: vec!["lower".into(), "upper".into()],
        layers: [
            "sand", "moss", "fern", "grass", "rust", "rock", "slate", "snow",
        ]
        .map(String::from)
        .into(),
        tile_metres: 6.,
        periods: vec![],
        strokes: vec![],
        detail: vec![],
    };
    // Preserve the full elevation range on four-layer hardware.
    if reduced {
        manifest.splats.truncate(1);
        manifest.layers = [0, 2, 5, 7].map(|i| manifest.layers[i].clone()).into();
    }
    manifest.load(|name| {
        let gray = name == "height";
        let size = if gray || manifest.splats.iter().any(|s| s == name) {
            193
        } else {
            32
        };
        let mut pixels = vec![];
        for j in 0..size {
            for i in 0..size {
                let x = i as f32;
                let z = j as f32;
                let river = (x - 95. - 15. * (z * 0.068).sin()).abs();
                let h = (0.5
                    + 0.22 * (x * 0.075 + z * 0.043).sin()
                    + 0.19 * (z * 0.12 - x * 0.03).cos()
                    + 0.04 * (x * 0.39 + z * 0.19).cos())
                    * (river / 32.).min(1.);
                if gray {
                    pixels.push((h * 255.) as u8);
                } else if name == "lower" || name == "upper" {
                    let start = if name == "lower" { 0 } else { 4 };
                    for k in start..start + 4 {
                        let band =
                            h * if reduced { 3.6 } else { 8. } + 0.24 * (x * 0.32 + z * 0.17).sin();
                        let floor = if !reduced && k == 3 { 0.08 } else { 0. };
                        pixels.push(((1. - (band - k as f32).abs()).max(floor) * 255.) as u8);
                    }
                } else {
                    let colors = [
                        [218., 187., 123.],
                        [139., 166., 74.],
                        [78., 137., 65.],
                        [133., 157., 75.],
                        [170., 110., 66.],
                        [131., 105., 91.],
                        [95., 99., 116.],
                        [246., 248., 255.],
                    ];
                    let index = manifest.layers.iter().position(|s| s == name).unwrap();
                    let index = if reduced { [0, 2, 5, 7][index] } else { index };
                    let seed = (j * size + i + 1) as u32;
                    let hash = seed.wrapping_mul(0x9e37_79b9);
                    let noise = ((hash ^ (hash >> 16)).wrapping_mul(0x85eb_ca6b) >> 24) as u8;
                    pixels.extend(colors[index].map(|c| (c * (0.86 + noise as f32 * 0.001)) as u8));
                    pixels.push(noise);
                }
            }
        }
        let mut bytes = vec![];
        png(&mut bytes, size, gray, &pixels)?;
        Ok(bytes)
    })
}
