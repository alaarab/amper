//! Colour grading tables imported from three-dimensional `.cube` files.
use crate::{Assets, FileId, FileState};
use amper_client_core::{DataPath, Error};
use half::f16;

/// Linear RGBA binary16 strip. Red varies fastest, then blue, then green.
#[derive(Clone, Debug)]
pub struct GradeLut {
    /// Number of samples per colour axis, from 2 through 32.
    pub edge: u32,
    /// RGBA half-float bits for an `edge²` by `edge` strip, with alpha fixed at 1.
    pub rgba16f: Vec<u16>,
}

impl GradeLut {
    fn empty(edge: u32) -> Result<Self, Error> {
        if !(2..=32).contains(&edge) {
            return Err(format!("LUT_3D_SIZE {edge} outside 2..=32").into());
        }
        Ok(Self {
            edge,
            rgba16f: vec![0; (4 * edge.pow(3)) as usize],
        })
    }

    // .cube order is RGB (red fastest), unlike the GPU strip.
    fn set(&mut self, i: usize, rgb: [f32; 3]) {
        let n = self.edge as usize;
        let start = 4 * (i % n + i / (n * n) * n + i / n % n * n * n);
        let [r, g, b] = rgb;
        self.rgba16f[start..start + 4]
            .copy_from_slice(&[r, g, b, 1.].map(|v| f16::from_f32(v).to_bits()));
    }

    /// Unit-domain authoring chart, before the LogC-to-linear output transform.
    pub fn neutral_strip(edge: u32) -> Result<Self, Error> {
        let mut lut = Self::empty(edge)?;
        for i in 0..edge.pow(3) {
            lut.set(
                i as usize,
                [i % edge, i / edge % edge, i / edge / edge].map(|x| x as f32 / (edge - 1) as f32),
            );
        }
        Ok(lut)
    }

    /// Export a unit-domain RGB16 PNG chart with no display transfer function.
    pub fn write_neutral_png(edge: u32, output: impl std::io::Write) -> Result<(), Error> {
        let strip = Self::neutral_strip(edge)?;
        let mut encoder = png::Encoder::new(output, edge * edge, edge);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder.write_header()?;
        let mut data = Vec::with_capacity(edge.pow(3) as usize * 6);
        for pixel in strip.rgba16f.as_chunks::<4>().0 {
            for &channel in &pixel[..3] {
                let value = f16::from_bits(channel).to_f32();
                data.extend_from_slice(&((value * 65535.).round() as u16).to_be_bytes());
            }
        }
        writer.write_image_data(&data)?;
        writer.finish()?;
        Ok(())
    }

    /// Read a unit-domain 3D cube with a 2..=32 edge and red-fastest samples.
    pub fn from_cube(path: &DataPath, bytes: &[u8]) -> Result<Self, Error> {
        parse(std::str::from_utf8(bytes).map_err(|e| path.error(e))?).map_err(|e| path.error(e))
    }
}

fn parse(text: &str) -> Result<GradeLut, Error> {
    let mut lut = None;
    let mut count = 0;
    for (line, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let mut words = raw.split('#').next().unwrap_or_default().split_whitespace();
        let Some(first) = words.next() else { continue };
        let invalid = || {
            format!(
                "line {}: invalid 3D cube entry or unsupported domain",
                line + 1
            )
        };
        if first == "TITLE" {
            continue;
        }
        if first == "LUT_3D_SIZE" && lut.is_none() {
            let n = words
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?;
            if words.next().is_some() {
                return Err(invalid().into());
            }
            lut = Some(GradeLut::empty(n)?);
            continue;
        }
        let domain = match first {
            "DOMAIN_MIN" => Some(0.),
            "DOMAIN_MAX" => Some(1.),
            _ => None,
        };
        let mut values = domain.is_none().then_some(first).into_iter().chain(words);
        let mut rgb = [0.; 3];
        for v in &mut rgb {
            *v = values
                .next()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.abs() <= 65504.)
                .ok_or_else(invalid)?;
        }
        if values.next().is_some() {
            return Err(invalid().into());
        }
        if let Some(x) = domain {
            if rgb != [x; 3] {
                return Err(invalid().into());
            }
            continue;
        }
        let table = lut.as_mut().ok_or("missing LUT_3D_SIZE before samples")?;
        if count < table.rgba16f.len() / 4 {
            table.set(count, rgb)
        }
        count += 1;
    }
    let table = lut.ok_or("missing LUT_3D_SIZE")?;
    let expected = table.rgba16f.len() / 4;
    if count != expected {
        return Err(format!(
            "edge {} expected {expected} samples, got {count}",
            table.edge
        )
        .into());
    }
    Ok(table)
}

/// Poll after Assets::poll. Native dev builds re-request edited files.
pub struct CubeLoader {
    path: DataPath,
    pending: Option<FileId>,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    stamp: Option<std::time::SystemTime>,
}
impl CubeLoader {
    /// Requests the grading table at `path` from the asset manager.
    pub fn new(path: DataPath, assets: &mut Assets) -> Self {
        Self {
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            stamp: modified(&path),
            pending: Some(assets.request_file(path.clone())),
            path,
        }
    }
    /// Returns each completed request once, or `None` while loading or idle.
    ///
    /// # Errors
    /// Returns an error if the request failed, was released early or contained an invalid grading
    /// table.
    pub fn poll(&mut self, assets: &mut Assets) -> Option<Result<GradeLut, Error>> {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.pending.is_none() {
            let stamp = modified(&self.path);
            if stamp != self.stamp {
                self.stamp = stamp;
                self.pending = Some(assets.request_file(self.path.clone()));
            }
        }
        let id = self.pending?;
        let result = match assets.file(id) {
            FileState::Loading => return None,
            FileState::Ready(bytes) => GradeLut::from_cube(&self.path, bytes),
            FileState::Failed(e) => Err(e.to_string().into()),
            FileState::Released => Err(self.path.error("cube request released")),
        };
        assets.release_file(id);
        self.pending = None;
        Some(result)
    }
}

#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
fn modified(path: &DataPath) -> Option<std::time::SystemTime> {
    if path.embedded_bytes().is_some() {
        return None;
    }
    path.as_path().metadata().ok()?.modified().ok()
}

#[test]
fn cube_errors_and_strip_order() {
    let path = DataPath::new("look.cube");
    for (body, hint) in [
        ("33", "33"),
        ("2\n1 1 1", "expected 8 samples, got 1"),
        ("2\nNaN 0 0", "line 2"),
        ("2\nDOMAIN_MAX 2 2 2", "domain"),
    ] {
        let err = GradeLut::from_cube(&path, format!("LUT_3D_SIZE {body}").as_bytes())
            .unwrap_err()
            .to_string();
        assert!(err.contains("look.cube") && err.contains(hint), "{err}");
    }
    let data = b"# test\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1";
    let mut assets = Assets::new(Default::default());
    let mut loader = CubeLoader::new(
        DataPath::from_bytes("look.cube", data.to_vec(), 0),
        &mut assets,
    );
    let strip = loader.poll(&mut assets).unwrap().unwrap();
    assert_eq!(strip.rgba16f, GradeLut::neutral_strip(2).unwrap().rgba16f);
    assert_eq!(strip.rgba16f[10], f16::ONE.to_bits());
    assert!(loader.poll(&mut assets).is_none());
}

#[cfg(all(test, feature = "dev", not(target_arch = "wasm32")))]
#[test]
fn cube_reload_after_malformed_edit() -> Result<(), Error> {
    use std::{
        fs::File,
        io::Write,
        time::{Duration, SystemTime},
    };
    let path = std::env::temp_dir().join(format!("cube-{}.cube", std::process::id()));
    let write = |revision: u64, body: &str| -> Result<(), Error> {
        let mut file = File::create(&path)?;
        writeln!(file, "LUT_3D_SIZE 2\n{body}")?;
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1000 * revision))?;
        Ok(())
    };
    write(1, &"1 0 0\n".repeat(8))?;
    let mut assets = Assets::default();
    let mut loader = CubeLoader::new(DataPath::new(&path), &mut assets);
    let mut next = || {
        // wall-clock: hang guard for the native file worker.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assets.poll(|_| {});
            if let Some(result) = loader.poll(&mut assets) {
                return result;
            }
            // wall-clock: hang guard for the native file worker.
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    assert_eq!(next()?.rgba16f[0], f16::ONE.to_bits());
    write(2, "0 0")?;
    assert!(next().is_err());
    write(3, &"0 1 0\n".repeat(8))?;
    assert_eq!(next()?.rgba16f[1], f16::ONE.to_bits());
    std::fs::remove_file(path)?;
    Ok(())
}
