//! A versioned zlib stream containing the placement and mip-major RGBA16F faces.
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use glam::Vec3;
use std::{
    io::Write,
    sync::{Arc, Mutex},
};

/// Placement, edge blending and capture resolution of a reflection probe.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeBox {
    /// World-space centre of the influence box.
    pub center: Vec3,
    /// Positive distances to the box faces along each world axis.
    pub half_extent: Vec3,
    /// Edge fade width in world units, from zero through the smallest half extent.
    pub blend: f32,
    /// Cubemap face width in pixels, a power of two from 2 through 256.
    pub resolution: u32,
}

fn finite(faces: &[u8]) -> bool {
    // All-ones exponent denotes infinity or NaN in binary16.
    faces.as_chunks::<2>().0.iter().all(|c| c[1] & 0x7c != 0x7c)
}

impl ProbeBox {
    /// Checks placement and resolution before encoding a probe.
    /// # Errors
    /// Rejects nonfinite coordinates, nonpositive extents, out-of-range blending or unsupported
    /// face sizes.
    pub fn validate(self) -> Result<(), String> {
        if !self.center.is_finite()
            || !self.half_extent.is_finite()
            || self.half_extent.min_element() <= 0.
            || !self.blend.is_finite()
            || !(0.0..=self.half_extent.min_element()).contains(&self.blend)
            || !self.resolution.is_power_of_two()
            || !(2..=256).contains(&self.resolution)
        {
            return Err("expected finite probe center, positive half extents, blend within smallest extent and power-of-two resolution 2..256".into());
        }
        Ok(())
    }
    fn bytes(self) -> usize {
        (0..=self.resolution.ilog2())
            .map(|m| 48 * (self.resolution as usize >> m).pow(2))
            .sum()
    }

    /// Encode little-endian RGBA16F, in mip order, +X -X +Y -Y +Z -Z.
    pub fn encode(self, faces: &[u8]) -> Result<Vec<u8>, String> {
        self.validate()?;
        if faces.len() != self.bytes() || !finite(faces) {
            return Err("invalid cubemap size or non-finite texel".into());
        }
        let mut out = ZlibEncoder::new(b"APR1".to_vec(), Compression::fast());
        serde_json::to_writer(&mut out, &self).map_err(|e| e.to_string())?;
        out.write_all(b"\n")
            .and_then(|_| out.write_all(faces))
            .and_then(|_| out.finish())
            .map_err(|e| e.to_string())
    }
}

/// Decoded local reflection cubemap with its prefiltered mip levels and placement.
#[derive(Clone, Debug)]
pub struct ReflectionProbe {
    pub(crate) bounds: ProbeBox,
    pub(crate) faces: Arc<[u8]>,
    refresh: Arc<Mutex<Refresh>>,
}

impl ReflectionProbe {
    /// Little-endian mip-major cubemap texels, in the order used by ProbeBox::encode.
    pub fn rgba16f(&self) -> &[u8] {
        &self.faces
    }
    /// Influence box and face resolution encoded with this probe.
    pub fn bounds(&self) -> ProbeBox {
        self.bounds
    }
    /// Decodes a compressed APR1 cubemap including its mip chain.
    /// # Errors
    /// Rejects malformed streams, invalid bounds, mismatched face data or nonfinite texels.
    pub fn decode(data: &[u8]) -> Result<Self, String> {
        let invalid = || "invalid reflection probe".to_string();
        let compressed = data.strip_prefix(b"APR1").ok_or_else(invalid)?;
        // Bound allocation before trusting the header, then require the full
        // zlib trailer. A Read adapter can report EOF on a truncated stream.
        let mut stream = Decompress::new(true);
        let mut prefix = [0u8; 512];
        let mut status = stream
            .decompress(compressed, &mut prefix, FlushDecompress::None)
            .map_err(|_| invalid())?;
        let prefix = &prefix[..stream.total_out() as usize];
        let split = prefix
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(invalid)?;
        let bounds: ProbeBox = serde_json::from_slice(&prefix[..split]).map_err(|_| invalid())?;
        bounds.validate()?;
        let initial = &prefix[split + 1..];
        let mut faces = vec![0; bounds.bytes() + 1];
        if initial.len() >= faces.len() {
            return Err(invalid());
        }
        faces[..initial.len()].copy_from_slice(initial);
        while status != Status::StreamEnd {
            let before = (stream.total_in(), stream.total_out());
            let offset = before.1 as usize - split - 1;
            if offset >= faces.len() {
                return Err(invalid());
            }
            status = stream
                .decompress(
                    &compressed[stream.total_in() as usize..],
                    &mut faces[offset..],
                    FlushDecompress::None,
                )
                .map_err(|_| invalid())?;
            if before == (stream.total_in(), stream.total_out()) {
                return Err(invalid());
            }
        }
        faces.pop();
        if stream.total_in() as usize != compressed.len()
            || stream.total_out() as usize != split + 1 + faces.len()
            || !finite(&faces)
        {
            return Err(invalid());
        }
        Ok(Self {
            bounds,
            faces: faces.into(),
            refresh: Default::default(),
        })
    }
}

// FIFO across boxes even with a single-face budget and continuous motion.
fn ticket() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Default)]
struct Refresh {
    revision: u64,
    started: u64,
    ticket: usize,
    dirty: bool,
    next: usize,
    staging: Vec<u8>,
    published: Option<Arc<[u8]>>,
}

impl ReflectionProbe {
    /// Invalidate this box for a changed world-space AABB. For motion, use
    /// the swept bounds. Clones (including those in renderers) share updates.
    pub fn invalidate(&self, min: Vec3, max: Vec3) {
        let b = self.bounds;
        if min.cmple(b.center + b.half_extent).all() && max.cmpge(b.center - b.half_extent).all() {
            let mut state = self.refresh.lock().unwrap();
            state.revision = state.revision.wrapping_add(1);
            if !state.dirty {
                state.dirty = true;
                state.ticket = ticket();
            }
        }
    }

    pub(crate) fn current(&self) -> Arc<[u8]> {
        self.refresh
            .lock()
            .unwrap()
            .published
            .clone()
            .unwrap_or_else(|| self.faces.clone())
    }

    fn capture_face(
        &self,
        capture: &mut impl FnMut(ProbeBox, usize) -> Result<Vec<u8>, String>,
    ) -> Result<bool, String> {
        let mut state = self.refresh.lock().unwrap();
        if !state.dirty {
            return Ok(false);
        }
        let revision = state.revision;
        let ticket_id = state.ticket;
        let face = state.next;
        drop(state);
        let data = capture(self.bounds, face)?;
        let size = self.bounds.bytes();
        if data.len() != size / 6 || !finite(&data) {
            return Err("expected one finite RGBA16F probe face with all mips".into());
        }
        state = self.refresh.lock().unwrap();
        if !state.dirty || state.ticket != ticket_id || state.next != face {
            return Ok(true);
        }
        if face == 0 {
            state.started = revision;
        }
        state.staging.resize(size, 0);
        let mut offset = 0;
        for mip in 0..=self.bounds.resolution.ilog2() {
            let bytes = 8 * (self.bounds.resolution as usize >> mip).pow(2);
            let start = 6 * offset + face * bytes;
            state.staging[start..start + bytes].copy_from_slice(&data[offset..offset + bytes]);
            offset += bytes;
        }
        state.next += 1;
        if state.next == 6 {
            state.published = Some(std::mem::take(&mut state.staging).into());
            state.dirty = state.started != state.revision;
            if state.dirty {
                state.ticket = ticket();
            }
            state.next = 0;
        }
        Ok(true)
    }
}

impl crate::Reflections {
    /// Call once before rendering. Supply one filtered face per callback,
    /// +X -X +Y -Y +Z -Z, little-endian RGBA16F from largest mip down to 1x1.
    /// Snapshot the scene at face zero and keep it fixed for that box through
    /// face five. Further invalidations coalesce into one subsequent capture.
    /// Returns the number of face captures charged across all boxes.
    pub fn refresh_probes(
        &self,
        device: &wgpu::Device,
        budget: usize,
        mut capture: impl FnMut(ProbeBox, usize) -> Result<Vec<u8>, String>,
    ) -> Result<usize, String> {
        if device.adapter_info().backend == wgpu::Backend::Gl {
            return Ok(0);
        }
        let mut used = 0;
        let mut pending = self.probes.each_ref().map(|slot| {
            slot.as_ref().and_then(|probe| {
                let state = probe.refresh.lock().unwrap();
                state.dirty.then_some((state.ticket, probe, 6 - state.next))
            })
        });
        pending.sort_by_key(|entry| entry.as_ref().map(|e| e.0));
        for (_, probe, remaining) in pending.into_iter().flatten() {
            for _ in 0..remaining.min(budget - used) {
                used += usize::from(probe.capture_face(&mut capture)?);
            }
        }
        Ok(used)
    }
}

#[test]
fn probe_roundtrip() {
    let b = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::ONE,
        blend: 0.2,
        resolution: 4,
    };
    let raw = vec![1; 48 * 21];
    let data = b.encode(&raw).unwrap();
    assert!(data.len() < raw.len());
    assert_eq!(&*ReflectionProbe::decode(&data).unwrap().faces, raw);
    assert!(ReflectionProbe::decode(&data[..data.len() / 2]).is_err());
    assert!(ReflectionProbe::decode(&data[..data.len() - 1]).is_err());
    let mut extra = data.clone();
    extra.push(0);
    assert!(ReflectionProbe::decode(&extra).is_err());
    assert!(b.encode(&vec![255; raw.len()]).is_err());
    assert!(ProbeBox { resolution: 3, ..b }.validate().is_err());
    assert!(ProbeBox { blend: 2., ..b }.validate().is_err());
}

#[test]
fn refresh_rejects_invalid_faces_and_transposes_mips() {
    let b = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::ONE,
        blend: 0.,
        resolution: 2,
    };
    let probe = ReflectionProbe::decode(&b.encode(&[0; 240]).unwrap()).unwrap();
    let dirty = || probe.invalidate(Vec3::ZERO, Vec3::ONE);
    dirty();
    assert!(probe.capture_face(&mut |_, _| Ok(vec![255; 40])).is_err());
    for i in 0..6 {
        assert!(Arc::ptr_eq(&probe.current(), &probe.faces));
        probe
            .capture_face(&mut |_, face| {
                assert_eq!(face, i);
                if face == 0 {
                    dirty(); // A change inside the first callback queues another snapshot.
                }
                Ok([vec![i as u8; 32], vec![10 + i as u8; 8]].concat())
            })
            .unwrap();
    }
    let data = probe.current();
    assert!(
        probe
            .capture_face(&mut |_, face| {
                assert_eq!(face, 0);
                Ok(vec![0; 40])
            })
            .unwrap()
    );
    assert!(Arc::ptr_eq(&probe.current(), &data));
    for i in 0..6 {
        assert_eq!(&data[i * 32..][..32], &[i as u8; 32]);
        assert_eq!(&data[192 + i * 8..][..8], &[10 + i as u8; 8]);
    }
}
