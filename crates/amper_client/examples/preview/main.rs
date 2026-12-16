#![allow(clippy::disallowed_methods)]

//! Shows a rotating mesh in a UI image backed by a render target.
//!
//! Load `?preview` in a browser. The panel is square for the first second and then
//! becomes wide; append `size=small` or `size=large` to pin one size for a screenshot.
//! The target clears transparent, so the main view's background shows between the mesh
//! and the rounded panel edges.

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, ShellCx, SimCx, UiCx},
    assets::{Bounds, Indices, Material, Mesh, Model, Primitive, Vertex},
    glam::{Affine3A, Mat4, Quat, Vec2Swizzles, Vec3, camera::rh},
    render::{Look, ModelId, Preset, TargetId, TargetView, wgpu::Color},
    shell::{ShellEvent, SurfaceStatus},
    ui::{LayerName, ScreenId},
};

const MESH: ModelId = ModelId(u32::MAX);
const TARGET: TargetId = TargetId(7);
const SMALL: [u32; 2] = [320, 320];
const LARGE: [u32; 2] = [460, 260];
const AT: [u32; 2] = [44, 44];

fn main() {
    app::run(
        AppConfig {
            title: "Amper Preview",
            settings_key: "amper-preview",
            ..AppConfig::default()
        },
        Preview::new,
    );
}

struct Preview {
    small: ScreenId,
    large: ScreenId,
    large_shown: bool,
    pin: Option<bool>,
    quit_on_present: bool,
}

fn quit_on_present() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var_os("AMPER_PREVIEW_QUIT_ON_PRESENT").is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

impl Preview {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.render.register_model(MESH, cube());
        cx.render.preset = Preset::Medium;
        cx.render.set_clear_color([0.13, 0.18, 0.24, 1.0]);
        cx.ui.register_target_image("preview", TARGET);
        let small = screen(cx, "preview-small", SMALL)?;
        let large = screen(cx, "preview-large", LARGE)?;
        cx.ui.push(small);
        Ok(Self {
            small,
            large,
            large_shown: false,
            pin: pinned_size(),
            quit_on_present: quit_on_present(),
        })
    }

    fn large(&self, now: f64) -> bool {
        self.pin.unwrap_or(now >= 1.0)
    }
}

impl Game for Preview {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let size = if self.large(cx.time.now) {
            LARGE
        } else {
            SMALL
        };
        let aspect = size[0] as f32 / size[1] as f32;
        let half_height = 1.35;
        let eye = Vec3::new(0.0, 0.7, 4.4);
        let rotation = Quat::from_rotation_y(cx.time.now as f32 * 0.9) * Quat::from_rotation_x(0.4);
        let transform =
            Affine3A::from_scale_rotation_translation(Vec3::splat(0.9), rotation, Vec3::ZERO);
        cx.render_target(
            TARGET,
            size,
            TargetView {
                view: rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y),
                projection: rh::proj::directx::orthographic(
                    -half_height * aspect,
                    half_height * aspect,
                    -half_height,
                    half_height,
                    0.1,
                    20.0,
                ),
                eye,
                clear: Color::TRANSPARENT,
                lighting: None,
            },
        )
        .mesh(MESH, transform, &Look::default());
    }

    fn shell_event(&mut self, event: &ShellEvent, cx: &mut ShellCx<'_>) {
        if self.quit_on_present && matches!(event, ShellEvent::Surface(SurfaceStatus::Presenting)) {
            cx.shell.quit = true;
        }
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let large = self.large(cx.time.now);
        if large != self.large_shown {
            cx.ui.pop(LayerName::Hud);
            cx.ui.push(if large { self.large } else { self.small });
            self.large_shown = large;
        }
    }
}

fn screen(cx: &mut InitCx<'_>, name: &str, size: [u32; 2]) -> Result<ScreenId, Error> {
    let [x, y] = AT;
    let [w, h] = size;
    let json = format!(
        r#"{{"screen":"{name}","layer":"hud","root":{{"box":{{"style":{{"size":["100%","100%"]}},"children":[
            {{"box":{{"style":{{"position":"absolute","left":{x},"top":{y},"size":[{w},{h}],
                "radius":28,"border":[0.35,0.75,0.95,1],"border_width":2}}}}}},
            {{"image":{{"image":"preview","style":{{"position":"absolute","left":{x},"top":{y},
                "size":[{w},{h}],"radius":28}}}}}}
        ]}}}}}}"#
    );
    cx.ui.load_screen(&DataPath::from_bytes(
        format!("preview/{name}.screen.json"),
        json.into_bytes(),
        0,
    ))
}

#[cfg(target_arch = "wasm32")]
fn pinned_size() -> Option<bool> {
    let search = web_sys::window()?.location().search().ok()?;
    match web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get("size")?
        .as_str()
    {
        "small" => Some(false),
        "large" => Some(true),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pinned_size() -> Option<bool> {
    None
}

fn cube() -> Model {
    const FACES: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [1.0, -1.0, -1.0],
                [-1.0, -1.0, -1.0],
                [-1.0, 1.0, -1.0],
                [1.0, 1.0, -1.0],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [
                [1.0, -1.0, 1.0],
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [1.0, 1.0, 1.0],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
            ],
        ),
    ];
    let corner_uv = [[0, 0], [65535, 0], [65535, 65535], [0, 65535]];
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (normal, corners) in FACES {
        let base = vertices.len() as u16;
        for (corner, uv) in corners.into_iter().zip(corner_uv) {
            vertices.push(vertex(
                Vec3::from_array(corner),
                Vec3::from_array(normal),
                uv,
            ));
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Model {
        meshes: vec![Mesh {
            name: "cube".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: Some(0),
                bounds: Bounds {
                    min: Vec3::splat(-1.0),
                    max: Vec3::splat(1.0),
                },
                vertices,
                indices: Indices::U16(indices),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: Vec::new(),
            }],
        }],
        materials: vec![Material {
            shading: Default::default(),
            name: "cube".into(),
            base_color: [0.95, 0.55, 0.2, 1.0],
            metallic: 0.1,
            roughness: 0.55,
            emissive: [0.0; 3],
            emissive_strength: 0.0,
            alpha: amper_client::assets::AlphaMode::Opaque,
            double_sided: true,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            lobes: Default::default(),
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
        }],
        ..Model::default()
    }
}

fn vertex(point: Vec3, normal: Vec3, uv: [u16; 2]) -> Vertex {
    let mut oct = normal.truncate() / normal.abs().element_sum();
    if normal.z < 0.0 {
        oct = (1.0 - oct.yx().abs()) * oct.signum();
    }
    Vertex {
        position: point.to_array(),
        normal: (oct * 32767.0).to_array().map(|v| v as i16),
        tangent: [32766, 0],
        uv,
        joints: [0; 4],
        weights: [0; 4],
    }
}
