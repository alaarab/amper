//! Sample only when the previous readback has finished. Never wait on the CPU.
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use wgpu::*;

pub(super) struct Timer {
    query: QuerySet,
    resolved: Buffer,
    staging: Buffer,
    sample: Arc<AtomicU32>,
    elapsed_ns: Arc<AtomicU32>,
}
impl Timer {
    /// Allocates timestamp queries and readback buffers when the device supports GPU timing.
    pub fn new(d: &Device) -> Option<Self> {
        if !d.features().contains(Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |usage| {
            d.create_buffer(&BufferDescriptor {
                label: Some("GI timestamps"),
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            query: d.create_query_set(&QuerySetDescriptor {
                label: Some("GI"),
                ty: QueryType::Timestamp,
                count: 2,
            }),
            resolved: buffer(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC),
            staging: buffer(BufferUsages::COPY_DST | BufferUsages::MAP_READ),
            sample: Arc::default(),
            elapsed_ns: Arc::default(),
        })
    }
    /// Last measured GPU interval in nanoseconds, zero before the first sample.
    pub fn elapsed_ns(&self) -> u32 {
        self.elapsed_ns.load(Ordering::Acquire)
    }
    /// Checks whether another sample can start and smooths the per-probe microsecond estimate
    /// from completed work.
    pub fn ready(&self, estimate: &mut u32) -> bool {
        let us = self.sample.load(Ordering::Acquire);
        if us == u32::MAX {
            return false;
        }
        if us > 0 {
            *estimate = (3 * *estimate + us.clamp(1, 1000)).div_ceil(4);
        }
        true
    }
    /// Marks the beginning and end of a compute pass for timing.
    pub fn writes(&self) -> ComputePassTimestampWrites<'_> {
        ComputePassTimestampWrites {
            query_set: &self.query,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }
    /// Resolves both timestamps and schedules a nonblocking readback to estimate cost per
    /// probe.
    pub fn finish(&self, e: &mut CommandEncoder, q: &Queue, batch: u32) {
        e.resolve_query_set(&self.query, 0..2, &self.resolved, 0);
        e.copy_buffer_to_buffer(&self.resolved, 0, &self.staging, 0, 16);
        let period = q.get_timestamp_period();
        let staging = self.staging.clone();
        let sample = self.sample.clone();
        let elapsed = self.elapsed_ns.clone();
        sample.store(u32::MAX, Ordering::Release);
        e.map_buffer_on_submit(&self.staging, MapMode::Read, .., move |r| {
            let mut us = 0;
            if r.is_ok() {
                if let Ok(data) = staging.slice(..).get_mapped_range() {
                    let [a, b] = bytemuck::pod_read_unaligned::<[u64; 2]>(&data);
                    if b > a {
                        elapsed.store(((b - a) as f32 * period) as u32, Ordering::Release);
                        us = ((b - a) as f32 * period / (batch as f32 * 1000.))
                            .ceil()
                            .clamp(1., 1000.) as u32;
                    }
                }
                staging.unmap();
            }
            sample.store(us, Ordering::Release);
        });
    }
}
