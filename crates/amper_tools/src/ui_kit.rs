//! UI fixture rendering and measurement through the golden adapter.

use amper_client::{
    DataPath, Error,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Mat4, Vec2, Vec3},
    headless::{Gpu, Headless, HeadlessConfig},
    ui::{
        Bar, BarOptions, Draw2d, Kind, Marker, Model, NodeView, Number, NumberOptions, Quad,
        SlotId, Widget,
    },
};
use amper_tools::{
    golden::{GoldenGame, SceneManifest},
    netsim::allocations::CountingAllocator,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

/// Render a UI fixture or benchmark its manifest with `--bench`.
///
/// # Errors
///
/// Reports argument, fixture, rendering and benchmark setup errors.
///
/// # Panics
///
/// Panics if a headless frame fails during the benchmark.
pub fn run(args: &[String]) -> Result<(), String> {
    if let [mode, manifest] = args
        && mode == "--bench"
    {
        return bench(Path::new(manifest)).map_err(|error| error.to_string());
    }
    amper_tools::golden::render_command(&Adapter, args.iter().map(OsString::from))
        .map_err(|error| error.to_string())
}

struct Adapter;

#[derive(Deserialize)]
struct Fixture {
    model: Map<String, Value>,
    item_fields: BTreeMap<String, BTreeMap<String, Kind>>,
    fonts: Vec<PathBuf>,
    strings: PathBuf,
    screen: PathBuf,
    images: BTreeMap<String, PathBuf>,
    widgets: BTreeMap<String, Rectangles>,
    clear: [f64; 4],
    number_family: String,
    plates: Vec<Plate>,
    numbers: Vec<FixtureNumber>,
    markers: Vec<FixtureMarker>,
    bench: Option<BenchInput>,
}

#[derive(Deserialize)]
struct Plate {
    at: Vec3,
    health: u32,
    max: u32,
    trail: f32,
    #[serde(alias = "shield")]
    overlay: f32,
    colour: [f32; 3],
    segments: u16,
    avoid_overlap: bool,
}

#[derive(Deserialize)]
struct FixtureNumber {
    at: Vec3,
    value: i64,
    color: [f32; 3],
    scale: f32,
    age: Option<f32>,
    opacity: f32,
    #[serde(default)]
    plus: bool,
}

#[derive(Deserialize)]
struct FixtureMarker {
    at: Vec3,
    style: String,
    color: [f32; 3],
    size: f32,
}

#[derive(Deserialize)]
struct BenchInput {
    slot: String,
    minutes: u32,
}

impl GoldenGame for Adapter {
    type Game = Hud;

    fn load(&self, _: &SceneManifest, journal: &Path, cx: &mut InitCx<'_>) -> Result<Hud, Error> {
        let root = journal.parent().ok_or("UI fixture has no directory")?;
        let fixture: Fixture = DataPath::new(journal).json()?;
        let ui = &mut cx.ui;
        apply_model(ui.model(), &fixture.model)?;
        for (list, fields) in fixture.item_fields {
            for (field, kind) in fields {
                ui.declare_item_field(&list, &field, kind);
            }
        }
        for (name, widget) in fixture.widgets {
            ui.register_widget(&name, Box::new(widget));
        }
        for path in fixture.fonts {
            ui.load_font(&DataPath::new(root.join(path)))?;
        }
        // No marker style is built in, so the fixture registers the one its data names.
        let style =
            ui.world()
                .register_label_style("numbers", &fixture.number_family, 42, [1.0; 4]);
        ui.world().set_number_style(style);
        ui.screen_assets()
            .load_strings(&DataPath::new(root.join(fixture.strings)))?;
        let screen = ui.load_screen(&DataPath::new(root.join(fixture.screen)))?;
        ui.push(screen);
        for (name, path) in fixture.images {
            let path = DataPath::new(root.join(path));
            let image = amper_assets::Texture::from_png(
                name,
                amper_assets::TextureUsage::Color,
                &path.read()?,
            )?;
            let mip = &image.mips[0];
            ui.register_image(&image.name, [mip.width, mip.height], &mip.bytes)?;
        }
        cx.render.set_clear_color(fixture.clear);
        Ok(Hud {
            plates: fixture.plates,
            numbers: fixture.numbers,
            markers: fixture
                .markers
                .into_iter()
                .map(|marker| {
                    let style = ui
                        .world()
                        .marker_style(&marker.style)
                        .ok_or_else(|| format!("unknown marker style {}", marker.style))?;
                    Ok::<_, Error>((
                        marker.at,
                        Marker {
                            style,
                            color: marker.color,
                            size: marker.size,
                        },
                    ))
                })
                .collect::<Result<_, _>>()?,
            timer: fixture
                .bench
                .map(|bench| (ui.model().declare(&bench.slot, Kind::Text), bench.minutes)),
            bench: None,
        })
    }
}

struct Hud {
    plates: Vec<Plate>,
    numbers: Vec<FixtureNumber>,
    markers: Vec<(Vec3, Marker)>,
    timer: Option<(SlotId, u32)>,
    bench: Option<Bench>,
}

impl Game for Hud {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        for plate in &self.plates {
            cx.world_ui.bar_with(
                plate.at,
                &Bar {
                    fill: plate.health as f32 / plate.max.max(1) as f32,
                    trail: plate.trail,
                    overlay: plate.overlay,
                    color: plate.colour,
                },
                BarOptions {
                    segments: plate.segments,
                    avoid_overlap: plate.avoid_overlap,
                    current_max: Some((plate.health, plate.max)),
                    ..BarOptions::default()
                },
            );
        }
        for number in &self.numbers {
            cx.world_ui.number_with(
                number.at,
                &Number {
                    value: number.value,
                    color: number.color,
                    scale: number.scale,
                },
                NumberOptions {
                    age: number.age,
                    opacity: number.opacity,
                    plus: number.plus,
                    ..NumberOptions::default()
                },
            );
        }
        for (at, marker) in &self.markers {
            cx.world_ui.marker(*at, marker);
        }
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let Some(bench) = &mut self.bench else {
            return;
        };
        let seconds = cx.time.index % 60;
        let timed = cx.time.index >= 300;
        if timed {
            CountingAllocator::begin();
        }
        if let Some((slot, minutes)) = self.timer {
            cx.ui
                .model()
                .set_fmt(slot, format_args!("{minutes}:{seconds:02}"));
        }
        cx.ui.compose(bench.size, Mat4::IDENTITY);
        if timed {
            bench.allocations += CountingAllocator::end();
            let stats = cx.ui.stats();
            bench.times.push(stats.cpu);
            bench.quads = bench.quads.max(stats.quads);
            bench.draws = bench.draws.max(stats.draws);
        }
    }
}

struct Bench {
    size: [u32; 2],
    allocations: u64,
    times: Vec<Duration>,
    quads: usize,
    draws: usize,
}

fn bench(manifest: &Path) -> Result<(), Error> {
    let scene: SceneManifest = DataPath::new(manifest).json()?;
    let journal = manifest
        .parent()
        .ok_or("manifest has no parent")?
        .join(&scene.journal);
    let config = HeadlessConfig {
        size: scene.resolution,
        gpu: Gpu::None,
        ..Default::default()
    };
    let mut headless = Headless::new(config, |cx| Adapter.load(&scene, &journal, cx))?;
    headless.game().bench = Some(Bench {
        size: scene.resolution,
        allocations: 0,
        times: Vec::with_capacity(3000),
        quads: 0,
        draws: 0,
    });
    headless.step(3300);
    let mut bench = headless.game().bench.take().unwrap();
    bench.times.sort_unstable();
    let n = bench.times.len();
    let micros = |index: usize| bench.times[index].as_secs_f64() * 1e6;
    println!(
        "{}: {n} frames, {} quads, {} draws, {} allocations, {:.2} µs median, {:.2} µs p95 UI composition",
        scene.id,
        bench.quads,
        bench.draws,
        bench.allocations,
        micros(n / 2),
        micros(n * 95 / 100)
    );
    if bench.allocations != 0 {
        return Err("HUD composition allocated after warm-up".into());
    }
    Ok(())
}

fn apply_model(model: &mut Model, values: &Map<String, Value>) -> Result<(), Error> {
    for (name, value) in values {
        match value {
            Value::Bool(v) => {
                let slot = model.declare(name, Kind::Bool);
                model.set_bool(slot, *v);
            }
            Value::Number(n) if n.is_i64() => {
                let slot = model.declare(name, Kind::Int);
                model.set_i64(slot, n.as_i64().unwrap());
            }
            Value::Number(n) => {
                let slot = model.declare(name, Kind::Float);
                model.set_f32(slot, n.as_f64().unwrap() as f32);
            }
            Value::String(v) => {
                let slot = model.declare(name, Kind::Text);
                model.set_text(slot, v);
            }
            Value::Array(rows) => {
                let list = model.declare(name, Kind::List);
                model.set_len(list, rows.len());
                for (index, row) in rows.iter().enumerate() {
                    let fields = row
                        .as_object()
                        .ok_or("HUD fixture list rows must be objects")?;
                    apply_model(&mut model.item(list, index), fields)?;
                }
            }
            _ => return Err(format!("unsupported HUD fixture value {name}").into()),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Rectangles {
    size: Vec2,
    quads: Vec<Rectangle>,
}

#[derive(Deserialize)]
struct Rectangle {
    at: Vec2,
    size: Vec2,
    color: [f32; 3],
}

impl Widget for Rectangles {
    fn measure(&self, _: &NodeView<'_>, available: Vec2) -> Vec2 {
        self.size.min(available)
    }

    fn draw(&self, node: &NodeView<'_>, _: &Model, draw: &mut Draw2d<'_>) {
        for quad in &self.quads {
            draw.quads.push(Quad {
                at: quad.at * node.size,
                size: quad.size * node.size,
                color: quad.color,
            });
        }
    }
}

#[test]
fn ui_atlas_usage() -> Result<(), Error> {
    struct Probe {
        hud: Hud,
        gl: bool,
        measured: bool,
    }
    impl Game for Probe {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            self.hud.present(cx);
        }
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            if let Some([glyphs, images]) = cx.ui.atlas_usage() {
                println!("glyphs {glyphs:?} images {images:?}");
                assert_ne!(glyphs.occupied[0], [0; 2]);
                assert_ne!(images.occupied[0], [0; 2]);
                let (layers, bytes) = if self.gl {
                    (2, 2_097_152)
                } else {
                    (1, 1_048_576)
                };
                assert_eq!(glyphs.layers, 2);
                assert_eq!(glyphs.bytes / (2 * 2048), 128);
                assert_eq!(glyphs.bytes, 524_288);
                assert_eq!(images.layers, layers);
                assert_eq!(images.bytes / (u64::from(layers) * 2048 * 4), 128);
                assert_eq!(images.bytes, bytes);
                self.measured = true;
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/ui-kit");
    for id in ["hud-1280x800", "hud-1920x1080"] {
        let scene: SceneManifest = DataPath::new(root.join(format!("{id}.scene.json"))).json()?;
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Any,
                size: scene.resolution,
                ..Default::default()
            },
            |cx| {
                Ok(Probe {
                    hud: Adapter.load(&scene, &root.join(&scene.journal), cx)?,
                    gl: false,
                    measured: false,
                })
            },
        )?;
        println!("{id}");
        client.game().gl =
            client.adapter_info().unwrap().backend == amper_client::render::wgpu::Backend::Gl;
        client.try_step()?;
        client.try_step()?;
        assert!(client.game().measured);
    }
    Ok(())
}
