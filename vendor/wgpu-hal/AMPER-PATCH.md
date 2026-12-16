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
