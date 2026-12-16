//! Browser integration test. Build this target once per backend with wasm-bindgen,
//! call render() from each module in the same page, then compare the two arrays.
#![cfg(target_arch = "wasm32")]

use amper_assets::Assets;
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, Lighting, Look, ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays,
    primitives,
    shader_graph::{Graph, Node, Op, ParameterValue},
    wgpu::*,
};
use glam::{Affine3A, Vec3, camera::rh};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

const SIDE: u32 = 256;

// Copy synchronously at present time, before the browser clears the drawing buffer.
// Canvas2D normalizes the channel order and origin of the two presentation formats.
#[wasm_bindgen(inline_js = "
export function pixels(canvas) {
    const copy = document.createElement('canvas');
    copy.width = canvas.width;
    copy.height = canvas.height;
    const ctx = copy.getContext('2d');
    ctx.drawImage(canvas, 0, 0);
    return new Uint8Array(ctx.getImageData(0, 0, copy.width, copy.height).data.buffer);
}
")]
extern "C" {
    fn pixels(canvas: &HtmlCanvasElement) -> Vec<u8>;
}

#[wasm_bindgen]
pub async fn render(canvas: HtmlCanvasElement, mode: u8) -> Result<Vec<u8>, JsValue> {
    draw(canvas, mode)
        .await
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

async fn draw(canvas: HtmlCanvasElement, mode: u8) -> Result<Vec<u8>, Error> {
    let staged = mode != 0;
    let pair = mode == 2;
    let mut graph: Graph =
        serde_json::from_str(include_str!("../../../examples/editor/opal.shader.json"))?;
    let ball = ModelId(100);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Mobile;
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.set_lighting(&Lighting {
        ambient: [0.5; 3],
        sun_intensity: 0.8,
        ..Default::default()
    });
    setup.register_model(ball, primitives::sphere(64, 32));
    let mut scene = Scene::default();
    let transform = Affine3A::from_translation(Vec3::NEG_Y * 0.5);
    if staged {
        // Keep the original Opal colour network and add a named teal map,
        // a shifted silhouette and an interpolated light multiplier.
        for (id, op, inputs, name) in [
            (8, Op::VectorParameter, vec![], "Shift"),
            (9, Op::ScalarParameter, vec![], "Gain"),
            (10, Op::Vertex, vec![Some(8), None, None], ""),
            (11, Op::Varying, vec![Some(17)], "GainVarying"),
            (15, Op::Position, vec![], ""),
            (16, Op::SplitX, vec![Some(15)], ""),
            (17, Op::Add, vec![Some(16), Some(9)], ""),
            (18, Op::Multiply, vec![Some(11), Some(13)], ""),
            (12, Op::Light, vec![Some(11), Some(11)], ""),
            (13, Op::Texture, vec![None], "teal.png"),
            (14, Op::Multiply, vec![Some(6), Some(13)], ""),
        ] {
            let mut n = Node::new(op, [0; 2]);
            n.name = name.into();
            n.inputs = inputs;
            graph.nodes.insert(id, n);
        }
        graph.nodes.get_mut(&7).unwrap().inputs[0] = Some(14);
        graph.nodes.get_mut(&7).unwrap().inputs[4] = Some(18);
        if pair {
            for (id, op, inputs, name) in [
                (19, Op::Normal, vec![], ""),
                (20, Op::Uv, vec![], ""),
                (21, Op::BoolParameter, vec![], "Bright"),
                (22, Op::FragmentVarying, vec![Some(21)], "Enable:float"),
                (23, Op::LightDiffuse, vec![], ""),
                (24, Op::Multiply, vec![Some(23), Some(22)], ""),
                (25, Op::PerLight, vec![Some(24), None], ""),
                (26, Op::Multiply, vec![Some(18), Some(21)], ""),
            ] {
                let mut n = Node::new(op, [0; 2]);
                n.inputs = inputs;
                n.name = name.into();
                graph.nodes.insert(id, n);
            }
            graph.nodes.get_mut(&10).unwrap().inputs = vec![Some(8), Some(19), Some(20)];
            graph.nodes.get_mut(&7).unwrap().inputs[4] = Some(26);
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()?
            .write_image_data(&[40, 245, 215, 255])?;
        setup.set_material_module(ball, graph.material_with(|_, _| Ok(png.clone()))?);
        if pair {
            for (x, enabled) in [(-0.29, false), (0.29, true)] {
                let payload = graph
                    .parameters(&[
                        ("Bright", ParameterValue::Bool(enabled)),
                        ("Gain", ParameterValue::Scalar(0.85)),
                        ("Shift", ParameterValue::Vector([0.; 3])),
                    ])?
                    .payload(&mut scene)?;
                let placement = Affine3A::from_translation(Vec3::X * x)
                    * Affine3A::from_scale(Vec3::splat(0.54))
                    * transform;
                scene.mesh_with_payload(
                    ball,
                    amper_render::Lod::Lod0,
                    placement,
                    &Look::default(),
                    payload,
                );
            }
        } else {
            let payload = graph
                .parameters(&[
                    ("Shift", ParameterValue::Vector([0.06, 0., 0.])),
                    ("Gain", ParameterValue::Scalar(0.7)),
                ])?
                .payload(&mut scene)?;
            scene.mesh_with_payload(
                ball,
                amper_render::Lod::Lod0,
                transform,
                &Look::default(),
                payload,
            );
        }
    } else {
        setup.set_material_module(ball, graph.material()?);
        scene.mesh(ball, transform, &Look::default());
    }
    canvas.set_width(SIDE);
    canvas.set_height(SIDE);
    let gl = cfg!(feature = "webgl2");
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = if gl {
        Backends::GL
    } else {
        Backends::BROWSER_WEBGPU
    };
    let instance = Instance::new(desc);
    let surface = instance.create_surface(SurfaceTarget::Canvas(canvas.clone()))?;
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await?;
    let expected = if gl {
        Backend::Gl
    } else {
        Backend::BrowserWebGpu
    };
    if adapter.get_info().backend != expected {
        return Err(format!(
            "expected {expected:?}, got {:?}",
            adapter.get_info().backend
        )
        .into());
    }
    let mut config = surface
        .get_default_config(&adapter, SIDE, SIDE)
        .ok_or("no canvas configuration")?;
    config.format = surface
        .get_capabilities(&adapter)
        .formats
        .into_iter()
        .find(|f| !f.is_srgb())
        .ok_or("no linear canvas format")?;
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            required_limits: if gl {
                Limits::downlevel_webgl2_defaults()
            } else {
                Limits::default()
            },
            ..Default::default()
        })
        .await?;
    surface.configure(&device, &config);
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, config.format, setup.preset, &setup)?;
    let eye = Vec3::Z * 3.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
    let projection = rh::proj::directx::orthographic(-0.6, 0.6, -0.6, 0.6, 1., 12.);
    let image = match surface.get_current_texture() {
        CurrentSurfaceTexture::Success(t) | CurrentSurfaceTexture::Suboptimal(t) => t,
        _ => return Err("canvas unavailable".into()),
    };
    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
    renderer.encode(
        &gpu,
        &mut encoder,
        &image.texture.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: Default::default(),
            size: [SIDE; 2],
            scene: &scene,
            palettes: &PaletteArena::new(0, 0),
            view_projection: projection * view,
            view: Some(view),
            eye: Some(eye),
            render_scale: 1.,
        },
        &Assets::default(),
        SceneOverlays::default(),
    )?;
    queue.submit([encoder.finish()]);
    queue.present(image);
    let image = pixels(&canvas);
    if pair {
        let green = |x: usize| image[(128 * 256 + x) * 4 + 1];
        if green(190) < green(66).saturating_add(25) || green(128) > 10 {
            return Err(format!(
                "Expected two distinct instance payloads on {expected:?}: {:?}",
                [66, 128, 190].map(green)
            )
            .into());
        }
    } else if staged {
        // A 0.06 world offset in a 1.2-wide frustum moves the silhouette
        // 12.8 pixels. Check both its edges and the varying across the sphere.
        let row = &image[128 * 256 * 4..129 * 256 * 4];
        let probe = |x: usize| &row[x * 4..x * 4 + 3];
        if probe(28)[1] > 10
            || probe(241)[1] < 50
            || probe(201)[1] < probe(81)[1].saturating_add(8)
            || probe(141)[1] < probe(141)[0].saturating_add(50)
        {
            return Err(format!(
                "Invalid staged silhouette or gradient on {expected:?}: {:?}",
                [28, 81, 141, 201, 241].map(probe)
            )
            .into());
        }
    }
    Ok(image)
}

#[wasm_bindgen]
pub fn compare(webgpu: &[u8], webgl2: &[u8]) -> Result<String, JsValue> {
    let count = (SIDE * SIDE) as usize;
    for (backend, image) in [("WebGPU", webgpu), ("WebGL2", webgl2)] {
        if image.len() != count * 4 {
            return Err(format!("{backend}: invalid RGBA length {}", image.len()).into());
        }
        // The sphere covers about 55% of the frame. Reject matching clears,
        // white fallback materials and uniform fills before measuring drift.
        let opal = image
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255 && p[1].min(p[2]).saturating_sub(p[0]) > 12)
            .count();
        if !(count / 5..=count * 3 / 5).contains(&opal) {
            return Err(format!("{backend}: unexpected Opal coverage {opal}/{count}").into());
        }
    }
    let mut total = 0_u64;
    let mut outliers = 0;
    for (a, b) in webgpu
        .as_chunks::<4>()
        .0
        .iter()
        .zip(webgl2.as_chunks::<4>().0.iter())
    {
        let delta = [0, 1, 2].map(|i| a[i].abs_diff(b[i]));
        total += delta.iter().copied().map(u64::from).sum::<u64>();
        outliers += usize::from(delta.iter().any(|&d| d > 16));
    }
    // Permit isolated silhouette and noise differences, but bound both
    // widespread subtle shifts and localized large errors in 8-bit RGB.
    let mean = total as f64 / (3 * count) as f64;
    let report = format!(
        "Opal RGB mean absolute error {mean:.3}/255 (limit 2), {outliers}/{count} pixels exceed 16 (limit 1%)"
    );
    if mean > 2. || outliers * 100 > count {
        return Err(report.into());
    }
    Ok(report)
}
