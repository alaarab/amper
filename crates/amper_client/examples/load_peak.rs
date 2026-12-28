//! Run `load_peak --make model.apak` once, then start a fresh process for
//! `load_peak --empty`, `load_peak model.apak` or `load_peak --whole model.apak`.
//! Output is case, peak KiB, final KiB, initial KiB, frames and longest frame in ms.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("load_peak needs Linux process memory counters");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), amper_client::Error> {
    bench::run()
}

#[cfg(target_os = "linux")]
mod bench {
    use amper_client::{
        DataPath, Error,
        app::{Game, PresentCx, SimCx, UiCx},
        assets::{self, Material, Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap},
        glam::{Affine3A, Vec3, camera::rh},
        headless::{Gpu, Headless, HeadlessConfig},
        render::{Look, ModelId, primitives, wgpu},
        render_status::RenderStatus,
    };
    use std::{
        fs,
        time::{Duration, Instant},
    };

    const EDGE: u32 = 2048;
    const MAPS: u32 = 20;
    const FRAME: Duration = Duration::from_micros(16_667);

    fn texture(index: u32) -> Result<Texture, Error> {
        let format = TextureFormat::Bc7Srgb;
        let mut seed = u64::from(index) + 1;
        let mut mips = Vec::new();
        for level in 0..=EDGE.ilog2() {
            let edge = EDGE >> level;
            let mut bytes = vec![0; format.byte_len(edge, edge)?];
            // Four noisy strips to one flat strip leave about 90 MB of packed maps.
            for (i, block) in bytes.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                if i / 64 % 5 != 4 {
                    for word in block.as_chunks_mut::<8>().0 {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        word.copy_from_slice(&seed.to_le_bytes());
                    }
                }
                // The low seven bits select BC7 mode 6. All remaining bits are data.
                block[0] = (block[0] & 0x80) | 0x40;
            }
            mips.push(Mip {
                width: edge,
                height: edge,
                bytes,
            });
        }
        Ok(Texture {
            name: format!("map_{index}"),
            usage: TextureUsage::Color,
            format,
            mips,
        })
    }

    fn make(path: &str) -> Result<(), Error> {
        // Each part has 151² vertices of 32 bytes and 150² × 6 indices of two bytes.
        let mut model = primitives::sphere(150, 150);
        let part = model.meshes[0].primitives.remove(0);
        for index in 0..MAPS {
            let mut primitive = part.clone();
            primitive.material = Some(index);
            model.meshes[0].primitives.push(primitive);
            model.textures.push(texture(index)?);
            model.materials.push(Material {
                name: format!("material_{index}"),
                base_color_texture: Some(TextureRef {
                    texture: index,
                    uv_set: 0,
                    wrap: [Wrap::Repeat; 2],
                    min_filter: None,
                    mag_filter: None,
                }),
                ..Default::default()
            });
        }
        fs::write(
            path,
            assets::write_zpak(&model, EDGE, &assets::RustBlockEncoder)?,
        )?;
        Ok(())
    }

    #[derive(Default)]
    struct Load {
        path: Option<DataPath>,
        model: Option<ModelId>,
        error: Option<Error>,
        render: Option<RenderStatus>,
    }

    impl Game for Load {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            // Check the shared status after the draw without taking an extra frame.
            self.render.get_or_insert_with(|| cx.render.clone());
            cx.camera.set_matrices(
                rh::view::look_at_mat4(Vec3::new(0., 1., 3.), Vec3::ZERO, Vec3::Y),
                rh::proj::directx::perspective(0.9, 16. / 9., 0.1, 100.),
            );
            if let Some(path) = self.path.take() {
                match cx.assets.request_path(path, None, false) {
                    Ok(id) => self.model = Some(id),
                    Err(error) => self.error = Some(error),
                }
            }
            if let Some(id) = self.model
                && cx.assets.model_complete(id)
            {
                cx.scene.mesh(id, Affine3A::IDENTITY, &Look::default());
            }
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    fn memory() -> Result<(u64, u64), Error> {
        let status = fs::read_to_string("/proc/self/status")?;
        let kib = |key: &str| -> Result<u64, Error> {
            let value = status
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|s| s.split_whitespace().next())
                .ok_or_else(|| format!("missing {key} in process status"))?;
            Ok(value.parse()?)
        };
        Ok((kib("VmHWM:")?, kib("VmRSS:")?))
    }

    /// The largest resident mappings by name, to see what the process holds.
    fn detail() -> Result<(), Error> {
        let maps = fs::read_to_string("/proc/self/smaps")?;
        let mut sums = std::collections::BTreeMap::<String, u64>::new();
        let mut name = String::new();
        for line in maps.lines() {
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            if !first.ends_with(':') {
                // Range, rights, offset, device and inode stand before the name.
                let rights = words.next().unwrap_or_default();
                let path = line
                    .split_whitespace()
                    .skip(5)
                    .collect::<Vec<_>>()
                    .join(" ");
                name = format!(
                    "{rights} {}",
                    if path.is_empty() { "anonymous" } else { &path }
                );
            } else if first == "Rss:" {
                let kib: u64 = words.next().unwrap_or("0").parse()?;
                *sums.entry(name.clone()).or_default() += kib;
            }
        }
        let mut sums: Vec<_> = sums.into_iter().collect();
        sums.sort_by_key(|(_, kib)| std::cmp::Reverse(*kib));
        for (name, kib) in sums.iter().take(14) {
            eprintln!("{kib:>9} KiB {name}");
        }
        Ok(())
    }

    fn measure(case: &str, path: Option<&str>) -> Result<(), Error> {
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Lavapipe,
                size: [320, 180],
                ..Default::default()
            },
            |cx| {
                cx.render.prewarm(&[]);
                Ok(Load::default())
            },
        )?;
        let info = client.adapter_info().ok_or("no adapter")?;
        if info.backend != wgpu::Backend::Vulkan
            || info.device_type != wgpu::DeviceType::Cpu
            || !info.name.to_ascii_lowercase().contains("llvmpipe")
        {
            return Err(format!("expected software Vulkan, got {info:?}").into());
        }

        for _ in 0..5 {
            client.try_step()?;
            client.wait_gpu()?;
        }
        let render = client
            .game()
            .render
            .clone()
            .ok_or("no presentation frame")?;
        if case == "budget" {
            render.set_upload_budget(8 * 1024 * 1024);
        }
        let (_, before) = memory()?;
        client.game().path = path.map(DataPath::new);
        let mut longest = Duration::ZERO;
        for frames in 1..=3600 {
            #[expect(clippy::disallowed_methods, reason = "measure frame time")]
            let started = Instant::now();
            client.try_step()?;
            longest = longest.max(started.elapsed());
            // Drain submissions between frames, outside the frame thread timing.
            client.wait_gpu()?;
            let game = client.game();
            if let Some(error) = game.error.take() {
                return Err(error);
            }
            if let Some(id) = game.model {
                if let Some(error) = client.assets().error(id) {
                    return Err(error.to_owned().into());
                }
                if let Some(error) = render.upload_error(client.assets(), id) {
                    return Err(error.into());
                }
                if !render.uploaded(client.assets(), id) {
                    std::thread::sleep(FRAME.saturating_sub(started.elapsed()));
                    continue;
                }
            } else if path.is_some() {
                return Err("model was never requested".into());
            }
            let (peak, end) = memory()?;
            let ms = longest.as_secs_f64() * 1000.;
            println!("{case},{peak},{end},{before},{frames},{ms:.3}");
            if std::env::var_os("LOAD_PEAK_DETAIL").is_some() {
                detail()?;
                eprintln!("{:#?}", render.pipeline_stats());
            }
            return Ok(());
        }
        Err("timed out after 3600 frames, model was never uploaded".into())
    }

    pub fn run() -> Result<(), Error> {
        let args: Vec<_> = std::env::args().skip(1).collect();
        match args.as_slice() {
            [flag, path] if flag == "--make" => make(path),
            [flag] if flag == "--empty" => measure("empty", None),
            [flag, path] if flag == "--whole" => measure("whole", Some(path)),
            [path] if !path.starts_with('-') => measure("budget", Some(path)),
            _ => Err("usage: load_peak --make FILE | --empty | [--whole] FILE".into()),
        }
    }

    #[test]
    fn packed_map_keeps_all_bc7_levels_and_substantial_data() -> Result<(), Error> {
        let map = texture(0)?;
        let bytes = assets::encode_texture(&map, EDGE, &assets::RustBlockEncoder)?;
        assert!(bytes.len() > 4 * 1024 * 1024);
        let decoded = Texture::from_bytes(map.name, map.usage, &bytes)?;
        assert_eq!(decoded.format, TextureFormat::Bc7Srgb);
        assert_eq!(decoded.mips.len(), 12);
        for (level, mip) in decoded.mips.iter().enumerate() {
            let edge = EDGE >> level;
            assert_eq!((mip.width, mip.height), (edge, edge));
            assert_eq!(mip.bytes.len(), decoded.format.byte_len(edge, edge)?);
        }
        Ok(())
    }
}
