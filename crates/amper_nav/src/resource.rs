//! Versioned baked surfaces. Derived contours are reconstructed on load.
use super::*;
use serde::{Deserialize, Serialize};
type Sample = (Point, Area, Option<i32>);
#[derive(Serialize, Deserialize)]
struct Resource {
    version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    owners: Vec<(Point, u64)>,
    cell_micrometers: u32,
    settings: Settings,
    links: Vec<Link>,
    tiles: Vec<(Tile, Vec<Sample>)>,
}
impl NavigationRegion {
    /// Export the baked tiles and links. Streamed fallback masks are transient.
    pub fn encode(&self, cell_micrometers: u32) -> Result<Vec<u8>, serde_json::Error> {
        assert!(cell_micrometers > 0);
        let tiles = self
            .tiles
            .iter()
            .map(|(&key, c)| {
                (
                    key,
                    c.cells
                        .iter()
                        .map(|(&p, &a)| (p, a, c.ceilings.get(&p).copied()))
                        .collect(),
                )
            })
            .collect();
        serde_json::to_vec(&Resource {
            version: 1,
            owners: self
                .tiles
                .values()
                .flat_map(|c| c.owners.iter().map(|(&p, &id)| (p, id)))
                .collect(),
            cell_micrometers,
            settings: self.cfg,
            links: self.links.clone(),
            tiles,
        })
    }
    /// Load a scene's .nav.json and its cell scale in micrometers.
    pub fn decode(bytes: &[u8]) -> Result<(Self, u32), String> {
        let r: Resource = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let cfg = r.settings;
        if r.version != 1 || r.cell_micrometers == 0 || !cfg.valid() {
            return Err("Invalid navigation header".into());
        }
        let mut map = Self::new(cfg);
        map.links = r.links;
        let mut owners = BTreeMap::<Tile, Owners>::new();
        for (p, id) in r.owners {
            if owners.entry(tile(p)).or_default().insert(p, id).is_some() {
                return Err("Duplicate owner".into());
            }
        }
        for (key, samples) in r.tiles {
            let mut cells = Floors::new();
            let mut ceilings = Ceilings::new();
            if map.tiles.contains_key(&key) || key.iter().any(|n| n.unsigned_abs() > 1000000) {
                return Err("Invalid navigation tile".into());
            }
            for (p, a, roof) in samples {
                if tile(p) != key
                    || p[1].unsigned_abs() > 16000000
                    || cells.insert(p, a).is_some()
                    || roof.is_some_and(|h| h < p[1] + cfg.height)
                {
                    return Err("Invalid navigation span".into());
                }
                if let Some(h) = roof {
                    ceilings.insert(p, h);
                }
            }
            let ids = owners.remove(&key).unwrap_or_default();
            if ids.keys().any(|p| !cells.contains_key(p)) {
                return Err("Unknown owner cell".into());
            }
            map.tiles.insert(key, Chunk::build((cells, ceilings, ids)));
        }
        if !owners.is_empty() {
            return Err("Unknown owner tile".into());
        }
        Ok((map, r.cell_micrometers))
    }
}
