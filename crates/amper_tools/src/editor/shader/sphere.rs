//! Keep the material renderer on its own thread. Only one update can be in flight.
use super::*;
use amper_render::{Lod, shader_graph::Parameters};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

const BALL: ModelId = ModelId(1);
// The primitive sphere has no texture coordinates. Preserve its seam and pole
// duplicates so each longitude gets its own tangent even at the poles.
fn model() -> amper_assets::Model {
    let mut model = primitives::sphere(64, 32);
    for (index, v) in model.meshes[0].primitives[0]
        .vertices
        .iter_mut()
        .enumerate()
    {
        let u = (index % 65) as f32 / 64.;
        let uv = Vec2::new(u, 1. - (index / 65) as f32 / 32.);
        let (sin, cos) = (u * std::f32::consts::TAU).sin_cos();
        let pos = Vec3::from(v.position);
        *v = amper_assets::Vertex::with_tangent(
            pos,
            (pos - Vec3::Y * 0.5).normalize(),
            glam::Vec4::new(-sin, 0., cos, 1.),
            uv,
            [0; 4],
            [0; 4],
        );
    }
    model
}

#[test]
fn shader_graph_preview_uv() {
    let model = model();
    let verts = &model.meshes[0].primitives[0].vertices;
    assert_eq!(verts[0].uv, [0, u16::MAX]);
    assert_eq!(verts.last().unwrap().uv, [u16::MAX, 0]);
    assert_ne!(verts[0].tangent, verts[16].tangent);
}

struct Ball(ModelId, Option<Parameters>);
impl Game for Ball {
    fn ui(&mut self, _: &mut UiCx<'_>) {}
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let center = Vec3::Y * 0.5;
        let eye = center + Vec3::Z * 1.4;
        cx.camera.set_matrices(
            rh::view::look_at_mat4(eye, center, Vec3::Y),
            rh::proj::directx::perspective(0.8, 1., 0.01, 10.),
        );
        let payload = self.1.as_ref().unwrap().payload(cx.scene).unwrap();
        cx.scene.mesh_with_payload(
            self.0,
            Lod::Lod0,
            glam::Affine3A::IDENTITY,
            &Look::default(),
            payload,
        );
    }
}
pub(super) fn material(graph: &Graph, path: &Path) -> Result<amper_render::MaterialModule, String> {
    graph.material_with(|_, name| {
        let base = path
            .parent()
            .unwrap_or(Path::new("."))
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let file = base.join(name).canonicalize().map_err(|e| e.to_string())?;
        if !file.starts_with(&base) {
            return Err("Choose a map inside the graph directory".into());
        }
        std::fs::read(file).map_err(|e| e.to_string())
    })
}

// A signal can be previewed even when it is disconnected from the final material.
// Keep vertex deformation, but isolate the signal from the other surface inputs.
fn target(mut graph: Graph, id: Option<u32>) -> Result<(Graph, Parameters), String> {
    if let Some(output) = graph.nodes.values_mut().find(|n| n.op == Op::Pbr) {
        output.name.clear();
    }
    if let Some(id) = id {
        let node = graph
            .nodes
            .get(&id)
            .ok_or_else(|| format!("Missing node {id}"))?;
        let mut stack = vec![id];
        let mut seen = std::collections::BTreeSet::new();
        let mut lighting = false;
        for _ in 0..graph.nodes.len() * 5 {
            let Some(key) = stack.pop() else { break };
            if !seen.insert(key) {
                continue;
            }
            let n = &graph.nodes[&key];
            if n.op.is_light_input() || n.op == Op::FragmentVarying {
                lighting = true;
                break;
            }
            stack.extend(n.inputs.iter().flatten().copied());
        }
        if lighting {
            graph
                .nodes
                .values_mut()
                .find(|n| n.op == Op::Pbr)
                .ok_or("Missing PBR")?
                .name = "light-signal".into();
            graph
                .nodes
                .retain(|_, n| !matches!(n.op, Op::Light | Op::PerLight));
            let mut light = Node::new(Op::PerLight, [0; 2]);
            light.inputs[0] = Some(id);
            let slot = (1..=257).find(|i| !graph.nodes.contains_key(i)).unwrap();
            graph.nodes.insert(slot, light);
        } else if !node.op.is_output() {
            // Preserve the original map usage even when previewing the source
            // of a normal-unpack operation in isolation.
            let normal = if node.op == Op::Texture {
                let live = graph.connected();
                graph
                    .nodes
                    .iter()
                    .find(|(key, n)| {
                        live.contains(key) && n.op == Op::NormalUnpack && n.inputs[0] == Some(id)
                    })
                    .map(|(&key, _)| key)
            } else {
                None
            };
            let root = graph
                .nodes
                .values_mut()
                .find(|n| n.op == Op::Pbr)
                .ok_or("Missing PBR output")?;
            *root = Node::new(Op::Pbr, [0; 2]);
            root.inputs[0] = Some(id);
            root.inputs[3] = normal;
            root.name = "signal".into();
            graph
                .nodes
                .retain(|_, n| !matches!(n.op, Op::Light | Op::PerLight));
        }
    }
    let live = graph.connected();
    graph.nodes.retain(|id, _| live.contains(id));
    // Route editable constants through the same instance table as named inputs.
    // The preview never resolves external overrides, so names aren't pipeline keys.
    for (&id, n) in &mut graph.nodes {
        if n.op == Op::Color {
            n.op = Op::Parameter;
        }
        if n.op.is_parameter() {
            n.name = format!("preview-{id}");
        }
    }
    let payload = graph.parameters(&[])?;
    for n in graph.nodes.values_mut() {
        n.position = [0; 2];
    }
    // The payload supplies these values at draw time.
    for n in graph.nodes.values_mut().filter(|n| n.op.is_parameter()) {
        n.value = [0.; 3];
    }
    Ok((graph, payload))
}

// Signal previews bypass the light response and tone curve. Map directions
// from signed XYZ to display RGB so negative components remain visible.
fn preview_material(key: &Graph, path: &Path) -> Result<amper_render::MaterialModule, String> {
    let mut module = material(key, path)?;
    if let Some(output) = key
        .nodes
        .values()
        .find(|n| n.op == Op::Pbr && !n.name.is_empty())
    {
        // One display transform for every signal, including arithmetic results.
        // A lighting probe reads the requested direct lobe alone.
        let expression = if output.name == "light-signal" {
            "linear_to_display(t.direct_diffuse)"
        } else {
            "linear_to_display(t.albedo)"
        };
        let hook = "return vec4(linear_to_display(radiance), albedo.a);";
        if !module.source.contains(hook) {
            return Err("Missing preview output".into());
        }
        module.source = module
            .source
            .replace(hook, &format!("return vec4({expression}, 1.0);"))
            .into();
    }
    Ok(module)
}

struct Request {
    graph: Graph,
    nodes: Vec<u32>,
}
type Pixels = Result<Vec<u8>, String>;
type NodeImages = Vec<(u32, Pixels)>;
struct Update {
    main: Pixels,
    nodes: NodeImages,
    memory: u64,
}

// Headless registers material pipelines at startup. Put the whole batch on one
// device and keep the compiled targets available for later selections.
struct Renderer {
    keys: Vec<Graph>,
    host: Headless<Ball>,
    last: Vec<Option<(Parameters, Vec<u8>)>>,
}
impl Renderer {
    fn new(
        keys: Vec<Graph>,
        modules: Vec<amper_render::MaterialModule>,
        size: u32,
        preset: Preset,
    ) -> Result<Self, Error> {
        let host = Headless::new(
            HeadlessConfig {
                size: [size; 2],
                step_seconds: 1.0 / 15.0,
                gpu: Gpu::Any,
                ..Default::default()
            },
            move |cx| {
                cx.render.preset = preset;
                for (i, module) in modules.into_iter().enumerate() {
                    let id = ModelId(i as u32 + 1);
                    cx.render.register_model(id, model());
                    cx.render.set_material_module(id, module);
                }
                Ok(Ball(BALL, None))
            },
        )?;
        Ok(Self {
            last: vec![None; keys.len()],
            keys,
            host,
        })
    }

    fn draw(&mut self, index: usize, payload: Parameters) -> Result<Vec<u8>, Error> {
        if let Some((previous, pixels)) = &self.last[index]
            && *previous == payload
        {
            return Ok(pixels.clone());
        }
        let warm = self.host.game().1.is_none();
        *self.host.game() = Ball(ModelId(index as u32 + 1), Some(payload.clone()));
        if warm {
            self.host.try_step()?;
        }
        self.host.try_step()?;
        let pixels = self.host.try_screenshot()?.rgba;
        self.last[index] = Some((payload, pixels.clone()));
        Ok(pixels)
    }
}

fn update(
    cache: &mut Vec<Renderer>,
    request: Request,
    path: &Path,
    size: u32,
    preset: Preset,
) -> Update {
    let mut keys = Vec::new();
    let mut draws = Vec::new();
    let mut parameters = Vec::new();
    for id in std::iter::once(None).chain(request.nodes.iter().copied().map(Some)) {
        let draw = target(request.graph.clone(), id).map(|(key, payload)| {
            keys.iter().position(|k| k == &key).unwrap_or_else(|| {
                keys.push(key);
                parameters.push(payload);
                keys.len() - 1
            })
        });
        draws.push(draw);
    }

    // Reuse individual pipelines even when the requested set changes.
    // Only compile missing targets. Keep the three most recently used
    // batches so switching branches does not grow the device pool forever.
    let mut rendered: Vec<Pixels> = vec![Err("Preview unavailable".into()); keys.len()];
    let mut missing = Vec::new();
    let mut modules = Vec::new();
    let mut pending = Vec::new();
    for (index, (key, payload)) in keys.into_iter().zip(parameters).enumerate() {
        if let Some((batch, slot)) = cache
            .iter()
            .enumerate()
            .find_map(|(i, r)| r.keys.iter().position(|v| *v == key).map(|slot| (i, slot)))
        {
            cache.swap(0, batch);
            rendered[index] = cache[0].draw(slot, payload).map_err(|e| e.to_string());
        } else {
            match preview_material(&key, path) {
                Ok(module) => {
                    missing.push(key);
                    modules.push(module);
                    pending.push((index, payload));
                }
                Err(e) => rendered[index] = Err(e),
            }
        }
    }
    if !missing.is_empty() {
        cache.truncate(2);
        match Renderer::new(missing, modules, size, preset) {
            Ok(mut batch) => {
                for (slot, (index, payload)) in pending.into_iter().enumerate() {
                    rendered[index] = batch.draw(slot, payload).map_err(|e| e.to_string());
                }
                cache.insert(0, batch);
            }
            Err(e) => {
                for (index, _) in pending {
                    rendered[index] = Err(e.to_string())
                }
            }
        }
    }
    let mut uses = vec![0; rendered.len()];
    for &index in draws.iter().flatten() {
        uses[index] += 1;
    }
    let mut images = draws.into_iter().map(|draw| {
        let index = draw?;
        uses[index] -= 1;
        if uses[index] == 0 {
            std::mem::replace(&mut rendered[index], Ok(Vec::new()))
        } else {
            rendered[index].clone()
        }
    });
    let main = images.next().unwrap();
    let nodes = request.nodes.into_iter().zip(images).collect();
    let memory = cache
        .iter()
        .filter_map(|r| r.host.gpu_memory(0))
        .map(|m| m.allocated_bytes)
        .sum();
    Update {
        main,
        nodes,
        memory,
    }
}
pub(super) struct Preview {
    tx: SyncSender<(Request, SyncSender<Update>)>,
    rx: Option<Receiver<Update>>,
    nodes: NodeImages,
    pub busy: bool,
    pub memory: u64,
}
impl Preview {
    pub fn new(path: PathBuf, size: u32, preset: Preset) -> Self {
        let (tx, requests) = mpsc::sync_channel::<(Request, SyncSender<Update>)>(1);
        std::thread::spawn(move || {
            let mut cache = Vec::new();
            for _ in 0..100_000 {
                let Ok((request, results)) = requests.recv_timeout(Duration::from_secs(1800))
                else {
                    break;
                };
                let result = update(&mut cache, request, &path, size, preset);
                let _ = results.try_send(result);
            }
        });
        Self {
            tx,
            rx: None,
            nodes: vec![],
            busy: false,
            memory: 0,
        }
    }

    pub fn request_nodes(&mut self, graph: &Graph, nodes: &[u32], time: f32) -> Result<(), String> {
        let mut nodes = nodes.to_vec();
        nodes.sort_unstable();
        nodes.dedup();
        // Sample the editor clock once for every target, independent of GPU readbacks.
        let mut graph = graph.clone();
        for node in graph.nodes.values_mut().filter(|n| n.op == Op::Time) {
            node.op = Op::ScalarParameter;
            node.value = [time; 3];
        }
        if self.busy {
            return Err("Preview already in progress".into());
        }
        // A timed-out capture must never supply pixels to a later request.
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .try_send((Request { graph, nodes }, reply))
            .map_err(|e| e.to_string())?;
        self.rx = Some(rx);
        self.busy = true;
        Ok(())
    }

    pub fn take(&mut self, capture: bool) -> Option<Pixels> {
        let rx = self.rx.as_ref()?;
        let result = if capture {
            rx.recv_timeout(Duration::from_secs(90))
                .map_err(|e| e.to_string())
        } else {
            match rx.try_recv() {
                Ok(v) => Ok(v),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(e) => Err(e.to_string()),
            }
        };
        self.rx = None;
        self.busy = false;
        self.nodes.clear();
        Some(result.and_then(|update| {
            self.memory = update.memory;
            self.nodes = update.nodes;
            update.main
        }))
    }

    pub fn take_nodes(&mut self) -> NodeImages {
        std::mem::take(&mut self.nodes)
    }
}

#[test]
fn shader_graph_preview_isolates_loose_signal() {
    let mut root = Node::new(Op::Pbr, [0; 2]);
    root.inputs[0] = Some(2);
    root.inputs[1] = Some(2);
    let graph = Graph {
        version: 1,
        nodes: [
            (1, root),
            (2, Node::new(Op::Color, [0; 2])),
            (3, Node::new(Op::Uv, [50; 2])),
        ]
        .into(),
    };
    let (tile, _) = target(graph.clone(), Some(3)).unwrap();
    assert_eq!(tile.nodes[&1].inputs[0], Some(3));
    assert!(tile.nodes[&1].inputs[1..].iter().all(Option::is_none));
    assert!(!tile.nodes.contains_key(&2));
    assert!(target(graph.clone(), Some(99)).is_err());
    let (main, _) = target(graph, None).unwrap();
    assert!(!main.nodes.contains_key(&3));
    assert_eq!(main.nodes[&1].inputs[1], Some(2));
}

#[test]
fn shader_graph_preview_parameter_changes_reuse_pipeline() {
    let mut root = Node::new(Op::Pbr, [0; 2]);
    root.inputs[0] = Some(2);
    let mut param = Node::new(Op::Parameter, [20; 2]);
    param.name = "Tint".into();
    param.value = [0.2; 3];
    let mut graph = Graph {
        version: 1,
        nodes: [(1, root), (2, param)].into(),
    };
    let (before, a) = target(graph.clone(), None).unwrap();
    let node = graph.nodes.get_mut(&2).unwrap();
    node.position = [100; 2];
    node.value = [0.8; 3];
    let (after, b) = target(graph, None).unwrap();
    assert_eq!(before, after);
    assert_ne!(a, b);
}
