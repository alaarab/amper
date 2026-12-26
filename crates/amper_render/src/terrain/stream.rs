//! One reusable asset slot and one active LOD per visible terrain page.
use crate::{Look, ModelId, Preset, Scene, primitives};
use amper_assets::{
    Assets, Vertex,
    terrain::{
        CHUNK as N,
        stream::{Key, Page, Stream},
    },
};
use amper_client_core::Error;
use glam::{Affine3A, Vec3};
use std::collections::BTreeMap;

use web_time::{Duration, Instant};
#[cfg(not(target_arch = "wasm32"))]
type Geometry = (Vec<Vertex>, Vec<u16>);
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg(not(target_arch = "wasm32"))]
struct Stamp {
    key: Key,
    revisions: [u64; 5],
    step: usize,
}
#[cfg(not(target_arch = "wasm32"))]
struct Worker {
    send: std::sync::mpsc::Sender<Box<dyn FnOnce() -> (Stamp, Geometry) + Send>>,
    recv: std::sync::mpsc::Receiver<(Stamp, Geometry)>,
    pending: Vec<Stamp>,
    completed: Vec<(Stamp, Geometry)>,
}
#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    fn start() -> Result<Self, Error> {
        let (send, jobs) =
            std::sync::mpsc::channel::<Box<dyn FnOnce() -> (Stamp, Geometry) + Send>>();
        let (tx, recv) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("terrain mesh".into())
            .spawn(move || {
                for job in jobs {
                    if tx.send(job()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            send,
            recv,
            pending: Vec::new(),
            completed: Vec::new(),
        })
    }
}
struct Slot {
    id: ModelId,
    revisions: [u64; 5],
    step: usize,
    desired: usize,
    bytes: usize,
}
/// Maintains reusable mesh slots for terrain pages as they enter and leave the stream.
#[derive(Default)]
pub struct LandscapeStream {
    slots: BTreeMap<Key, Slot>,
    free: Vec<ModelId>,
    shading: amper_assets::Shading,
    budget: Option<Duration>,
    published_bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<Worker>,
}

impl LandscapeStream {
    /// Export bakes the painted color into each region. No global maps are retained.
    pub fn painted(
        assets: &mut Assets,
        _setup: &mut crate::RenderSetup,
        _field: &amper_assets::terrain::Terrain,
        stream: &Stream,
        shading: super::Shading,
        _webgl2: bool,
    ) -> Result<Self, Error> {
        let mut cache = Self {
            shading: match shading {
                super::Shading::Pbr => amper_assets::Shading::Pbr,
                super::Shading::Stylized => amper_assets::Shading::Stylized,
            },
            ..Self::default()
        };
        for _ in 0..stream.capacity() {
            cache.free.push(assets.reserve_terrain()?);
        }
        Ok(cache)
    }
    /// Soft limit checked between pages. Zero pauses new mesh work.
    pub fn set_mesh_budget(&mut self, budget: Duration) {
        self.budget = Some(budget)
    }
    /// True for a nonempty stream when every page matches its desired detail and current page and
    /// neighbour revisions.
    pub fn ready(&self, stream: &Stream) -> bool {
        !stream.pages().is_empty()
            && stream.pages().iter().all(|(k, p)| {
                self.slots.get(k).is_some_and(|s| {
                    let [w, e, n, south] =
                        neighbors(stream, *k).map(|page| page.map_or(0, Page::rim_revision));
                    s.step == s.desired && s.revisions == [p.revision(), w, e, n, south]
                })
            })
    }
    /// Whether this page currently has a nonempty mesh, even if a replacement is pending.
    pub fn has_mesh(&self, key: Key) -> bool {
        self.slots.get(&key).is_some_and(|slot| slot.bytes > 0)
    }
    /// Upper bound in bytes for a full-detail page’s vertices, paint and indices.
    pub const MAX_PAGE_BYTES: usize = (N + 1).pow(2) * (size_of::<Vertex>() + 4) + N * N * 12;
    /// Mesh and paint payload handed to the uploader by the last draw.
    pub fn published_bytes(&self) -> usize {
        self.published_bytes
    }
    /// Sum of mesh payload bytes tracked across active page slots.
    pub fn gpu_bytes(&self) -> usize {
        self.slots.values().map(|s| s.bytes).sum::<usize>()
    }
    /// Unloads all active page models and recycles their asset IDs.
    pub fn clear(&mut self, assets: &mut Assets) {
        for (_, slot) in std::mem::take(&mut self.slots) {
            assets.unload(slot.id);
            self.free.push(slot.id)
        }
    }
    /// Keep this cache paired with one Stream and one Assets instance.
    pub fn draw(
        &mut self,
        assets: &mut Assets,
        scene: &mut Scene,
        stream: &Stream,
        eye: Vec3,
        preset: Preset,
        webgl2: bool,
    ) -> Result<(), Error> {
        self.slots.retain(|key, slot| {
            if stream.pages().contains_key(key) {
                true
            } else {
                assets.unload(slot.id);
                self.free.push(slot.id);
                false
            }
        });
        let range = if webgl2 {
            1.
        } else {
            match preset {
                Preset::Mobile => 1.,
                Preset::Medium => 2.,
                Preset::High => 3.,
            }
        };
        // A page has at most (N+1)^2 vertices, 6*N^2 indices and one RGBA image.
        // Limit complete replacements as well as CPU time, even on a fast browser.
        self.published_bytes = 0;
        let mut pages_left = range as usize;
        let spacing = stream.spacing();
        let start = Instant::now();
        let budget = self.budget.unwrap_or(Duration::from_millis(2));

        #[cfg(not(target_arch = "wasm32"))]
        if !budget.is_zero() {
            if self.worker.is_none() {
                self.worker = Some(Worker::start()?);
            }
            let worker = self.worker.as_mut().unwrap();
            for result in worker.recv.try_iter() {
                worker.completed.push(result);
            }
        }
        let mut pages: Vec<_> = stream.pages().iter().collect();
        pages.sort_by_key(|&(&[x, z], _)| {
            let d = spacing * N as f32;
            ((eye.x / d - x as f32 - 0.5).powi(2) + (eye.z / d - z as f32 - 0.5).powi(2)).to_bits()
        });
        for (&key, page) in pages {
            let [x, z] = key.map(|v| v as f32 + 0.5);
            let side = spacing * N as f32;
            let distance = ((eye.x / side - x).abs() - 0.5)
                .max(0.)
                .hypot(((eye.z / side - z).abs() - 0.5).max(0.));
            // Preserve the current level within a narrow band around each threshold.
            let previous = self.slots.get(&key).map(|slot| slot.step);
            let bias = |limit| match previous {
                Some(step) if step <= limit => 0.1,
                Some(_) => -0.1,
                None => 0.,
            };
            let step = if distance <= range + bias(1) || page.holes().contains(&true) {
                1
            } else if distance <= range * 2. + bias(2) {
                2
            } else {
                4
            };
            if let std::collections::btree_map::Entry::Vacant(entry) = self.slots.entry(key) {
                let id = match self.free.pop() {
                    Some(id) => id,
                    None => assets.reserve_terrain()?,
                };
                entry.insert(Slot {
                    id,
                    revisions: [0; 5],
                    step,
                    desired: step,
                    bytes: 0,
                });
            }
            let slot = self.slots.get_mut(&key).unwrap();
            slot.desired = step;
            let neighbors = neighbors(stream, key);
            let [w, e, n, s] = neighbors.map(|p| p.map_or(0, Page::rim_revision));
            let revisions = [page.revision(), w, e, n, s];
            if pages_left > 0 && (slot.revisions != revisions || slot.step != step) {
                #[cfg(target_arch = "wasm32")]
                let built =
                    (start.elapsed() < budget).then(|| mesh(page, key, spacing, step, neighbors));
                #[cfg(not(target_arch = "wasm32"))]
                let built = {
                    let stamp = Stamp {
                        key,
                        revisions,
                        step,
                    };
                    let worker = self.worker.as_mut();
                    if let Some(worker) = worker.filter(|_| start.elapsed() < budget) {
                        if let Some(i) = worker.completed.iter().position(|v| v.0 == stamp) {
                            worker.pending.retain(|p| *p != stamp);
                            Some(worker.completed.swap_remove(i).1)
                        } else {
                            if worker.pending.len() < 4 && !worker.pending.contains(&stamp) {
                                let owned = page.clone();
                                let adjacent = neighbors.map(|p| p.cloned());
                                worker
                                    .send
                                    .send(Box::new(move || {
                                        (
                                            stamp,
                                            mesh(
                                                &owned,
                                                key,
                                                spacing,
                                                step,
                                                adjacent.each_ref().map(Option::as_ref),
                                            ),
                                        )
                                    }))
                                    .map_err(|_| "terrain mesh worker stopped")?;
                                worker.pending.push(stamp);
                            }
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((vertices, indices)) = built {
                    if indices.is_empty() {
                        assets.unload(slot.id);
                        slot.bytes = 0;
                    } else {
                        slot.bytes = vertices.len() * size_of::<Vertex>()
                            + indices.len() * 2
                            + page.paint().len();
                        let mut model = primitives::model(vertices, indices);
                        if !page.paint().is_empty() {
                            use amper_assets::{
                                Material, Mip, Texture, TextureFormat, TextureRef, TextureUsage,
                                Wrap,
                            };
                            model.meshes[0].primitives[0].material = Some(0);
                            model.materials.push(Material {
                                shading: self.shading,
                                base_color_texture: Some(TextureRef {
                                    texture: 0,
                                    uv_set: 0,
                                    wrap: [Wrap::Clamp; 2],
                                    min_filter: None,
                                    mag_filter: None,
                                }),
                                ..Default::default()
                            });
                            model.textures.push(Texture {
                                name: "terrain".into(),
                                usage: TextureUsage::Color,
                                format: TextureFormat::Rgba8Srgb,
                                mips: vec![Mip {
                                    width: (N + 1) as u32,
                                    height: (N + 1) as u32,
                                    bytes: page.paint().to_vec(),
                                }],
                            });
                        }
                        pages_left -= 1;
                        self.published_bytes += slot.bytes;
                        assets.publish_terrain(slot.id, model);
                    }
                    slot.revisions = revisions;
                    slot.step = step;
                }
            }
            if slot.bytes > 0 {
                scene.mesh(slot.id, Affine3A::IDENTITY, &Look::default())
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = &mut self.worker {
            worker.completed.retain(|(stamp, _)| {
                let keep = self
                    .slots
                    .get(&stamp.key)
                    .is_some_and(|s| s.desired == stamp.step)
                    && stream
                        .pages()
                        .get(&stamp.key)
                        .is_some_and(|p| p.revision() == stamp.revisions[0])
                    && neighbors(stream, stamp.key).map(|p| p.map_or(0, Page::rim_revision))
                        == stamp.revisions[1..];
                if !keep {
                    worker.pending.retain(|v| v != stamp);
                }
                keep
            });
        }
        Ok(())
    }
}

fn neighbors(stream: &Stream, [x, z]: Key) -> [Option<&Page>; 4] {
    [
        [x.wrapping_sub(1), z],
        [x + 1, z],
        [x, z.wrapping_sub(1)],
        [x, z + 1],
    ]
    .map(|key| stream.pages().get(&key))
}

// Split each exterior coarse quad into a fan through a real centre sample.
// Interior edges stay coarse. Exterior edges always advance by one sample.
fn mesh(
    page: &Page,
    [cx, cz]: Key,
    s: f32,
    step: usize,
    [west, east, north, south]: [Option<&Page>; 4],
) -> (Vec<Vertex>, Vec<u16>) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut cache = [u16::MAX; (N + 1) * (N + 1)];
    let mut vertex = |x: usize, z: usize| {
        let i = &mut cache[z * (N + 1) + x];
        if *i == u16::MAX {
            *i = vertices.len() as u16;
            let h = page.sample(x, z);
            let left = if x == 0 {
                west.map_or(h, |p| p.sample(N - 1, z))
            } else {
                page.sample(x - 1, z)
            };
            let right = if x == N {
                east.map_or(h, |p| p.sample(1, z))
            } else {
                page.sample(x + 1, z)
            };
            let up = if z == 0 {
                north.map_or(h, |p| p.sample(x, N - 1))
            } else {
                page.sample(x, z - 1)
            };
            let down = if z == N {
                south.map_or(h, |p| p.sample(x, 1))
            } else {
                page.sample(x, z + 1)
            };
            let (dx, dz) = (left - right, up - down);
            vertices.push(primitives::vertex(
                Vec3::new(
                    (cx * N + x) as f32 * s,
                    page.sample(x, z),
                    (cz * N + z) as f32 * s,
                ),
                Vec3::new(dx, 2. * s, dz),
            ));
            vertices[*i as usize].uv =
                [x, z].map(|v| (((v as f32 + 0.5) / (N + 1) as f32) * 65535.).round() as u16);
        }
        *i
    };
    for z in (0..N).step_by(step) {
        for x in (0..N).step_by(step) {
            if page.holes()[z * N + x] {
                continue;
            }
            let r = x + step;
            let b = z + step;
            let corners = [vertex(x, z), vertex(x, b), vertex(r, b), vertex(r, z)];
            let [a, c, d, e] = corners;
            if step == 1 || (x > 0 && z > 0 && r < N && b < N) {
                indices.extend([a, c, e, e, c, d]);
                continue;
            }
            let center = vertex(x + step / 2, z + step / 2);
            for (side, outer) in [x == 0, b == N, r == N, z == 0].into_iter().enumerate() {
                let mut prev = corners[side];
                if outer {
                    for k in 1..step {
                        let next = match side {
                            0 => vertex(x, z + k),
                            1 => vertex(x + k, b),
                            2 => vertex(r, b - k),
                            _ => vertex(r - k, z),
                        };
                        indices.extend([center, prev, next]);
                        prev = next;
                    }
                }
                indices.extend([center, prev, corners[(side + 1) % 4]]);
            }
        }
    }
    (vertices, indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::terrain::stream::{PAGE_BYTES, generate_painted};
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    struct World(PathBuf);
    impl World {
        fn new(name: &str, size: Key) -> Self {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.scratch")
                .join(format!("terrain-{name}-{}", std::process::id()));
            generate_painted(
                &dir,
                size,
                1.,
                |x, z| {
                    if name == "bench" {
                        let ridge = |v: usize| (v % 256).abs_diff(128) as f32;
                        0.18 * ridge(x + z) + 0.12 * ridge(z * 2 + x / 3)
                    } else if x == 32 {
                        (z % 3) as f32
                    } else {
                        0.
                    }
                },
                |_, _| false,
                |x, _| (name == "edges").then_some([x as u8, 0, 0, 255]),
            )
            .unwrap();
            Self(dir)
        }
    }
    impl Drop for World {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap()
        }
    }
    fn settle(stream: &mut Stream, x: f32, r: usize) {
        for _ in 0..2000 {
            if stream.update([x, 1.], r).unwrap() {
                return;
            }
            // wall-clock: poll backoff while the file worker completes a bounded request
            std::thread::sleep(Duration::from_millis(1))
        }
        panic!("terrain paging timeout")
    }
    #[test]
    fn collision_and_wall_rebake_only_edited_pages() {
        let world = World::new("wall", [4, 1]);
        let mut s = Stream::open(&world.0, 3 * PAGE_BYTES, 0.5).unwrap();
        settle(&mut s, 33., 1);
        let old = s.pages()[&[2, 0]].revision();
        assert_eq!(s.height_at(8.5, 4.), Some(0.));
        assert!(s.pages()[&[0, 0]].walkable_cells()[8]);
        let wall: Vec<_> = (0..=N).map(|z| ([8, z], 5.)).collect();
        s.edit(&wall, &[]).unwrap();
        assert_eq!(s.height_at(8.5, 4.), Some(2.5));
        assert!((0..N).all(|z| !s.pages()[&[0, 0]].walkable_cells()[z * N + 8]));
        s.edit(&[([32, 4], 9.)], &[([2, 2], true)]).unwrap();
        assert_eq!(s.pages()[&[0, 0]].sample(N, 4), 9.);
        assert_eq!(s.height_at(32., 4.), Some(9.));
        assert_eq!(s.height_at(2., 2.), None);
        assert_eq!(s.pages()[&[2, 0]].revision(), old);
        assert!(s.update([105., 1.], 1).is_err());
        settle(&mut s, 105., 0);
        assert_eq!(s.height_at(8., 4.), Some(5.));
        s.save().unwrap();
        settle(&mut s, 105., 0);
        assert_eq!(s.height_at(8., 4.), None);
        settle(&mut s, 33., 1);
        assert_eq!(s.height_at(8., 4.), Some(5.));
        assert_eq!(s.height_at(32., 4.), Some(9.));
    }
    #[test]
    fn mixed_lods_share_edges_and_slots_are_recycled() {
        let world = World::new("edges", [8, 1]);
        let mut s = Stream::open(&world.0, 2 * PAGE_BYTES, 1.).unwrap();
        settle(&mut s, 0., 3);
        for step in [1, 2, 4] {
            for key in [[0, 0], [1, 0]] {
                let (vertices, indices) = mesh(&s.pages()[&key], key, 1., step, neighbors(&s, key));
                let mut edge = Vec::new();
                for tri in indices.as_chunks::<3>().0 {
                    let [a, b, c] =
                        [0, 1, 2].map(|i| Vec3::from_array(vertices[tri[i] as usize].position));
                    assert!((b - a).cross(c - a).y > 0.);
                    for (p, q) in [(a, b), (b, c), (c, a)] {
                        if p.x == 32. && q.x == 32. {
                            assert_eq!(p.y, p.z % 3.);
                            assert_eq!((p.z - q.z).abs(), 1.);
                            edge.push(p.z.min(q.z) as usize)
                        }
                    }
                }
                edge.sort_unstable();
                assert_eq!(edge, (0..N).collect::<Vec<_>>());
            }
        }
        let mut assets = Assets::default();
        let mut cache = LandscapeStream::default();
        let mut scene = Scene::default();
        for x in [0., 220., 0.] {
            settle(&mut s, x, 3);
            assert!(s.reserved_bytes() <= 2 * PAGE_BYTES);
            cache.set_mesh_budget(Duration::ZERO);
            for attempt in 0..500 {
                scene.clear();
                cache
                    .draw(
                        &mut assets,
                        &mut scene,
                        &s,
                        Vec3::ZERO,
                        Preset::Mobile,
                        true,
                    )
                    .unwrap();
                assert!(
                    cache.published_bytes()
                        <= (N + 1).pow(2) * (size_of::<Vertex>() + 4) + N * N * 12
                );
                if attempt == 0 {
                    assert!(!cache.ready(&s));
                    cache.set_mesh_budget(Duration::from_millis(5));
                }
                if cache.ready(&s) {
                    break;
                }
                // wall-clock: poll backoff while the mesh worker builds two pages
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(cache.ready(&s));
            for (_, _, model) in assets.models() {
                let texel = model.textures[0].mips[0].bytes[0];
                assert_eq!(texel >= 160, x > 0.);
            }
            assert_eq!(assets.models().count(), 2);
            assert!(assets.models().all(|(id, _, _)| id.0 < 2));
            assert!(cache.gpu_bytes() < 128 * 1024);
        }
        cache.set_mesh_budget(Duration::ZERO);
        cache
            .draw(
                &mut assets,
                &mut scene,
                &s,
                Vec3::splat(1000.),
                Preset::Mobile,
                true,
            )
            .unwrap();
        assert!(!cache.ready(&s));
        cache.clear(&mut assets);
        assert_eq!(assets.models().count(), 0);
    }
    #[test]
    fn interrupted_corner_save_and_far_edge() {
        let world = World::new("corner", [2, 2]);
        let mut s = Stream::open(&world.0, 4 * PAGE_BYTES, 1.).unwrap();
        settle(&mut s, 1., 1);
        s.edit(&[([32, 32], 42.)], &[([5, 4], true)]).unwrap();
        s.save().unwrap();
        drop(s);
        let dir = &world.0;
        std::fs::rename(dir.join("1-1.json"), dir.join("1-1.next")).unwrap();
        std::fs::write(dir.join("pending.json"), "[[0,").unwrap();
        let error = Stream::open(dir, 4 * PAGE_BYTES, 1.).err().unwrap();
        assert!(error.to_string().contains("pending.json"), "{error}");
        assert!(dir.join("1-1.next").exists(), "the unfinished save is kept");
        std::fs::write(dir.join("pending.json"), "[[0,0],[0,1],[1,0],[1,1]]").unwrap();
        let mut s = Stream::open(dir, 4 * PAGE_BYTES, 1.).unwrap();
        assert!(!s.update([1000., 1000.], 0).unwrap());
        settle(&mut s, 64., 0);
        assert_eq!(s.height_at(64., 1.), Some(0.));
        settle(&mut s, 1., 1);
        for (&[x, z], p) in s.pages() {
            assert_eq!(p.sample(N - x * N, N - z * N), 42.);
        }
        assert!(!s.walkable([5, 4]));
        assert_eq!(s.height_at(5., 4.), None);
    }
    #[test]
    fn fractional_spacing_includes_both_far_edges_and_corner() {
        let world = World::new("fractional", [15, 15]);
        std::fs::write(
            world.0.join("regions.json"),
            r#"{"version":1,"chunks":[15,15],"spacing":1.3}"#,
        )
        .unwrap();
        let mut s = Stream::open(&world.0, 4 * PAGE_BYTES, 1.).unwrap();
        for focus in [[624., 1.], [1., 624.], [624., 624.], [208., 208.]] {
            let radius = usize::from(focus == [208., 208.]);
            for frame in 0..2000 {
                if s.update(focus, radius).unwrap() {
                    break;
                }
                assert!(frame < 1999, "fractional edge paging timeout");
                // wall-clock: poll backoff while the page worker reads a region
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(s.height_at(focus[0], focus[1]), Some(0.));
        }
        s.edit(&[([160, 160], 7.)], &[]).unwrap();
        assert_eq!(s.height_at(208., 208.), Some(7.));
        assert!(s.height_at(624.1, 624.).is_none());
        assert!(s.height_at(624., 624.1).is_none());
    }
    #[test]
    #[ignore = "writes 15625 region files"]
    fn crossing_4km() {
        let world = World::new("bench", [125, 125]);
        let mut s = Stream::open(&world.0, 81 * PAGE_BYTES, 1.).unwrap();
        let mut assets = Assets::default();
        let mut cache = LandscapeStream::default();
        let mut scene = Scene::default();
        let mut times = Vec::new();
        let mut peak = 0;
        let mut cpu = 0;
        for frame in 0..2000 {
            if s.update([0., 2000.], 4).unwrap() {
                break;
            }
            assert!(frame < 1999, "preload timeout");
            // wall-clock: poll backoff during initial preload
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut misses = 0;
        for i in 0..=2000 {
            let x = (i * 2) as f32;
            // wall-clock: real time for the opt-in frame benchmark
            let start = Instant::now();
            scene.clear();
            s.update([x, 2000.], 4).unwrap();
            if s.height_at(x, 2000.).is_none() {
                misses += 1
            }
            cache
                .draw(
                    &mut assets,
                    &mut scene,
                    &s,
                    Vec3::new(x, 10., 2000.),
                    Preset::Medium,
                    false,
                )
                .unwrap();
            times.push(start.elapsed());
            peak = peak.max(cache.gpu_bytes());
            cpu = cpu.max(s.reserved_bytes());
            // wall-clock: real time pacing, independent of page readiness
            std::thread::sleep(Duration::from_millis(2));
        }
        times.sort_unstable();
        println!(
            "missing_ground={misses} frames={} p50={:?} p95={:?} max={:?} page_bytes={cpu} mesh_bytes={peak}",
            times.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times.last().unwrap()
        );
        assert_eq!(misses, 0);
        assert!(peak < 5 * 1024 * 1024 && cpu <= 81 * PAGE_BYTES);
        assert!(times[times.len() * 95 / 100] < Duration::from_millis(50));
    }
}
