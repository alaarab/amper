use super::*;
pub const WARMUP: u32 = 24;

pub struct Options {
    pub study: Study,
    pub gi: bool,
    pub preset: Preset,
    pub frames: Option<u32>,
    #[cfg(not(target_arch = "wasm32"))]
    pub image: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    json: Option<String>,
}

pub fn options() -> Result<Options, Error> {
    #[cfg(not(target_arch = "wasm32"))]
    let mut args = std::env::args().skip(1);
    #[cfg(target_arch = "wasm32")]
    let mut args = {
        let query = web_sys::UrlSearchParams::new_with_str(
            &web_sys::window().unwrap().location().search().unwrap(),
        )
        .unwrap();
        let mut values = vec![query.get("scene").unwrap_or("materials".into())];
        for key in ["preset", "frames"] {
            if let Some(value) = query.get(key) {
                values.extend([format!("--{key}"), value]);
            }
        }
        if query.has("no-gi") {
            values.push("--no-gi".into());
        }
        values.into_iter()
    };
    let study = match args.next().as_deref() {
        Some("materials") | None => Study::Materials,
        Some("gallery") => Study::Gallery,
        Some("valley") => Study::Valley,
        _ => return Err("expected materials, gallery or valley".into()),
    };
    let mut opt = Options {
        study,
        gi: true,
        preset: Preset::High,
        frames: None,
        #[cfg(not(target_arch = "wasm32"))]
        image: None,
        #[cfg(not(target_arch = "wasm32"))]
        json: None,
    };
    while let Some(key) = args.next() {
        if key == "--no-gi" {
            opt.gi = false;
            continue;
        }
        let value = args.next().ok_or("missing option value")?;
        match key.as_str() {
            "--preset" => {
                opt.preset = match value.as_str() {
                    "high" => Preset::High,
                    "medium" => Preset::Medium,
                    "low" => Preset::Mobile,
                    _ => return Err("expected high, medium or low".into()),
                }
            }
            "--frames" => {
                opt.frames = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|v| (1..=30000).contains(v))
                        .ok_or("expected 1..30000 frames")?,
                )
            }
            #[cfg(not(target_arch = "wasm32"))]
            "--screenshot" => opt.image = Some(value),
            #[cfg(not(target_arch = "wasm32"))]
            "--json" => opt.json = Some(value),
            _ => return Err(format!("unknown option {key}").into()),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if opt.json.is_some() && opt.frames.is_none() {
        return Err("--json needs --frames".into());
    }
    Ok(opt)
}

#[derive(Default)]
pub struct Samples {
    times: Vec<f64>,
    draws: Vec<usize>,
    #[cfg(target_arch = "wasm32")]
    last: Option<web_time::Instant>,
    #[cfg(target_arch = "wasm32")]
    start: Option<([u32; 2], Option<Preset>)>,
}

impl Samples {
    fn report(
        &mut self,
        study: Study,
        preset: Option<Preset>,
        memory: Option<u64>,
        backend: &str,
        size: [u32; 2],
    ) -> serde_json::Value {
        self.times.sort_by(f64::total_cmp);
        let n = self.times.len();
        let percentile = |p: usize| self.times[(n * p).div_ceil(100) - 1];
        serde_json::json!({"schema":1,"scene":format!("{study:?}"),"preset":preset.map(|p|format!("{p:?}")),
            "backend":backend,"camera_path_seconds":16,"simulation_seconds":n as f64/60.,"revision":option_env!("AMPER_REFERENCE_REV"),
            "timing": if cfg!(target_arch="wasm32"){"redraw"}else{"gpu_wait"},"size":size,"frames":n,"warmup":WARMUP,
            "frame_ms":{"p50":percentile(50),"p95":percentile(95),"p99":percentile(99)},
            "gpu_allocated_bytes":memory,"draws":{"mean":self.draws.iter().sum::<usize>() as f64/n as f64,
            "max":self.draws.iter().max()}})
    }

    #[cfg(target_arch = "wasm32")]
    pub fn record(&mut self, cx: &SimCx<'_>, tick: u32, n: u32, study: Study, size: [u32; 2]) {
        if tick < WARMUP {
            if let Some(output) = web_sys::window()
                .unwrap()
                .document()
                .unwrap()
                .get_element_by_id("result")
            {
                let _ = output.set_attribute("data-samples", &format!("warmup-{tick}"));
            }
            return;
        }
        if self.times.len() >= n as usize {
            return;
        }
        let Some(row) = cx.previous else {
            self.last = None;
            return;
        };
        let current = (size, cx.render.preset());
        if *self.start.get_or_insert(current) != current {
            if let Some(out) = web_sys::window()
                .unwrap()
                .document()
                .unwrap()
                .get_element_by_id("result")
            {
                out.set_text_content(Some("Size or preset changed. Reload to restart."));
            }
            self.times.resize(n as usize, 0.);
            return;
        }
        let now = web_time::Instant::now();
        if let Some(prev) = self.last.replace(now) {
            self.times.push((now - prev).as_secs_f64() * 1000.);
            self.draws.push(row.draws);
            if let Some(output) = web_sys::window()
                .unwrap()
                .document()
                .unwrap()
                .get_element_by_id("result")
            {
                let _ = output.set_attribute("data-samples", &self.times.len().to_string());
            }
        }
        if self.times.len() == n as usize {
            let backend = if cfg!(feature = "webgl2") {
                "webgl2"
            } else {
                "webgpu"
            };
            let value = self.report(study, cx.render.preset(), None, backend, size);
            let window = web_sys::window().unwrap();
            let doc = window.document().unwrap();
            doc.get_element_by_id("result")
                .unwrap()
                .set_text_content(Some(&value.to_string()));
            web_sys::console::log_1(&value.to_string().into());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run(opt: Options) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    let size = [1920, 1080];
    let mut app = Headless::new(
        HeadlessConfig {
            app: config(true),
            gpu: Gpu::Any,
            size,
            ..Default::default()
        },
        |cx| {
            let mut viewer = Viewer::new(cx, &opt)?;
            viewer.frames = Some(opt.frames.unwrap_or(1));
            Ok(viewer)
        },
    )?;
    for _ in 0..WARMUP {
        app.try_step()?;
    }
    app.wait_gpu()?;
    if let Some(path) = &opt.image {
        let image = app.try_screenshot()?;
        if image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[..3] == image.rgba[..3])
        {
            return Err("uniform reference capture after warmup".into());
        }
        image.save_png(path)?;
    }
    if let Some(n) = opt.frames {
        let mut samples = Samples::default();
        for _ in 0..n {
            let start = web_time::Instant::now();
            app.try_step()?;
            app.wait_gpu()?;
            samples.times.push(start.elapsed().as_secs_f64() * 1000.);
            samples.draws.push(app.frame_stats().draws);
        }
        if samples.draws.contains(&0) {
            return Err("reference frame submitted no draws".into());
        }
        let info = app.adapter_info().ok_or("no adapter")?;
        let mut report = samples.report(
            opt.study,
            app.game().effective,
            app.gpu_memory(0).map(|m| m.allocated_bytes),
            &format!("{:?}", info.backend).to_lowercase(),
            size,
        );
        report["adapter"] = info.name.into();
        report["requested_preset"] = match opt.preset {
            Preset::Mobile => "low",
            Preset::Medium => "medium",
            _ => "high",
        }
        .into();
        report["gi_requested"] = (opt.study == Study::Gallery && opt.gi).into();
        let text = serde_json::to_string_pretty(&report)?;
        if let Some(path) = opt.json {
            std::fs::write(path, &text)?;
        }
        println!("{text}");
    }
    Ok(())
}

#[test]
fn nearest_rank() {
    let mut s = Samples {
        times: (1..=100).rev().map(f64::from).collect(),
        draws: vec![3; 100],
        #[cfg(target_arch = "wasm32")]
        last: None,
        #[cfg(target_arch = "wasm32")]
        start: None,
    };
    let r = s.report(Study::Materials, None, None, "test", [1, 1]);
    assert_eq!(r["frame_ms"]["p95"], 95.);
    assert_eq!(r["simulation_seconds"], 100. / 60.);
    assert!(r["gpu_allocated_bytes"].is_null());
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl Options {
    pub fn test(study: Study) -> Self {
        Self {
            study,
            gi: true,
            preset: Preset::High,
            frames: Some(4),
            image: None,
            json: None,
        }
    }
}
