//! The native browser uses a private headless scene so preview lights,
//! camera and materials never change the game. WebGL2 has no file dock.
use super::*;
use crate::{
    app::{Game, SimCx, UiCx},
    headless::{Gpu, Headless, HeadlessConfig},
};
use amper_assets::{Material, Shading};
use amper_render::{DirectionalLight, LightingFrame, Look, ModelId, Preset, primitives};
use glam::{Affine3A, camera::rh};
use std::sync::mpsc;

pub(super) const KEY: &str = "editor/browser/studio";
pub(super) const SIDE: u32 = 256;

#[derive(Clone, PartialEq)]
pub(super) struct Settings {
    pub material: Option<Material>,
    pub surface: Surface,
    pub revision: u64,
    pub shape: usize,
    pub light: usize,
    pub key: bool,
    pub fill: bool,
    pub bright: bool,
    pub preset: Preset,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            material: None,
            surface: Surface::default(),
            revision: 0,
            shape: 0,
            light: 0,
            key: true,
            fill: true,
            bright: false,
            preset: Preset::Medium,
        }
    }
}

pub(super) use amper_assets::material_file::{MAPS, Surface, material};
fn payload(m: &Material, s: &Settings) -> [[f32; 4]; 2] {
    use amper_assets::AlphaMode;
    let (mode, cutoff) = match m.alpha {
        AlphaMode::Opaque => (0, 0.),
        AlphaMode::Blend => (1, 0.),
        AlphaMode::Mask(t) => (2, t),
    };
    let bits = mode
        + 4 * u8::from(m.double_sided)
        + 8 * u8::from(m.shading == Shading::Pbr)
        + 16 * u8::from(s.bright);
    let [sx, sy] = s.surface.scale;
    let [x, y] = s.surface.offset;
    [
        [sx, sy, x, y],
        [bits as f32, cutoff, m.metallic, m.roughness],
    ]
}

struct Studio {
    orbit: Vec2,
    poses: Vec<Affine3A>,
    bounds: Vec<(Vec3, Vec3)>,
    settings: Settings,
    center: Vec3,
    radius: f32,
}
impl Game for Studio {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn ui(&mut self, _: &mut UiCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        let selected = if self.settings.material.is_some() {
            self.settings.shape
        } else {
            0
        };
        for (&pose, &(lo, hi)) in self.poses.iter().zip(&self.bounds[selected..]) {
            for x in [lo.x, hi.x] {
                for y in [lo.y, hi.y] {
                    for z in [lo.z, hi.z] {
                        let point = pose.transform_point3(Vec3::new(x, y, z));
                        min = min.min(point);
                        max = max.max(point);
                    }
                }
            }
        }
        self.center = (min + max) * 0.5;
        let extent = max - min;
        self.radius = 0.5
            * if self.settings.material.is_some() && self.settings.shape == 0 {
                extent.max_element()
            } else {
                extent.length()
            }
            .max(0.001);
        let direction = if self.settings.material.is_some() && selected == 2 {
            // Orbit through the edge to inspect back-face culling.
            Quat::from_rotation_y(self.orbit.x)
                * Quat::from_rotation_x(
                    -self.orbit.y.abs().clamp(0.15, 1.565).copysign(self.orbit.y),
                )
                * Vec3::Z
        } else {
            Quat::from_rotation_y(self.orbit.x) * Quat::from_rotation_x(-self.orbit.y) * Vec3::Z
        };
        let eye = self.center + direction * (self.radius * 6.5);
        cx.camera.set_matrices(
            rh::view::look_at_mat4(eye, self.center, Vec3::Y),
            rh::proj::directx::perspective(0.35, 1., self.radius * 0.5, self.radius * 10.),
        );
        let (sun, color) = match self.settings.light {
            0 => (Vec3::new(-0.6, 1., 0.9), [1., 0.97, 0.92]),
            1 => (Vec3::new(1., 0.35, 0.4), [1., 0.57, 0.28]),
            _ => (Vec3::new(0.6, 0.9, -1.), [0.55, 0.78, 1.]),
        };
        let mut sh = [Vec3::ZERO; 9];
        sh[0] = Vec3::new(0.14, 0.16, 0.19);
        sh[1] = Vec3::new(0.10, 0.12, 0.15);
        let tint = match self.settings.light {
            1 => Vec3::new(1., 0.66, 0.48),
            2 => Vec3::new(0.55, 0.8, 1.),
            _ => Vec3::ONE,
        };
        sh[0] *= tint;
        sh[1] *= tint;
        let mut additional = [DirectionalLight::default(); 4];
        if self.settings.fill {
            additional[0] = DirectionalLight {
                direction: Vec3::new(1., -0.55, -0.48).normalize(),
                color: Vec3::new(0.25, 0.35, 0.56) * tint,
            };
        }
        cx.scene.set_frame_inputs(amper_render::FrameInputs {
            lighting: Some(LightingFrame {
                sun: DirectionalLight {
                    direction: sun.normalize(),
                    color: if self.settings.key {
                        Vec3::from(color) * 1.6
                    } else {
                        Vec3::ZERO
                    },
                },
                additional,
                sh,
            }),
            ..Default::default()
        });
        if let Some(m) = &self.settings.material {
            cx.scene.mesh_with_payload(
                ModelId(selected as u32 + 1),
                amper_render::Lod::Lod0,
                Affine3A::IDENTITY,
                &Look::default(),
                payload(m, &self.settings),
            );
        } else {
            for (i, pose) in self.poses.iter().enumerate() {
                cx.scene
                    .mesh(ModelId(i as u32 + 1), *pose, &Look::default());
            }
        }
    }
}

// Use the stock BRDF and reflection probes, supplying editable factors as
// instance data. No pipeline, device or geometry changes during an edit.
fn blend(settings: &Settings) -> bool {
    settings
        .material
        .as_ref()
        .is_some_and(|m| m.alpha == amper_assets::AlphaMode::Blend)
}
fn live_material(blend: bool) -> amper_render::MaterialModule {
    let mut module = amper_render::MaterialModule::stock_opaque();
    if blend {
        module
            .passes
            .retain(|p| p.phase == amper_render::MaterialPhase::Opaque);
    }
    for pass in &mut module.passes {
        pass.cull = None;
        if pass.phase == amper_render::MaterialPhase::Opaque {
            pass.fragment = Some("studio_forward");
            pass.debug_terms = None;
            if blend {
                pass.phase = amper_render::MaterialPhase::Transparent;
                pass.blend = Some(amper_render::wgpu::BlendState::ALPHA_BLENDING);
            }
        }
    }
    module.source.to_mut().push_str(r#"
@fragment fn studio_forward(v:Fragment, @builtin(front_facing) front:bool) -> @location(0) vec4<f32> {
    return studio_light(v,front,false);
}
@fragment fn studio_diffusion(v:Fragment, @builtin(front_facing) front:bool) -> @location(0) vec4<f32> {
    return studio_light(v,front,true);
}
fn studio_light(v:Fragment,front:bool,diffuse_only:bool)->vec4<f32>{
    let uv=v.uv*v.payload_a.xy+v.payload_a.zw;
    let base=textureSample(base_map,surface_sampler,uv)*surface.color;
    let factors=vec3(v.payload_b.zw,surface.glow_ao.w);
    let mr=textureSample(mask_map,map_sampler,uv);
    let ao=mix(1.0,textureSample(occlusion_map,ao_sampler,uv).r,factors.b);
    let emission=textureSample(glow_map,glow_sampler,uv).rgb*surface.glow_ao.rgb;
    let flags=u32(v.payload_b.x);
    let alpha=base.a;
    let geometric=normalize(v.normal);
    let normal=textureSample(normal_map,surface_sampler,uv).xyz*2.0-1.0;
    let mapped=select(geometric,tangent_normal(v,geometric,normal,surface.params.y),surface.mode.z>0.0 && (flags&8u)!=0u);
    let n=select(-mapped,mapped,front);
    if (!front && (flags&4u)==0u) || ((flags&3u)==2u && alpha<v.payload_b.y) {discard;}
    let eye=normalize(frame.eye.xyz-v.world);
    let coat=coat_at(surface.coat,uv);
    let grain=surface.grain;
    let scatter=select(vec4(0.0),masked_scatter(vec4(base.rgb,alpha)),(flags&8u)!=0u);
    let b=material_brdf(v,select(-geometric,geometric,front),base.rgb,factors.x*mr.b,factors.y*mr.g,n,eye,coat,grain,scatter);
    let key = direct_brdf(b,frame.sun_direction.xyz,frame.sun_color.rgb);
    let fill = direct_brdf(b,frame.extra_direction[0].xyz,frame.extra_color[0].rgb);
    // The sign marks a linear preview, as opposed to the stock display transfer.
    if diffuse_only { return vec4(key.diffuse+fill.diffuse,-diffusion_depth(v)); }
    let env = environment_brdf(b,v.world,vec3<f32>(0.0));
    let pbr = key.diffuse + key.specular + fill.diffuse + fill.specular + env*ao;
    let diffuse = b.base * (sample_sh(n) + frame.sun_color.rgb * saturate(dot(n,frame.sun_direction.xyz))
        + frame.extra_color[0].rgb * saturate(dot(n,frame.extra_direction[0].xyz)));

    // The headless color attachment already encodes the linear result as sRGB.
    let color = select(diffuse,pbr+emission,(flags&8u)!=0u);
    return vec4(color,diffusion_alpha(select(1.0,alpha,(flags&3u)==1u),scatter));
}
"#);
    module
}

// A horizon and two tall softboxes in mip-major RGBA16F. Blend the
// windows into the room at rougher levels to soften reflected highlights.
fn environment() -> Result<amper_render::ReflectionProbe, crate::Error> {
    let bounds = amper_render::ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::splat(10000.),
        blend: 0.,
        resolution: 32,
    };
    let mut faces = Vec::new();
    for mip in 0..=5 {
        let size = 32 >> mip;
        for face in 0..6 {
            for y in 0..size {
                for x in 0..size {
                    let u = (x as f32 + 0.5) * 2. / size as f32 - 1.;
                    let v = (y as f32 + 0.5) * 2. / size as f32 - 1.;
                    let window =
                        matches!(face, 0 | 5) && (u + 0.24).abs() < 0.24 && (v + 0.26).abs() < 0.56;
                    let rgb: [u16; 3] = if window && mip < 4 {
                        [[0x4400, 0x4200, 0x4000, 0x3c00][mip]; 3]
                    } else if face == 2 || (face != 3 && v < -0.08) {
                        [0x3400, 0x3500, 0x3600]
                    } else if v < 0.12 && face != 3 {
                        [0x2800, 0x2900, 0x2a00]
                    } else {
                        [0x2580, 0x2400, 0x2400]
                    };
                    for channel in rgb.into_iter().chain([0x3c00]) {
                        faces.extend(channel.to_le_bytes());
                    }
                }
            }
        }
    }
    Ok(amper_render::ReflectionProbe::decode(
        &bounds.encode(&faces)?,
    )?)
}

pub(super) fn mesh_path(
    project: &Path,
    roots: &[PathBuf],
    e: &Entity,
) -> io::Result<Option<PathBuf>> {
    let Some(Value::Text(name) | Value::Asset { path: name, .. }) = e
        .components
        .get("Mesh")
        .and_then(|fields| fields.get("path"))
        .map(|f| &f.value)
    else {
        return Ok(None);
    };
    let path = project.join(name).canonicalize()?;
    if !roots.iter().any(|root| path.starts_with(root)) || !path.is_file() {
        return Err(io::Error::other("Mesh outside asset roots"));
    }
    Ok(Some(path))
}
pub(super) fn proxy() -> Model {
    let mut cube = primitives::cuboid();
    cube.materials = vec![Material {
        base_color: [0.12, 0.44, 0.66, 1.],
        shading: Shading::Pbr,
        metallic: 0.,
        roughness: 0.65,
        ..Default::default()
    }];
    cube.meshes[0].primitives[0].material = Some(0);
    cube
}

// Resolve only catalogue entries. Keep filtered preview mips for oblique views.
fn bind_maps(models: &mut [Model], maps: &[Option<PathBuf>; 8]) -> Result<(), crate::Error> {
    use amper_assets::{Texture, TextureFormat, TextureUsage::*};
    let mut material = Material {
        shading: Shading::Pbr,
        ..Default::default()
    };
    let load = |path: &Path, usage| -> Result<Texture, crate::Error> {
        let mut t =
            Texture::from_bytes(path.to_string_lossy().into_owned(), usage, &fs::read(path)?)?;
        let level = t
            .mips
            .iter()
            .position(|m| m.width.max(m.height) <= 512)
            .unwrap_or(t.mips.len() - 1);
        let mip = t.rgba8_mip(level)?.into_owned();
        t.format = if usage == Color {
            TextureFormat::Rgba8Srgb
        } else {
            TextureFormat::Rgba8
        };
        t.mips = vec![mip];
        t.generate_mips();
        Ok(t)
    };
    let textures = amper_assets::material_file::resolve(maps, &mut material, 0, load)?;
    for model in models {
        model.materials = vec![material.clone()];
        model.textures.clone_from(&textures);
        for mesh in &mut model.meshes {
            for primitive in &mut mesh.primitives {
                primitive.material = Some(0);
            }
        }
    }
    Ok(())
}

// Solid primitives are normally untextured. Give only the studio copies
// seam-aware UVs and tangents so normal maps follow the same coordinates.
fn shapes() -> Vec<Model> {
    const SIDES: u16 = 128;
    const RINGS: u16 = 96;
    let mut sphere = primitives::sphere(SIDES, RINGS);
    let mut cube = primitives::cuboid();
    let encode = |u: f32, v: f32| [u, v].map(|x| (x * 65535.).round() as u16);
    let tangent = |dir: Vec3| {
        let mut t = primitives::vertex(Vec3::ZERO, dir).normal;
        t[1] &= !1;
        t
    };
    for (index, vertex) in sphere.meshes[0].primitives[0]
        .vertices
        .iter_mut()
        .enumerate()
    {
        let stride = SIDES as usize + 1;
        let u = (index % stride) as f32 / SIDES as f32;
        let v = (index / stride) as f32 / RINGS as f32;
        let (sin, cos) = (u * std::f32::consts::TAU).sin_cos();
        vertex.uv = encode(u, 1. - v);
        vertex.tangent = tangent(Vec3::new(-sin, 0., cos));
    }
    for face in cube.meshes[0].primitives[0].vertices.as_chunks_mut::<4>().0 {
        let [a, b, c, _] = face.map(|v| Vec3::from_array(v.position));
        let normal = (b - a).cross(c - a).normalize();
        let u = if normal.y.abs() > 0.9 {
            Vec3::X
        } else {
            normal.cross(Vec3::Y).normalize()
        };
        let v = normal.cross(u);
        for vertex in face {
            let p = Vec3::from_array(vertex.position) - Vec3::Y * 0.5;
            vertex.uv = encode(0.5 + p.dot(u), 0.5 + p.dot(v));
            vertex.tangent = tangent(u);
        }
    }
    let mut plane = primitives::plane();
    for vertex in &mut plane.meshes[0].primitives[0].vertices {
        vertex.uv = encode(vertex.position[0] + 0.5, 0.5 - vertex.position[2]);
    }
    vec![sphere, cube, plane]
}

fn host(models: &[Model], settings: &Settings) -> Result<Headless<Studio>, crate::Error> {
    let models = if let Some(m) = &settings.material {
        let mut shapes = shapes();
        bind_maps(&mut shapes, &settings.surface.maps)?;
        for shape in &mut shapes {
            let dst = &mut shape.materials[0];
            dst.base_color = m.base_color;
            dst.emissive = m.emissive;
            dst.emissive_strength = m.emissive_strength;
            dst.occlusion_strength = m.occlusion_strength;
            dst.normal_scale = m.normal_scale;
            let packed = dst.lobes.packed_coat;
            dst.lobes = m.lobes;
            dst.lobes.packed_coat = packed;
        }
        shapes
    } else {
        models.to_vec()
    };
    let mut bounds = Vec::new();
    for model in &models {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        for mesh in &model.meshes {
            for part in &mesh.primitives {
                for vertex in &part.vertices {
                    let p = mesh.transform.transform_point3(vertex.position.into());
                    min = min.min(p);
                    max = max.max(p);
                }
            }
        }
        if !min.is_finite() || !max.is_finite() {
            return Err("No preview geometry".into());
        }
        bounds.push((min, max));
    }
    Headless::new(
        HeadlessConfig {
            size: [if settings.preset == Preset::Mobile {
                SIDE
            } else {
                SIDE * 2
            }; 2],
            gpu: Gpu::Any,
            ..Default::default()
        },
        |cx| {
            cx.render.preset = settings.preset;
            cx.render
                .set_clear_color(if blend(settings) && settings.bright {
                    [0.58, 0.61, 0.66, 1.]
                } else {
                    [0.022, 0.03, 0.05, 1.]
                });
            cx.render.pbr_probes[0] = Some(environment()?);
            for (i, model) in models.into_iter().enumerate() {
                let id = ModelId(i as u32 + 1);
                cx.render.register_model(id, model);
                if settings.material.is_some() {
                    cx.render
                        .set_material_module(id, live_material(blend(settings)));
                }
            }
            Ok(Studio {
                orbit: Vec2::ZERO,
                poses: vec![
                    Affine3A::IDENTITY;
                    if settings.material.is_some() {
                        1
                    } else {
                        bounds.len()
                    }
                ],
                bounds,
                settings: settings.clone(),
                center: Vec3::ZERO,
                radius: 1.,
            })
        },
    )
}

#[derive(Clone, PartialEq)]
pub(super) struct Request {
    pub settings: Settings,
    pub poses: Vec<Affine3A>,
    pub orbit: Vec2,
}

/// Keep one render in flight. The UI coalesces edits while it runs.
pub(super) struct Worker {
    send: mpsc::Sender<Request>,
    receive: mpsc::Receiver<io::Result<Vec<u8>>>,
    last: Option<Request>,
    busy: bool,
}
fn load_mesh(path: &Path) -> io::Result<Model> {
    decode_mesh(&fs::read(path)?)
}
pub(super) fn decode_mesh(bytes: &[u8]) -> io::Result<Model> {
    if bytes.starts_with(b"glTF") || bytes.starts_with(b"{") {
        amper_assets::import(bytes, None, |_| {
            Err("Preview requires embedded buffers".into())
        })
        .map_err(io::Error::other)
    } else {
        amper_assets::read_zpak(bytes).map_err(io::Error::other)
    }
}

impl Worker {
    /// Start a preview thread for the supplied mesh paths, using a proxy for missing entries.
    ///
    /// # Errors
    ///
    /// Reports failure to spawn the worker thread.
    pub fn new(paths: Vec<Option<PathBuf>>) -> io::Result<Self> {
        let (send, requests) = mpsc::channel::<Request>();
        let (results, receive) = mpsc::channel();
        std::thread::Builder::new()
            .name("asset preview".into())
            .spawn(move || {
                let models = match paths
                    .into_iter()
                    .map(|path| path.map_or_else(|| Ok(proxy()), |path| load_mesh(&path)))
                    .collect::<io::Result<Vec<_>>>()
                {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = requests.recv_timeout(std::time::Duration::from_secs(30));
                        let _ = results.send(Err(e));
                        return;
                    }
                };
                let mut cached = None;
                for request in requests {
                    let mut render = || -> Result<Vec<u8>, crate::Error> {
                        let key = (
                            request.settings.preset,
                            request.settings.surface.maps.clone(),
                            request.settings.revision,
                            blend(&request.settings),
                            request.settings.bright && blend(&request.settings),
                        );
                        if cached.as_ref().map(|(k, _)| k) != Some(&key) {
                            drop(cached.take());
                            cached = Some((key, host(&models, &request.settings)?));
                        }
                        let renderer = &mut cached.as_mut().unwrap().1;
                        if let Some(m) = &request.settings.material {
                            renderer.preview_layers(ModelId(request.settings.shape as u32 + 1), m);
                        }
                        renderer.game().settings = request.settings.clone();
                        renderer.game().poses.clone_from(&request.poses);
                        renderer.game().orbit = request.orbit;
                        renderer.try_step()?;
                        let mut pixels = renderer.try_screenshot()?.rgba;
                        if request.settings.bright {
                            let background: [u8; 4] = pixels[..4].try_into().unwrap();
                            for pixel in pixels.as_chunks_mut::<4>().0 {
                                if *pixel == background {
                                    *pixel = [200, 205, 212, 255];
                                }
                            }
                        }
                        if pixels.len() == (SIDE * SIDE * 4) as usize {
                            return Ok(pixels);
                        }
                        // Resolve four samples per dock pixel on medium and high.
                        let stride = SIDE as usize * 8;
                        let mut resolved = Vec::with_capacity(pixels.len() / 4);
                        for rows in pixels.chunks_exact(stride * 2) {
                            for x in (0..stride).step_by(8) {
                                for i in x..x + 4 {
                                    let sum = [i, i + 4, i + stride, i + stride + 4]
                                        .map(|j| u16::from(rows[j]))
                                        .into_iter()
                                        .sum::<u16>();
                                    resolved.push(((sum + 2) / 4) as u8);
                                }
                            }
                        }
                        Ok(resolved)
                    };
                    if results.send(render().map_err(io::Error::other)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            send,
            receive,
            last: None,
            busy: false,
        })
    }
    pub(super) fn shutdown(self) {
        drop(self.send);
        // At most one pending result precedes disconnection after GPU teardown.
        for _ in 0..2 {
            match self
                .receive
                .recv_timeout(std::time::Duration::from_secs(30))
            {
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    eprintln!("Timed out stopping the asset preview renderer");
                    return;
                }
            }
        }
    }
    /// Submit a changed request when idle and collect matching image bytes, optionally waiting up
    /// to 60 seconds.
    ///
    /// # Errors
    ///
    /// Reports channel failures, timeouts and preview rendering errors.
    pub fn poll(&mut self, request: Request, wait: bool) -> io::Result<Option<Vec<u8>>> {
        if !self.busy && self.last.as_ref() != Some(&request) {
            self.send
                .send(request.clone())
                .map_err(|_| io::Error::other("Preview stopped"))?;
            self.last = Some(request.clone());
            self.busy = true;
        }
        if !self.busy {
            return Ok(None);
        }
        let result = if wait {
            self.receive
                .recv_timeout(std::time::Duration::from_secs(60))
                .map_err(io::Error::other)?
        } else {
            match self.receive.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(e) => return Err(io::Error::other(e)),
            }
        };
        self.busy = false;
        if self.last.as_ref() != Some(&request) {
            return Ok(None);
        }
        result.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_uv_payload_preserves_exact_values() {
        let mut settings = Settings::default();
        settings.surface.scale = [0.00001, 128.0001];
        settings.surface.offset = [-0.00023, 908.345];
        let m = Material {
            metallic: 0.12345,
            roughness: 0.34567,
            ..Default::default()
        };
        let [uv, p] = payload(&m, &settings);
        assert_eq!(uv, [0.00001, 128.0001, -0.00023, 908.345]);
        assert_eq!(p[2..], [m.metallic, m.roughness]);
    }
    #[test]
    fn preview_shapes_span_the_texture() {
        for model in shapes() {
            let vertices = &model.meshes[0].primitives[0].vertices;
            for axis in 0..2 {
                assert!(vertices.iter().any(|v| v.uv[axis] == 0));
                assert!(vertices.iter().any(|v| v.uv[axis] == 65535));
            }
        }
    }
    #[test]
    fn preview_material_factors_keep_authored_text() -> io::Result<()> {
        let source = br#"{ "base_color": [1, 0.20, 0, 1], "extra": 123 }"#;
        let edited = patch_json(source, &["base_color", "1"], serde_json::json!(0.75))?;
        assert_eq!(material(source)?.shading, Shading::Stylized);
        assert_eq!(material(&edited)?.base_color[1], 0.75);
        assert_eq!(
            edited,
            br#"{ "base_color": [1, 0.75, 0, 1], "extra": 123 }"#
        );
        Ok(())
    }

    #[test]
    fn preview_headless_paths_shapes_and_orbit() -> Result<(), crate::Error> {
        let mut settings = Settings::default();
        let mut images = Vec::new();
        let mut cached = None;
        let mut capture = |settings: &Settings| -> Result<(), crate::Error> {
            let key = (
                settings.material.is_some(),
                settings.preset,
                blend(settings),
            );
            if cached.as_ref().map(|(k, _)| k) != Some(&key) {
                drop(cached.take());
                cached = Some((key, host(&[proxy()], settings)?));
            }
            let renderer = &mut cached.as_mut().unwrap().1;
            if let Some(m) = &settings.material {
                renderer.preview_layers(ModelId(settings.shape as u32 + 1), m);
            }
            renderer.game().settings = settings.clone();
            renderer.game().orbit = Vec2::new(0.6, 0.4);
            renderer.try_step()?;
            let pixels = renderer.try_screenshot()?.rgba;
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| **p != pixels[..4])
                    .count()
                    > 1000
            );
            assert!(
                !images.contains(&pixels),
                "duplicate frame at sample {}",
                images.len()
            );
            images.push(pixels);
            if settings.shape == 2 {
                renderer.game().orbit = Vec2::ZERO;
                renderer.try_step()?;
                let edge = renderer.try_screenshot()?.rgba;
                assert!(
                    edge.as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| **p != edge[..4])
                        .count()
                        > 1000
                );
            }
            renderer.game().orbit.x += 0.75;
            renderer.try_step()?;
            renderer.wait_gpu()?;
            if settings.material.is_none() {
                assert!(images.last().unwrap() != &renderer.try_screenshot()?.rgba)
            }
            for (_, time) in renderer.render_timings()? {
                assert!(time.is_finite() && time >= 0.);
            }
            if let Some(report) = renderer.gpu_memory(0) {
                assert!(report.allocated_bytes < 512 * 1024 * 1024);
            }
            Ok(())
        };
        capture(&settings)?;
        let mut m = material(include_bytes!(
            "../../../../../examples/editor/copper.material.json"
        ))?;
        for shading in [Shading::Pbr, Shading::Stylized] {
            m.shading = shading;
            settings.material = Some(m.clone());
            for shape in 0..3 {
                settings.shape = shape;
                capture(&settings)?;
            }
        }
        settings.shape = 0;
        settings.material.as_mut().unwrap().shading = Shading::Pbr;
        settings.key = false;
        capture(&settings)?;
        settings.fill = false;
        capture(&settings)?;
        settings.key = true;
        settings.bright = true;
        capture(&settings)?;
        settings.preset = Preset::Mobile;
        capture(&settings)?;
        settings.preset = Preset::High;
        settings.light = 1;
        capture(&settings)?;
        let layers = &mut settings.material.as_mut().unwrap().lobes;
        layers.clearcoat = 0.8;
        layers.anisotropy = 0.95;
        layers.scattering = 0.6;
        capture(&settings)?;
        let layers = &mut settings.material.as_mut().unwrap().lobes;
        layers.weave = 0.8;
        layers.weave_threads = 12.;
        layers.sheen = 0.6;
        capture(&settings)?;
        settings.material.as_mut().unwrap().lobes.flow_degrees = 1.5;
        capture(&settings)?;
        settings.material.as_mut().unwrap().alpha = amper_assets::AlphaMode::Blend;
        settings.material.as_mut().unwrap().base_color[3] = 0.5;
        capture(&settings)?;
        settings.material.as_mut().unwrap().base_color[0] = 0.05;
        capture(&settings)?;
        Ok(())
    }
}
