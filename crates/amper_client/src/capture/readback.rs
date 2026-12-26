//! Padded GPU texture copies and CPU image readback.
use crate::{
    Error,
    headless::Image,
    render::wgpu::*,
    shell::gpu::{GpuDevice, extent},
};
use std::sync::mpsc::{Receiver, sync_channel};

pub(crate) struct Staging {
    size: [u32; 2],
    row_bytes: u32,
    buffer: Buffer,
    pending: Option<(SubmissionIndex, Receiver<Result<(), BufferAsyncError>>)>,
}

impl Staging {
    /// Allocate a padded RGBA readback buffer for a pixel extent.
    ///
    /// # Errors
    ///
    /// Rejects buffers larger than the device limit.
    ///
    /// # Panics
    ///
    /// Row alignment arithmetic can overflow for extreme widths.
    pub fn new(device: &Device, size: [u32; 2]) -> Result<Self, Error> {
        let row_bytes = (size[0] * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
        let bytes = u64::from(row_bytes) * u64::from(size[1]);
        if bytes > device.limits().max_buffer_size {
            return Err(format!("readback for {size:?} exceeds the GPU buffer limit").into());
        }
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("capture staging"),
            size: bytes,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            size,
            row_bytes,
            buffer,
            pending: None,
        })
    }

    /// Queue a texture copy and asynchronous map for later reading.
    ///
    /// # Panics
    ///
    /// Debug builds reject reuse before the previous submission has been read.
    pub fn submit(&mut self, gpu: &GpuDevice, texture: &Texture) {
        debug_assert!(self.pending.is_none());
        let mut commands = gpu
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("capture copy"),
            });
        commands.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.row_bytes),
                    rows_per_image: None,
                },
            },
            extent(self.size),
        );
        let (send, receive) = sync_channel(1);
        commands.map_buffer_on_submit(&self.buffer, MapMode::Read, .., move |result| {
            let _ = send.send(result);
        });
        self.pending = Some((gpu.queue.submit([commands.finish()]), receive));
    }

    /// Wait for the pending copy and remove row padding from the image.
    ///
    /// # Errors
    ///
    /// Reports device polling, mapping and channel failures. Also fails once the device is lost
    /// or out of memory, because the copied picture may then be black or incomplete.
    ///
    /// # Panics
    ///
    /// Panics without a pending submission.
    pub fn read(&mut self, gpu: &GpuDevice) -> Result<Image, Error> {
        let (submission, receive) = self.pending.take().expect("submitted capture copy");
        let result = self.read_mapped(&gpu.device, submission, receive);
        self.buffer.unmap();
        gpu.health.check()?;
        result
    }

    fn read_mapped(
        &self,
        device: &Device,
        submission: SubmissionIndex,
        receive: Receiver<Result<(), BufferAsyncError>>,
    ) -> Result<Image, Error> {
        // Wait for this copy while subsequent frames can remain queued.
        device.poll(PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(10)),
        })?;
        receive.recv_timeout(std::time::Duration::from_secs(1))??;
        let slice = self.buffer.slice(..);
        let image = slice.get_mapped_range().map(|data| {
            let [width, height] = self.size;
            let stride = width as usize * 4;
            let mut rgba = Vec::with_capacity(stride * height as usize);
            for row in data.chunks_exact(self.row_bytes as usize) {
                rgba.extend_from_slice(&row[..stride]);
            }
            Image {
                width,
                height,
                rgba,
            }
        });
        Ok(image?)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn failed_read_unmaps_staging_for_the_next_frame() -> Result<(), Error> {
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = Backends::VULKAN;
        let instance = Instance::new(desc);
        let gpu = pollster::block_on(GpuDevice::new(&instance, None, true))?;
        let mut staging = Staging::new(&gpu.device, [1, 1])?;
        // Simulate loss of the completion receiver after the callback mapped the slot.
        let submission = gpu.queue.submit([]);
        staging.buffer.map_async(MapMode::Read, .., |_| {});
        gpu.device.poll(PollType::wait_indefinitely())?;
        let (send, receive) = sync_channel(1);
        drop(send);
        staging.pending = Some((submission, receive));
        assert!(staging.read(&gpu).is_err());

        let source = gpu.device.create_texture(&TextureDescriptor {
            label: Some("readback reuse"),
            size: extent([1, 1]),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            source.as_image_copy(),
            &[130, 170, 200, 255],
            TexelCopyBufferLayout::default(),
            extent([1, 1]),
        );
        staging.submit(&gpu, &source);
        assert_eq!(staging.read(&gpu)?.rgba, [130, 170, 200, 255]);

        // Films and screenshots all read here, so none takes a failed device's picture.
        staging.submit(&gpu, &source);
        gpu.health.lose_context();
        assert!(staging.read(&gpu).is_err());
        Ok(())
    }
}

/// Saves a presented surface as PNG, for `amper agent`.
#[cfg(all(feature = "agent", debug_assertions, not(target_arch = "wasm32")))]
pub(crate) fn save_surface(
    gpu: &GpuDevice,
    texture: &Texture,
    path: &std::path::Path,
) -> Result<(), Error> {
    use crate::render::wgpu::{TextureFormat, TextureUsages};
    if !texture.usage().contains(TextureUsages::COPY_SRC) {
        return Err("this window's surface cannot be read; run the game headless".into());
    }
    let mut staging = Staging::new(&gpu.device, [texture.width(), texture.height()])?;
    staging.submit(gpu, texture);
    let mut image = staging.read(gpu)?;
    match texture.format().remove_srgb_suffix() {
        TextureFormat::Bgra8Unorm => {
            for pixel in image.rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        TextureFormat::Rgba8Unorm => (),
        _ => return Err("a screenshot needs an RGBA8 or BGRA8 surface".into()),
    }
    for pixel in image.rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    image.save_png(path)
}
