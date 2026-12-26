//! Room-scale XR. All poses use metres, Y up and negative Z forward.
use amper_input::{ActionId, Input};
use glam::{Mat4, Vec2};
use std::num::NonZeroU32;

/// OpenXR on Vulkan. Browsers use `webxr.mjs` instead. Builds for Apple systems use Metal and leave it out.
#[cfg(not(any(target_arch = "wasm32", target_vendor = "apple")))]
pub mod native;

#[derive(Default, Clone, Copy)]
/// Placement of the runtime's tracking space within the game world.
pub struct XrOrigin(
    /// Transform from tracking coordinates in metres to world coordinates.
    pub Mat4,
);
#[derive(Default, Clone, Copy)]
/// Tracked head pose and eye projections in the game's world frame.
pub struct XrCamera {
    /// World transform of the head, absent if position or orientation is invalid.
    pub head: Option<Mat4>,
    /// World-to-clip transforms for left then right eye, populated on renderable frames.
    pub clip_from_world: [Mat4; 2],
}
#[derive(Default, Clone, Copy)]
/// Tracking and grab state for one hand, including optional joint poses.
pub struct XrController {
    /// World pose of the active `grip` action while focused. Both position and orientation
    /// must be valid, but either may be inferred.
    pub grip: Option<Mat4>,
    /// The native runtime sets this only when the grip pose is valid and the grab action is pressed.
    pub grab: bool,
    /// EXT_hand_tracking order, including palm and wrist.
    pub joints: [Option<Mat4>; 26],
}
/// The current state of one game-defined action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    /// A button or other on/off input.
    Boolean(
        /// Whether it is pressed.
        bool,
    ),
    /// An analog input such as trigger pressure, from 0 to 1.
    Float(
        /// The current value.
        f32,
    ),
    /// A thumbstick or trackpad, each axis from -1 to 1.
    Vector2(
        /// The current position.
        Vec2,
    ),
    /// A tracked pose such as aim or grip, in the XR origin's space.
    Pose(
        /// The pose as a transform.
        Mat4,
    ),
}

#[derive(Default, Clone)]
/// Tracking, input and rendering state supplied for one XR update, even when drawing is skipped.
pub struct Frame {
    /// Active inputs by name for left and right. Invalid poses are omitted.
    pub actions: [std::collections::BTreeMap<String, Value>; 2],
    /// Whether the runtime currently grants the session input focus.
    pub focused: bool,
    /// Whether the runtime requests drawing and both eye poses are valid.
    pub renderable: bool,
    /// Head tracking and stereo transforms sampled for this frame.
    pub camera: XrCamera,
    /// Left, then right.
    pub controllers: [XrController; 2],
}
impl Frame {
    /// Write both actions every tick, including disconnected controllers.
    pub fn apply(&self, input: &mut Input, actions: [ActionId; 2]) {
        for (id, hand) in actions.into_iter().zip(&self.controllers) {
            input.set_action(id, hand.grip.is_some() && hand.grab, Vec2::ZERO);
        }
    }
}
#[derive(Default, Clone, Copy)]
/// Both eyes use the same resolution, scaled from the smaller recommended width and
/// the smaller recommended height across the two eyes.
pub enum Preset {
    /// Use half the recommended width and height.
    Low,
    #[default]
    /// Use three quarters of each recommended dimension by default.
    Medium,
    /// Use the recommended resolution.
    High,
}
impl Preset {
    /// Scales one pixel dimension, rounding down to at least one pixel.
    /// The multiplication saturates at `u32::MAX` before division by four.
    pub fn size(self, recommended: u32) -> u32 {
        (recommended.saturating_mul(match self {
            Self::Low => 2,
            Self::Medium => 3,
            Self::High => 4,
        }) / 4)
            .max(1)
    }
}
/// Two-eye view mask `0b11` when the device enables multiview with at least two views, otherwise
/// `None`.
pub fn multiview(device: &wgpu::Device) -> Option<NonZeroU32> {
    (device.features().contains(wgpu::Features::MULTIVIEW)
        && device.limits().max_multiview_view_count >= 2)
        .then(|| NonZeroU32::new(3).unwrap())
}
/// Persistent attachment views for one stereo swapchain image.
pub struct StereoTarget {
    views: Vec<wgpu::TextureView>,
    mask: Option<NonZeroU32>,
}
impl StereoTarget {
    /// Creates one multiview attachment or two per-eye views from a two-layer texture.
    ///
    /// # Panics
    /// An incompatible texture can trigger a wgpu validation panic.
    pub fn new(device: &wgpu::Device, target: &wgpu::Texture) -> Self {
        let mask = multiview(device);
        let count = if mask.is_some() { 2 } else { 1 };
        let views = (0..2 / count)
            .map(|eye| {
                target.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(if count == 2 {
                        wgpu::TextureViewDimension::D2Array
                    } else {
                        wgpu::TextureViewDimension::D2
                    }),
                    base_array_layer: eye,
                    array_layer_count: Some(count),
                    ..Default::default()
                })
            })
            .collect();
        Self { views, mask }
    }
    /// The first eye is zero for multiview. Supply matching two-layer
    /// depth views for scenes with depth-tested geometry.
    pub fn encode(
        &self,
        device: &wgpu::Device,
        clear: wgpu::Color,
        depth: Option<&Self>,
        mut draw: impl FnMut(&mut wgpu::RenderPass<'_>, u32),
    ) -> wgpu::CommandBuffer {
        let mut encoder = device.create_command_encoder(&Default::default());
        for (eye, view) in self.views.iter().enumerate() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                multiview_mask: self.mask,
                depth_stencil_attachment: depth.map(|d| wgpu::RenderPassDepthStencilAttachment {
                    view: &d.views[eye],
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            draw(&mut pass, eye as u32);
        }
        encoder.finish()
    }
}
