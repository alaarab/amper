//! Bounded terrain paging with a shared request scheduler.
use super::{CHUNK as N, Terrain};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};
use web_time::{Duration, Instant};

/// Zero-based `[x, z]` indices in chunks for pages, samples for heights or cells for holes.
pub type Key = [usize; 2];
const W: usize = N + 1;
/// Budget in bytes per page for heights, paint and both cell masks.
pub const PAGE_BYTES: usize = W * W * 4 + 2 * N * N + W * W * 4;

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    chunks: Key,
    spacing: f32,
}

#[derive(Serialize, Deserialize, Clone)]
struct Data {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    paint: Vec<u8>,
    heights: Box<[f32]>,
    holes: Box<[bool]>,
}

#[derive(Clone)]
/// One resident chunk with shared border samples and local cell masks.
pub struct Page {
    data: Data,
    walkable: Vec<bool>,
    revision: u64,
    dirty: bool,
    rim_revision: u64,
}

impl Page {
    /// Returns row-major RGBA8 colours per sample, or an empty slice for an unpainted page.
    pub fn paint(&self) -> &[u8] {
        &self.data.paint
    }
    /// Changes to the inner ring affect the normals of adjoining meshes.
    pub fn rim_revision(&self) -> u64 {
        self.rim_revision
    }
    /// Returns the stream revision when this page was last loaded or edited.
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Returns height in metres at local sample indices from 0 to 32 inclusive.
    ///
    /// # Panics
    /// Panics if the row-major index falls outside the sample buffer or checked index arithmetic overflows.
    pub fn sample(&self, x: usize, z: usize) -> f32 {
        self.data.heights[z * W + x]
    }
    /// Returns the 32 × 32 row-major cell mask with true for holes.
    pub fn holes(&self) -> &[bool] {
        &self.data.holes
    }
    /// Returns the row-major cell mask where both triangles meet the grade limit and the cell has no hole.
    pub fn walkable_cells(&self) -> &[bool] {
        &self.walkable
    }
    fn bake(&mut self, rise: f32) {
        super::bake_cells(
            &mut self.walkable,
            rise,
            |x, z| self.data.heights[z * W + x],
            |x, z| self.data.holes[z * N + x],
        );
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid terrain region")
}
fn file(root: &Path, [x, z]: Key) -> PathBuf {
    root.join(format!("{x}-{z}.json"))
}
fn write(path: PathBuf, data: &impl Serialize) -> io::Result<()> {
    write_then_publish(path, data, |_| Ok(()))
}

fn write_then_publish(
    path: PathBuf,
    data: &impl Serialize,
    finish: impl FnOnce(&fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut output = fs::File::create(&tmp)?;
    output.write_all(&serde_json::to_vec(data)?)?;
    finish(&output)?;
    drop(output);
    fs::rename(tmp, path)
}
impl Index {
    fn validate(&self) -> io::Result<()> {
        if self.version != 1
            || self.chunks.iter().any(|&n| n == 0 || n > 1 << 19)
            || !self.spacing.is_finite()
            || self.spacing <= 0.
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Export a legacy field without changing its source images or strokes.
pub fn export(root: &Path, t: &Terrain) -> io::Result<()> {
    generate_painted(
        root,
        t.dimensions().map(|d| (d - 1) / N),
        t.spacing(),
        |x, z| t.sample(x, z),
        |x, z| t.hole(x, z),
        |x, z| {
            let [w, h] = t.dimensions();
            let pixel = |map: &crate::Texture, u: f32, v: f32| {
                let m = &map.mips[0];
                let i = 4
                    * ((v * (m.height - 1) as f32).round() as usize * m.width as usize
                        + (u * (m.width - 1) as f32).round() as usize);
                m.bytes
                    .get(i..i + 4)
                    .and_then(|a| <[u8; 4]>::try_from(a).ok())
                    .unwrap_or_default()
            };
            let mut base = [0; 4];
            let mut color = [0.; 3];
            let mut total = 0.;
            for (i, layer) in t.layers().iter().enumerate() {
                let weight = pixel(
                    &t.splats()[i / 4],
                    x as f32 / (w - 1) as f32,
                    z as f32 / (h - 1) as f32,
                )[i % 4] as f32;
                let scale = t.spacing() / t.period(i);
                let rgb = pixel(
                    layer,
                    (x as f32 * scale).fract(),
                    (z as f32 * scale).fract(),
                );
                if i == 0 {
                    base = rgb;
                }
                for c in 0..3 {
                    color[c] += weight * rgb[c] as f32;
                }
                total += weight;
            }
            let [r, g, b] = if total == 0. {
                [base[0], base[1], base[2]]
            } else {
                color.map(|c| (c / total) as u8)
            };
            Some([r, g, b, 255])
        },
    )
}

/// Generate directly on disk. The height function must be deterministic at shared samples.
pub fn generate(
    root: &Path,
    chunks: Key,
    spacing: f32,
    height: impl Fn(usize, usize) -> f32,
    hole: impl Fn(usize, usize) -> bool,
) -> io::Result<()> {
    generate_painted(root, chunks, spacing, height, hole, |_, _| None)
}
/// Writes 1 to 524288 chunks per axis at positive finite spacing in metres using global grid indices.
/// Keep shared samples consistent and supply RGBA8 paint for every sample of a page or none.
///
/// # Errors
/// Returns an error for invalid dimensions or spacing, non-finite heights, partial paint, an existing index or I/O failure.
pub fn generate_painted(
    root: &Path,
    chunks: Key,
    spacing: f32,
    height: impl Fn(usize, usize) -> f32,
    hole: impl Fn(usize, usize) -> bool,
    paint: impl Fn(usize, usize) -> Option<[u8; 4]>,
) -> io::Result<()> {
    let index = Index {
        version: 1,
        chunks,
        spacing,
    };
    index.validate()?;
    fs::create_dir_all(root)?;
    if root.join("regions.json").try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    for z in 0..chunks[1] {
        for x in 0..chunks[0] {
            let heights: Box<[_]> = (0..W * W)
                .map(|i| height(x * N + i % W, z * N + i / W))
                .collect();
            if !heights.iter().all(|v| v.is_finite()) {
                return Err(invalid());
            }
            let holes = (0..N * N)
                .map(|i| hole(x * N + i % N, z * N + i / N))
                .collect();
            let paint: Vec<u8> = (0..W * W)
                .filter_map(|i| paint(x * N + i % W, z * N + i / W))
                .flatten()
                .collect();
            if !paint.is_empty() && paint.len() != W * W * 4 {
                return Err(invalid());
            }
            write(
                file(root, [x, z]),
                &Data {
                    heights,
                    holes,
                    paint,
                },
            )?;
        }
    }
    write(root.join("regions.json"), &index)
}

// All replacements exist before publishing the journal. A missing staged
// file during replay means its rename already completed.
fn recover(root: &Path) -> io::Result<()> {
    let journal = root.join("pending.json");
    if journal.try_exists()? {
        let keys: Vec<Key> =
            serde_json::from_reader(io::BufReader::new(fs::File::open(&journal)?))?;
        for key in keys {
            let path = file(root, key);
            let staged = path.with_extension("next");
            if staged.try_exists()? {
                fs::rename(staged, path)?
            }
        }
        fs::remove_file(journal)?;
    }
    Ok(())
}

fn load(path: PathBuf, rise: f32) -> io::Result<Page> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(65537).read_to_end(&mut bytes)?;
    decode(&bytes, rise)
}
fn decode(bytes: &[u8], rise: f32) -> io::Result<Page> {
    if bytes.len() > 65536 {
        return Err(invalid());
    }
    let data: Data = serde_json::from_slice(bytes)?;
    if (!data.paint.is_empty() && data.paint.len() != W * W * 4)
        || data.heights.len() != W * W
        || data.holes.len() != N * N
        || !data.heights.iter().all(|v| v.is_finite())
    {
        return Err(invalid());
    }
    let mut page = Page {
        data,
        walkable: Vec::with_capacity(N * N),
        revision: 0,
        dirty: false,
        rim_revision: 0,
    };
    page.bake(rise);
    Ok(page)
}

// Snap only coordinates that exactly equal a rendered vertex in world space.
fn sample_coordinate(world: f32, spacing: f32) -> f32 {
    let sample = world / spacing;
    let nearest = sample.round();
    if nearest * spacing == world {
        nearest
    } else {
        sample
    }
}

type Reply = (Key, io::Result<Page>);
trait RegionSource: Send {
    fn request(&self, key: Key) -> io::Result<()>;
}
struct Files(mpsc::Sender<Key>);
impl RegionSource for Files {
    fn request(&self, key: Key) -> io::Result<()> {
        self.0.send(key).map_err(io::Error::other)
    }
}
#[cfg(any(test, target_arch = "wasm32"))]
struct Fetch<F> {
    base: String,
    rise: f32,
    send: mpsc::Sender<Reply>,
    dispatch: F,
}
#[cfg(any(test, target_arch = "wasm32"))]
impl<F: Fn(String, Box<dyn FnOnce(io::Result<Vec<u8>>)>) + Send> RegionSource for Fetch<F> {
    fn request(&self, key: [usize; 2]) -> io::Result<()> {
        let [x, z] = key;
        let send = self.send.clone();
        let rise = self.rise;
        (self.dispatch)(
            format!("{}/{x}-{z}.json", self.base),
            Box::new(move |result| {
                let _ = send.send((key, result.and_then(|bytes| decode(&bytes, rise))));
            }),
        );
        Ok(())
    }
}
struct Selection {
    focus: [f32; 2],
    radius: usize,
    ordered: Vec<Key>,
    keys: BTreeSet<Key>,
}

/// Loads terrain pages on demand within a byte budget shared by pending and resident pages.
pub struct Stream {
    /// Optional baked surface in terrain cell coordinates, floor height and layer mask.
    pub navigation: Option<(amper_nav::NavigationRegion, i32, u32)>,
    root: Option<PathBuf>,
    index: Index,
    capacity: usize,
    rise: f32,
    pages: BTreeMap<Key, Page>,
    // Outside the selection, invisible to drawing, editing and collision.
    spare: BTreeMap<Key, Page>,
    selection: Option<Arc<Selection>>,
    requests: Box<dyn RegionSource>,
    results: mpsc::Receiver<Reply>,
    pending: Vec<Key>,
    // Next attempt and delay after the last failure, only for wanted pages.
    retries: BTreeMap<Key, (Instant, Duration)>,
    revision: u64,
}

impl Stream {
    /// Opens a disk stream with a byte budget and a nonnegative maximum grade measured as rise over run.
    ///
    /// # Errors
    /// Returns an error for index, recovery or worker failures, a budget below `PAGE_BYTES` or invalid rise per cell.
    pub fn open(root: &Path, budget: usize, max_grade: f32) -> io::Result<Self> {
        let index: Index =
            serde_json::from_reader(fs::File::open(root.join("regions.json"))?.take(4096))?;
        index.validate()?;
        recover(root)?;
        let rise = max_grade * index.spacing;
        if budget < PAGE_BYTES || !rise.is_finite() || rise < 0. {
            return Err(invalid());
        }
        let (requests, rx) = mpsc::channel();
        let (tx, results) = mpsc::channel();
        let dir = root.to_owned();
        std::thread::Builder::new()
            .name("terrain".into())
            .spawn(move || {
                for key in rx {
                    if tx.send((key, load(file(&dir, key), rise))).is_err() {
                        break;
                    }
                }
            })?;
        Self::new(
            Some(root.into()),
            index,
            budget,
            rise,
            Box::new(Files(requests)),
            results,
        )
    }
    #[cfg(target_arch = "wasm32")]
    /// Fetches a read-only terrain index from a base URL with a byte budget and nonnegative grade limit (rise over run).
    ///
    /// # Errors
    /// Returns an error if the index is unavailable or invalid, the budget is below `PAGE_BYTES` or the rise per cell is invalid.
    pub async fn fetch(base: &str, budget: usize, max_grade: f32) -> io::Result<Self> {
        use crate::loader::web::terrain_bytes;
        let base = base.trim_end_matches('/');
        let bytes = terrain_bytes(&format!("{base}/regions.json"), 4096).await?;
        let index: Index = serde_json::from_slice(&bytes)?;
        let rise = max_grade * index.spacing;
        let (send, results) = mpsc::channel();
        let requests = Fetch {
            base: base.into(),
            rise,
            send,
            dispatch: |url: String, done: Box<dyn FnOnce(io::Result<Vec<u8>>)>| {
                wasm_bindgen_futures::spawn_local(
                    async move { done(terrain_bytes(&url, 65536).await) },
                );
            },
        };
        Self::new(None, index, budget, rise, Box::new(requests), results)
    }
    fn new(
        root: Option<PathBuf>,
        index: Index,
        budget: usize,
        rise: f32,
        requests: Box<dyn RegionSource>,
        results: mpsc::Receiver<Reply>,
    ) -> io::Result<Self> {
        index.validate()?;
        if budget < PAGE_BYTES || !rise.is_finite() || rise < 0. {
            return Err(invalid());
        }
        Ok(Self {
            root,
            capacity: (budget / PAGE_BYTES)
                .min(index.chunks[0].saturating_mul(index.chunks[1]))
                .min(513 * 513),
            index,
            rise,
            navigation: None,
            pages: BTreeMap::new(),
            spare: BTreeMap::new(),
            selection: None,
            requests,
            results,
            pending: Vec::new(),
            retries: BTreeMap::new(),
            revision: 0,
        })
    }
    /// Returns the maximum combined count of resident and pending pages.
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    /// Returns the distance in metres between adjacent samples.
    pub fn spacing(&self) -> f32 {
        self.index.spacing
    }
    /// Returns selected and pinned pages keyed by chunk coordinates.
    pub fn pages(&self) -> &BTreeMap<Key, Page> {
        &self.pages
    }
    /// Whether a page is active or still cached for a return across the border.
    pub fn keeps_page(&self, key: Key) -> bool {
        self.pages.contains_key(&key) || self.spare.contains_key(&key)
    }
    /// Returns the bytes charged for active, cached and pending pages.
    pub fn reserved_bytes(&self) -> usize {
        (self.pages.len() + self.spare.len() + self.pending.len()) * PAGE_BYTES
    }

    /// Poll once per frame. Dirty pages stay pinned until save succeeds.
    /// A failed page reports an error after other requests have advanced. Keep polling
    /// to retry it after one second, doubling the delay up to thirty seconds.
    pub fn update(&mut self, focus: [f32; 2], radius: usize) -> io::Result<bool> {
        self.update_at(focus, radius, Instant::now())
    }

    fn update_at(&mut self, focus: [f32; 2], radius: usize, now: Instant) -> io::Result<bool> {
        if radius > 256 || !focus.iter().all(|v| v.is_finite()) {
            return Err(invalid());
        }
        let position = focus.map(|v| sample_coordinate(v, self.spacing()) / N as f32);
        // Even within one chunk, a small move can change which pages fit.
        if self
            .selection
            .as_ref()
            .is_none_or(|s| s.focus != focus || s.radius != radius)
        {
            self.selection = Some(Arc::new(self.select(focus, position, radius)));
        }
        let selection = Arc::clone(self.selection.as_ref().unwrap());
        let keys = &selection.keys;
        let pinned = self
            .pages
            .iter()
            .filter(|(k, p)| p.dirty && !keys.contains(*k))
            .count();
        if pinned + keys.len() > self.capacity {
            return Err(io::Error::other("save terrain edits before eviction"));
        }
        self.spare.extend(
            self.pages
                .extract_if(.., |k, p| !p.dirty && !keys.contains(k)),
        );
        for &key in keys {
            if self.spare.is_empty() {
                break;
            }
            if let Some(page) = self.spare.remove(&key) {
                // If a newly selected neighbour disagrees, read a fresh copy.
                let _ = self.insert_page(key, page);
            }
        }
        self.retries.retain(|key, _| keys.contains(key));
        let mut failure = None;
        for _ in 0..self.pending.len() {
            let (key, result) = match self.results.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => return Err(io::Error::other("terrain worker stopped")),
            };
            self.pending.retain(|&k| k != key);
            if keys.contains(&key) {
                match result.and_then(|page| self.insert_page(key, page)) {
                    Ok(()) => {
                        self.retries.remove(&key);
                    }
                    Err(error) => {
                        let delay = self
                            .retries
                            .get(&key)
                            .map_or(Duration::from_secs(1), |&(_, delay)| {
                                (delay * 2).min(Duration::from_secs(30))
                            });
                        self.retries.insert(key, (now + delay, delay));
                        failure.get_or_insert(error);
                    }
                }
            }
        }
        for &key in &selection.ordered {
            if self.pending.len() >= 4 || self.pages.len() + self.pending.len() >= self.capacity {
                break;
            }
            if !self.pages.contains_key(&key)
                && !self.pending.contains(&key)
                && self.retries.get(&key).is_none_or(|&(at, _)| now >= at)
            {
                if self.pages.len() + self.pending.len() + self.spare.len() == self.capacity {
                    let farthest = self
                        .spare
                        .keys()
                        .copied()
                        .max_by_key(|&[x, z]| {
                            let dx = x as f32 + 0.5 - position[0];
                            let dz = z as f32 + 0.5 - position[1];
                            (dx * dx + dz * dz).to_bits()
                        })
                        .expect("room for an active page");
                    self.spare.remove(&farthest);
                }
                self.requests.request(key)?;
                self.pending.push(key);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(!keys.is_empty() && self.pages.len() == keys.len() + pinned)
    }

    fn select(&self, focus: [f32; 2], position: [f32; 2], radius: usize) -> Selection {
        let [cx, cz] = [0, 1].map(|axis| {
            let n = self.index.chunks[axis];
            let cell = position[axis].floor() as i64;
            if focus[axis] <= (n * N) as f32 * self.spacing() {
                cell.min(n as i64 - 1)
            } else {
                cell
            }
        });
        let r = radius as i64;
        let mut wanted = Vec::new();
        for z in
            cz.saturating_sub(r).max(0)..=cz.saturating_add(r).min(self.index.chunks[1] as i64 - 1)
        {
            for x in cx.saturating_sub(r).max(0)
                ..=cx.saturating_add(r).min(self.index.chunks[0] as i64 - 1)
            {
                let dx = x as f32 + 0.5 - position[0];
                let dz = z as f32 + 0.5 - position[1];
                // Use distance to actual focus so four slots cover a shared corner.
                let distance = (dx * dx + dz * dz).to_bits();
                wanted.push((
                    (distance, (x - cx).abs() + (z - cz).abs()),
                    [x as usize, z as usize],
                ));
            }
        }
        if wanted.len() > self.capacity {
            wanted.select_nth_unstable(self.capacity);
            wanted.truncate(self.capacity);
        }
        wanted.sort_unstable();
        let ordered: Vec<_> = wanted.iter().map(|&(_, key)| key).collect();
        let keys = ordered.iter().copied().collect();
        Selection {
            focus,
            radius,
            ordered,
            keys,
        }
    }

    fn insert_page(&mut self, key: Key, mut page: Page) -> io::Result<()> {
        let [x, z] = key;
        for (side, k) in [
            [x.wrapping_sub(1), z],
            [x + 1, z],
            [x, z.wrapping_sub(1)],
            [x, z + 1],
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(other) = self.pages.get(&k) {
                for i in 0..=N {
                    let edge = |p: &Page, side| match side {
                        0 => p.sample(0, i),
                        1 => p.sample(N, i),
                        2 => p.sample(i, 0),
                        _ => p.sample(i, N),
                    };
                    if edge(&page, side) != edge(other, side ^ 1) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("terrain seam mismatch {key:?} and {k:?}"),
                        ));
                    }
                }
            }
        }
        if page.revision == 0 {
            self.revision += 1;
            page.revision = self.revision;
            page.rim_revision = self.revision;
        }
        self.pages.insert(key, page);
        Ok(())
    }

    /// Apply absolute world sample heights atomically across all resident borders.
    pub fn edit(&mut self, changes: &[(Key, f32)], holes: &[(Key, bool)]) -> io::Result<()> {
        if self.root.is_none() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut touched = BTreeMap::<Key, Vec<(usize, f32)>>::new();
        for &([x, z], h) in changes {
            if !h.is_finite() || x > self.index.chunks[0] * N || z > self.index.chunks[1] * N {
                return Err(invalid());
            }
            for j in z.saturating_sub(1) / N..=(z / N).min(self.index.chunks[1] - 1) {
                for i in x.saturating_sub(1) / N..=(x / N).min(self.index.chunks[0] - 1) {
                    touched
                        .entry([i, j])
                        .or_default()
                        .push(((z - j * N) * W + x - i * N, h));
                }
            }
        }
        for &([x, z], _) in holes {
            if x / N >= self.index.chunks[0] || z / N >= self.index.chunks[1] {
                return Err(invalid());
            }
            touched.entry([x / N, z / N]).or_default();
        }
        if touched.len() > self.capacity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "edit exceeds terrain page budget",
            ));
        }
        if !touched.keys().all(|k| self.pages.contains_key(k)) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "load all touched terrain pages",
            ));
        }
        for &([x, z], cut) in holes {
            self.pages.get_mut(&[x / N, z / N]).unwrap().data.holes[z % N * N + x % N] = cut
        }
        for (key, values) in touched {
            let page = self.pages.get_mut(&key).unwrap();
            for (i, h) in values {
                if [i % W, i / W].iter().any(|&v| v == 1 || v == N - 1) {
                    page.rim_revision = self.revision + 1;
                }
                page.data.heights[i] = h
            }
            page.bake(self.rise);
            self.revision += 1;
            page.revision = self.revision;
            page.dirty = true;
        }
        Ok(())
    }
    /// Commits dirty pages to disk and unpins them after a successful save.
    ///
    /// # Errors
    /// Returns an error for a read-only stream or if recovery or writing fails.
    pub fn save(&mut self) -> io::Result<()> {
        self.save_with(fs::File::sync_all)
    }

    fn save_with(&mut self, mut sync: impl FnMut(&fs::File) -> io::Result<()>) -> io::Result<()> {
        let root = self.root.as_deref().ok_or(io::ErrorKind::Unsupported)?;
        recover(root)?;
        let mut keys = Vec::new();
        for (&key, page) in &self.pages {
            if page.dirty {
                write_then_publish(
                    file(root, key).with_extension("next"),
                    &page.data,
                    &mut sync,
                )?;
                keys.push(key);
            }
        }
        if !keys.is_empty() {
            write_then_publish(root.join("pending.json"), &keys, sync)?;
            recover(root)?;
            for key in keys {
                self.pages.get_mut(&key).unwrap().dirty = false;
            }
        }
        Ok(())
    }
    /// Interpolates height in metres at world X and Z in metres, returning `None` outside the terrain, in holes or on missing pages.
    pub fn height_at(&self, x: f32, z: f32) -> Option<f32> {
        let [w, d] = self.index.chunks.map(|n| n * N);
        let coordinate = |v: f32, n: usize| {
            let last = n as f32;
            (0. ..=last * self.spacing())
                .contains(&v)
                .then(|| sample_coordinate(v, self.spacing()).min(last))
        };
        let x = coordinate(x, w)?;
        let world_z = coordinate(z, d)?;
        let i = (x as usize).min(w - 1);
        let j = (world_z as usize).min(d - 1);
        let page = self.pages.get(&[i / N, j / N])?;
        let (u, v) = (x - i as f32, world_z - j as f32);
        let (i, j) = (i % N, j % N);
        if page.holes()[j * N + i] {
            return None;
        }
        Some(super::triangle_height(u, v, |dx, dz| {
            page.sample(i + dx, j + dz)
        }))
    }

    /// A baked tile overrides the page mask, including when it is empty.
    pub fn walkable(&self, [x, z]: Key) -> bool {
        if let Some((mesh, y, layers)) = &self.navigation
            && let (Ok(x), Ok(z)) = (i32::try_from(x), i32::try_from(z))
            && mesh.baked([x, *y, z])
        {
            return mesh
                .area([x, *y, z])
                .is_some_and(|a| a.layers & layers != 0);
        }
        self.pages
            .get(&[x / N, z / N])
            .is_some_and(|p| p.walkable_cells()[z % N * N + x % N])
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn failed_sync_keeps_edits_pinned_and_the_previous_page_intact() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("terrain-sync-{}", std::process::id()));
    generate(&root, [1, 1], 1., |_, _| 0., |_, _| false).unwrap();
    let key = [0, 0];
    let original = file(&root, key);
    let mut stream = Stream::open(&root, PAGE_BYTES, 1.).unwrap();
    stream
        .insert_page(key, load(original.clone(), 1.).unwrap())
        .unwrap();
    stream.edit(&[([1, 1], 2.)], &[]).unwrap();
    for fail_at in [1, 2] {
        let mut calls = 0;
        let result = stream.save_with(|file| {
            calls += 1;
            assert!(file.metadata()?.len() > 0);
            if calls == fail_at {
                return Err(io::Error::other("sync failed"));
            }
            file.sync_all()
        });
        assert_eq!(result.unwrap_err().to_string(), "sync failed");
        assert!(stream.pages[&key].dirty);
        assert_eq!(original.with_extension("next").exists(), fail_at == 2);
        assert!(!root.join("pending.json").exists());
        assert_eq!(load(original.clone(), 1.).unwrap().sample(1, 1), 0.);
    }
    stream.save().unwrap();
    assert_eq!(load(original, 1.).unwrap().sample(1, 1), 2.);
    assert!(!stream.pages[&key].dirty);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn page_priority_is_cached_only_for_the_same_focus_and_radius() {
    let (requests, _rx) = mpsc::channel();
    let (_tx, results) = mpsc::channel();
    let mut s = Stream::new(
        None,
        Index {
            version: 1,
            chunks: [3, 3],
            spacing: 1.,
        },
        2 * PAGE_BYTES,
        1.,
        Box::new(Files(requests)),
        results,
    )
    .unwrap();
    s.update([33., 48.], 1).unwrap();
    let first = s.selection.clone().unwrap();
    assert_eq!(first.ordered, [[1, 1], [0, 1]]);
    s.update([33., 48.], 1).unwrap();
    assert!(Arc::ptr_eq(&first, s.selection.as_ref().unwrap()));
    s.update([63., 48.], 1).unwrap();
    assert_eq!(s.selection.as_ref().unwrap().ordered, [[1, 1], [2, 1]]);
    s.update([63., 48.], 0).unwrap();
    assert_eq!(s.selection.as_ref().unwrap().ordered, [[1, 1]]);
}

#[test]
fn border_crossings_reuse_pages_without_extending_collision() {
    let (send, results) = mpsc::channel();
    let (requests, requested) = mpsc::channel();
    let dispatch = move |url: String, done: Box<dyn FnOnce(io::Result<Vec<u8>>)>| {
        requests.send(url).unwrap();
        done(Ok(serde_json::to_vec(&Data {
            paint: Vec::new(),
            heights: vec![0.; W * W].into(),
            holes: vec![false; N * N].into(),
        })
        .unwrap()));
    };
    let source = Fetch {
        base: "world".into(),
        rise: 1.,
        send,
        dispatch,
    };
    let mut s = Stream::new(
        None,
        Index {
            version: 1,
            chunks: [6, 1],
            spacing: 1.,
        },
        5 * PAGE_BYTES,
        1.,
        Box::new(source),
        results,
    )
    .unwrap();
    let mut first = None;
    for x in [63., 65.].into_iter().cycle().take(12) {
        s.update([x, 1.], 1).unwrap();
        assert!(s.update([x, 1.], 1).unwrap());
        assert_eq!(s.pages().len(), 3);
        assert_eq!(s.height_at(1., 1.).is_some(), x < 64.);
        if x < 64. {
            let revision = s.pages()[&[0, 0]].revision();
            assert_eq!(*first.get_or_insert(revision), revision);
        }
    }
    assert_eq!(requested.try_iter().count(), 4);
    assert_eq!(s.reserved_bytes(), 4 * PAGE_BYTES);
    assert!(s.keeps_page([0, 0]));
    assert!(!s.update([129., 1.], 1).unwrap());
    assert_eq!(s.reserved_bytes(), 5 * PAGE_BYTES);
    assert!(!s.keeps_page([0, 0]));
    assert!(s.keeps_page([1, 0]));
}

#[test]
fn failed_page_backs_off_while_neighbours_load() {
    let (send, results) = mpsc::channel();
    let (attempt, tries) = mpsc::channel();
    let (recover, online) = mpsc::channel();
    let dispatch = move |url: String, done: Box<dyn FnOnce(io::Result<Vec<u8>>)>| {
        if url == "world/0-0.json" {
            attempt.send(()).unwrap();
            if online.try_recv().is_err() {
                done(Err(io::Error::other("offline")));
                return;
            }
        }
        done(Ok(serde_json::to_vec(&Data {
            paint: Vec::new(),
            heights: vec![0.; W * W].into(),
            holes: vec![false; N * N].into(),
        })
        .unwrap()));
    };
    let source = Fetch {
        base: "world".into(),
        rise: 1.,
        send,
        dispatch,
    };
    let mut s = Stream::new(
        None,
        Index {
            version: 1,
            chunks: [6, 1],
            spacing: 1.,
        },
        6 * PAGE_BYTES,
        1.,
        Box::new(source),
        results,
    )
    .unwrap();
    // wall-clock: epoch for the simulated retry clock.
    let mut now = Instant::now();
    let focus = [1., 1.];
    assert!(!s.update_at(focus, 5, now).unwrap());
    let delays = [1, 2, 4, 8, 16, 30, 30];
    for (index, seconds) in delays.into_iter().enumerate() {
        assert_eq!(tries.try_iter().count(), 1);
        assert!(s.update_at(focus, 5, now).is_err());
        assert_eq!(s.reserved_bytes(), 5 * PAGE_BYTES);
        let next = now + Duration::from_secs(seconds);
        for frame in 0..60 {
            assert!(
                !s.update_at(focus, 5, next - Duration::from_millis(60 - frame))
                    .unwrap()
            );
        }
        assert_eq!(s.pages.len(), 5);
        assert!(tries.try_recv().is_err());
        if index + 1 == delays.len() {
            recover.send(()).unwrap();
        }
        now = next;
        assert!(!s.update_at(focus, 5, now).unwrap());
    }
    assert!(s.update_at(focus, 5, now).unwrap());
    assert!(s.retries.is_empty());
}

#[test]
fn fetch_priority_and_paint_eviction() {
    let (send, results) = mpsc::channel();
    let dispatch = |url: String, done: Box<dyn FnOnce(io::Result<Vec<u8>>)>| {
        let value = match url.as_str() {
            "world/1-0.json" => 1,
            "world/0-0.json" => 2,
            _ => panic!("{url}"),
        };
        done(Ok(serde_json::to_vec(&Data {
            paint: vec![value; W * W * 4],
            heights: vec![0.; W * W].into(),
            holes: vec![false; N * N].into(),
        })
        .unwrap()));
    };
    let source = Fetch {
        base: "world".into(),
        rise: 1.,
        send,
        dispatch,
    };
    let mut s = Stream::new(
        None,
        Index {
            version: 1,
            chunks: [2, 1],
            spacing: 1.,
        },
        PAGE_BYTES,
        1.,
        Box::new(source),
        results,
    )
    .unwrap();
    for (x, value) in [(48., 1), (1., 2)] {
        assert!(!s.update([x, 1.], 1).unwrap());
        assert!(s.pages.is_empty());
        assert!(s.update([x, 1.], 1).unwrap());
        assert_eq!(
            s.pages.values().next().unwrap().paint(),
            vec![value; W * W * 4]
        );
        assert_eq!(
            s.edit(&[], &[([x as usize, 1], true)]).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(s.reserved_bytes(), PAGE_BYTES);
    }
}

#[test]
fn zero_weights_use_first_layer() {
    use crate::{Mip, Texture, TextureFormat, TextureUsage};
    let map = |bytes| Texture {
        name: String::new(),
        usage: TextureUsage::Color,
        format: TextureFormat::Rgba8Srgb,
        mips: vec![Mip {
            width: 1,
            height: 1,
            bytes,
        }],
    };
    let field = Terrain {
        mobile: None,
        holes: vec![false; W * W],
        width: W,
        heights: vec![0.; W * W],
        spacing: 1.,
        tile_metres: 1.,
        periods: vec![],
        splats: vec![map(vec![0; 4])],
        layers: vec![map(vec![31, 72, 11, 0])],
        detail: vec![],
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../.scratch/paint-{}", std::process::id()));
    export(&root, &field).unwrap();
    let page = load(file(&root, [0, 0]), 1.).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert_eq!(&page.paint()[..4], &[31, 72, 11, 255]);
}
