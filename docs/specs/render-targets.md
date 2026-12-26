# Render targets

A render target renders an independent scene into a texture that an image widget
can display in the same frame. Sizes are physical pixels and independent of the
main view's render scale.

```rust
// amper_render
pub struct TargetId(pub u32);
pub struct TargetView {
    pub view: Mat4,
    pub projection: Mat4,
    pub eye: Vec3,
    pub clear: wgpu::Color,
    pub lighting: Option<LightingFrame>,
}
pub struct TargetFrame<'a> {
    pub view: TargetView,
    pub time: FrameTime,
    pub scene: &'a Scene,
    pub palettes: &'a PaletteArena,
}
pub struct TargetBatchItem<'a> {
    pub target: &'a mut RenderTarget,
    pub view: TargetView,
    pub scene: &'a Scene,
}
pub struct MainView<'a> {
    pub output: &'a TextureView,
    pub frame: &'a FrameGpu<'a>,
    pub assets: &'a Assets,
    pub overlays: SceneOverlays<'a>,
}

impl Renderer {
    pub fn create_target(&mut self, gpu: &GpuCx<'_>, size: [u32; 2])
        -> Result<RenderTarget, Error>;
    pub fn resize_target(&mut self, gpu: &GpuCx<'_>, target: &mut RenderTarget,
        size: [u32; 2]) -> Result<(), Error>;
    pub fn encode_target(&mut self, gpu: &GpuCx<'_>, encoder: &mut CommandEncoder,
        target: &mut RenderTarget, frame: &TargetFrame<'_>, assets: &Assets)
        -> Result<usize, Error>;
    pub fn encode_with_targets<'a>(&mut self, gpu: &GpuCx<'_>, encoder: &mut CommandEncoder,
        main: MainView<'_>, targets: impl IntoIterator<Item = TargetBatchItem<'a>>)
        -> Result<usize, Error>;
}
impl RenderTarget {
    pub fn size(&self) -> [u32; 2];
    pub fn color(&self) -> &TextureView;
}

// amper_client and amper_ui
impl PresentCx<'_> {
    pub fn render_target(&mut self, id: TargetId, size: [u32; 2], view: TargetView)
        -> &mut Scene;
    pub fn remove_render_target(&mut self, id: TargetId);
}
impl Ui {
    pub fn register_target_image(&mut self, name: &str, id: TargetId);
    pub fn upload_with_targets<'a>(&mut self, gpu: &GpuCx<'_>,
        color: impl FnMut(TargetId) -> Option<&'a TextureView>);
}
```

Submit the model and pedestal using the regular `mesh` or `skinned` calls on
the returned scene. Its submissions reset once a frame has drawn them. A frame
that is not drawn (hidden window, no surface image, renderer not ready) keeps
them for the next one. Submitting the target again replaces what waits, so a
target holds one submission at most. A frame that fails to encode drops it.

Rigs are not copied. A submission that waited is drawn with the poses of the
frame that draws it, its socket attachments included. A rig that was removed or
is not seen publishes no palette, so its models are left out; rig IDs are not
reused, so no other rig can take its place. An unloaded model or a dropped
static world is left out the same way. A game that removes a rig after its
portrait waits until `cx.render_target_waits` is false.

Main-scene draws still go to `cx.scene`. Repeat the call with the panel's pixel size to render each frame
and resize as needed. An idle target retains its last image. Remove it when
the panel is finished with it. Use the registered name in an image or icon node
or in its existing model binding. The node stretches the image to its rect and
uses its normal clip and opacity. Image nodes apply their radius to the panel
background. Target pixels also support the node radius. Nine-slice applies to
atlas images.

Target passes run before the main view and its UI overlay. Each target clears
its own color and depth, draws opaque and alpha-masked geometry, resolves
preset MSAA, and applies the main view's tone mapping and grading with alpha
preserved. The clear uses straight linear RGBA. Target output is filterable
premultiplied RGBA8UnormSrgb, sampled directly by the UI, so sampling returns
linear premultiplied values like the main view's surface. The renderer shares
models, materials, pipelines and post settings. `encode_target` is
self-contained: it uses the target's own palette storage, uploads what its view
needs and can be submitted without the main view. `encode_with_targets` takes
one `FrameGpu` for the main view and encodes the shared batch plus the main view
into the caller's command stream, so both use one arena and one palette upload.
Targets otherwise keep separate textures, frame uniforms and instance buffers,
so a low-level caller that encodes targets independently cannot have queue writes
for one view overwrite another view's inputs. The client uses the same published
animation poses for both views. A target can override directional and ambient
lighting, otherwise it inherits the main scene's lighting. Point lights are
submitted to the target scene.

WebGL2 uses the renderer's Medium preset and texture-backed joint palettes.
High uses the existing four-sample color resolve on WebGPU and native. A target
belongs to the renderer that created it. Invalid sizes return an error. After
a renderer rebuild on the same device, such as a quality change, the client
keeps showing the finished pictures and recreates targets when they are next
submitted. A lost device loses the pictures.

Preview passes omit shadows, SSAO, bloom, outlines, blended material passes,
multiply effects, VFX and capture masks. A low-level caller encodes each target
at most once per queue submission.
