//! What the GPU memory allocator holds, read on demand.

use serde::Serialize;

use crate::render::wgpu;

/// A summary of wgpu's allocator report: the memory blocks it reserved from the driver and the
/// resources placed in them.
///
/// D3D12 and Vulkan report; other backends have no allocator to ask. A block is one driver heap
/// (D3D12) or device memory allocation (Vulkan), of GPU-only, upload or readback memory; the
/// report does not say which. Resources the driver allocates outside a block (a swapchain, a
/// committed resource) are not in it.
///
/// Reading it locks the allocator and copies every allocation's name, so it costs time and heap
/// in proportion to the live buffers and textures: for a load screen, a bench or exit, not for
/// every frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GpuMemory {
    /// Bytes in all blocks.
    pub reserved_bytes: u64,
    /// Bytes of the blocks that resources occupy.
    pub allocated_bytes: u64,
    /// Driver block count before selecting the largest blocks.
    pub blocks: usize,
    /// Resource count across all reported blocks before truncation.
    pub allocations: usize,
    /// The largest blocks, largest first.
    pub largest_blocks: Vec<GpuBlock>,
    /// The largest resources, largest first.
    pub largest_allocations: Vec<GpuAllocation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
/// One driver memory reservation containing placed resources.
pub struct GpuBlock {
    /// Total bytes reserved for the block, including free space.
    pub size: u64,
    /// Sum of resource sizes in the block, in bytes.
    pub allocated_bytes: u64,
    /// Number of resources placed in this block.
    pub allocations: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
/// One named resource placed in a device memory block.
pub struct GpuAllocation {
    /// The resource's label.
    pub name: String,
    /// Bytes occupied by this resource.
    pub size: u64,
}

impl GpuMemory {
    /// Reads the device's allocator, keeping the `top` largest blocks and resources.
    pub fn read(device: &wgpu::Device, top: usize) -> Option<Self> {
        let report = device.generate_allocator_report()?;
        let mut largest_blocks: Vec<_> = report
            .blocks
            .iter()
            .map(|block| {
                let placed = &report.allocations[block.allocations.clone()];
                GpuBlock {
                    size: block.size,
                    allocated_bytes: placed.iter().map(|allocation| allocation.size).sum(),
                    allocations: placed.len(),
                }
            })
            .collect();
        largest_blocks.sort_by_key(|block| std::cmp::Reverse(block.size));
        largest_blocks.truncate(top);
        let blocks = report.blocks.len();
        let allocations = report.allocations.len();
        let mut largest = report.allocations;
        largest.sort_by_key(|allocation| std::cmp::Reverse(allocation.size));
        largest.truncate(top);
        Some(Self {
            reserved_bytes: report.total_reserved_bytes,
            allocated_bytes: report.total_allocated_bytes,
            blocks,
            allocations,
            largest_blocks,
            largest_allocations: largest
                .into_iter()
                .map(|allocation| GpuAllocation {
                    name: allocation.name,
                    size: allocation.size,
                })
                .collect(),
        })
    }

    /// One line for a log: the totals, then `size/allocated/count` per block and `"name":size`
    /// per resource.
    pub fn line(&self) -> String {
        use std::fmt::Write;
        let mut line = format!(
            "reserved_bytes={} allocated_bytes={} blocks={} allocations={} largest_blocks=",
            self.reserved_bytes, self.allocated_bytes, self.blocks, self.allocations
        );
        for (at, block) in self.largest_blocks.iter().enumerate() {
            let comma = if at == 0 { "" } else { "," };
            let _ = write!(
                line,
                "{comma}{}/{}/{}",
                block.size, block.allocated_bytes, block.allocations
            );
        }
        line.push_str(" largest_allocations=");
        for (at, allocation) in self.largest_allocations.iter().enumerate() {
            let comma = if at == 0 { "" } else { "," };
            let _ = write!(line, "{comma}{:?}:{}", allocation.name, allocation.size);
        }
        line
    }
}
