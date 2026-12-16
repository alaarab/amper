//! Snapshot the compute cache without blocking the render thread.
use super::*;
use std::sync::{Arc, OnceLock};

/// Shared completion slot filled with a probe snapshot or an error once GPU readback finishes.
pub type BakeRequest = Arc<OnceLock<Result<Bake, String>>>;
#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot<T> {
    version: u32,
    probes: T,
}
/// Snapshot of the probe cache and occupancy masks for reuse across frames.
#[derive(Clone, Debug)]
pub struct Bake(Vec<[f32; 4]>);
impl Bake {
    /// Serializes the probe cache as version 2 JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&Snapshot {
            version: 2,
            probes: &self.0,
        })
        .expect("finite probe data")
    }
    /// Loads a version 1 or 2 snapshot and rebuilds the fine mask for 376-entry version 1 data.
    /// # Errors
    /// Rejects malformed JSON, unsupported versions and inconsistent or nonfinite probe data.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let Snapshot {
            version,
            probes: mut data,
        }: Snapshot<Vec<[f32; 4]>> = serde_json::from_str(json).map_err(|e| e.to_string())?;
        // Version one stored only the coarse mask. Reconstruct the
        // central fine mask by replicating each occupied coarse block.
        if version == 1 && data.len() == 376 {
            data.resize(WORDS, [0.; 4]);
            for i in 0..4096 {
                let coarse = 4 + (i % 16) / 2 + 16 * (4 + (i / 16 % 16) / 2) + 256 * (4 + i / 512);
                if data[333 + coarse / 96][coarse / 24 % 4] as u32 & (1 << (coarse % 24)) != 0 {
                    data[377 + i / 96][i / 24 % 4] += (1u32 << (i % 24)) as f32;
                }
            }
        }
        if !matches!(version, 1 | 2)
            || data.len() != WORDS
            || data.iter().flatten().any(|x| !x.is_finite())
            || data[3][1] != 128.
            || data[2][3] < 0.01
            || !(0.0..=24.).contains(&data[3][0])
            || data[76..332]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|p| !(0.0..=16777216.).contains(&p[0][3]))
        {
            return Err("Invalid GI probe snapshot".into());
        }
        Ok(Self(data))
    }
    pub(crate) fn upload(&self, q: &Queue, dst: &Buffer, offset: u64) {
        q.write_buffer(dst, offset, bytemuck::cast_slice(&self.0));
    }
}
impl Gi {
    pub(crate) fn capture(&self, d: &Device, e: &mut CommandEncoder, result: BakeRequest) {
        let buffer = d.create_buffer(&BufferDescriptor {
            label: Some("GI bake"),
            size: BYTES,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        e.copy_buffer_to_buffer(&self.history[1 - self.side], 0, &buffer, 0, BYTES);
        let read = buffer.clone();
        e.map_buffer_on_submit(&buffer, MapMode::Read, .., move |status| {
            let bake = status.map_err(|e| e.to_string()).and_then(|_| {
                let bytes = read
                    .slice(..)
                    .get_mapped_range()
                    .map_err(|e| e.to_string())?;
                let mut rows = bytemuck::cast_slice::<u8, [f32; 4]>(&bytes).to_vec();
                if !rows[76..332]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .any(|pair| pair[0][3] > 0.)
                {
                    return Err("No valid probes. Reduce spacing or move the volume.".into());
                }
                rows[1][3] = 0.;
                Ok(Bake(rows))
            });
            let _ = result.set(bake);
        });
    }
}
#[test]
fn rejects_partial_bakes() {
    assert!(Bake::from_json("[]").is_err());
    let mut data = vec![[0.; 4]; WORDS];
    data[2][3] = 1.;
    data[3][1] = 128.;
    let json = Bake(data).to_json();
    assert_eq!(Bake::from_json(&json).unwrap().to_json(), json);
}

#[test]
fn restore_coarse_snapshot() {
    let mut data = vec![[0f32; 4]; 376];
    data[3][1] = 128.;
    data[2][3] = 1.;
    let block = 4 + 16 * 4 + 256 * 4;
    data[333 + block / 96][block / 24 % 4] = (1u32 << (block % 24)) as f32;
    let source = serde_json::to_string(&Snapshot {
        version: 1,
        probes: data,
    })
    .unwrap();
    let bake = Bake::from_json(&source).unwrap();
    assert_eq!(bake.0[377][0] as u32, 0x30003);
    assert_eq!(Bake::from_json(&bake.to_json()).unwrap().0, bake.0);
}
