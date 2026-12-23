# DX12 shader persistence

wgpu-hal 30.0.2 keeps compiled HLSL in memory only. Its DX12 pipeline
cache cannot restore bytecode on the next launch. Amper patches crates.io
at the workspace root to avoid recompiling unchanged shaders.

The DX12 module exposes an optional process-wide storage hook. On a memory
miss, device.rs keys bytecode by compiler, flags, shader inputs and HAL
version. DXIL passthrough bypasses the hook. The caller owns persistence
and integrity checks. Bump the key format when compiler inputs change.

When upstream supports persistent DX12 bytecode, migrate the client to that
API, remove the workspace patch and exclusion, delete this directory, refresh
Cargo.lock and regenerate third-party notices. Check cold and warm launches
and the disabled setting on Windows.

# GL pipelines without waiting

wgpu-hal 30.0.2 asks for a shader's compile result right after starting it, and
for the link result right after that. Each question blocks until the driver is
done, tens of milliseconds a pipeline in a browser. The GL module now asks once,
after the link. Shader logs are read only when the link failed.

`without_waiting` in lib.rs lets a caller start a pipeline, get a failure marked
"still compiling" and repeat the creation in a later frame. It uses
`KHR_parallel_shader_compile`. Without that extension, creation waits as before.
An ordinary creation finishes a program that was already started. The code is in
`start_program`, `finish_program` and `create_pipeline` of gles/device.rs.

When wgpu offers asynchronous pipeline creation on GL, move
`LazyPipeline::poll` in amper_render to it and remove this part.

# Shadow lookups in Firefox on Windows

Firefox's Direct3D translator refuses `textureLod` on a `sampler2DShadow` inside a
loop it cannot unroll. When the browser names Direct3D as its renderer,
gles/shadow_level.rs writes a level 0 lookup as `textureGrad` with zero gradients.
Remove it when naga writes flat shadow maps that way, as it does for cubes and arrays.
