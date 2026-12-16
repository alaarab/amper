## Physics

- [ ] A general 3D physics engine: rigid, static and kinematic bodies, shapes including convex hulls and trimesh, joints, raycasts and shape casts, collision layers, and a character controller. Integrating Rapier is the fast path.
- [ ] Deterministic mode, so amper's rollback and prediction keep working, plus editor gizmos and an inspector for bodies and shapes.

## Scripting and iteration

- [ ] Hot-reloadable game code without restarting the editor or game (build on amper_dylib).
- [ ] An in-editor profiler (CPU frame, GPU passes, memory) and a debugger view (live scene tree and inspector of a running game).

## Rendering

- [ ] Browser capability launcher with WebGPU to WebGL2 fallback; colour and glow parity across tiers; baked diffuse lighting feeding PBR.
- [ ] Shadowed spot and point lights; automatic mesh LOD; occlusion culling; GPU particles.
- [ ] Real-time GI (SDFGI or VoxelGI class); a visual shader editor; clearcoat, subsurface and anisotropy; DOF, motion blur and TAA.

## Platform export

- [ ] One-command export for Android and iOS (#138), alongside desktop and web.
- [ ] Console-ready abstraction notes. Actual console SDKs wait for an owner decision.

## Engine and editor

- [ ] Navigation (navmesh bake, agents, avoidance, links)
- [ ] Audio effects, spatial audio and the audio bus dock
- [ ] 2D rendering (sprites, Camera2D, 2D lights, parallax)
- [ ] Tilemaps and the tilemap editor (autotile, iso and hex)
- [ ] 2D physics (CharacterBody2D, one-way platforms)
- [ ] Scripting for non-Rust developers, plus the script editor
- [ ] Editor plugin API and package format
- [ ] Editor breadth (scene tabs, Project Settings, Export, Import and FileSystem docks, command palette)
- [ ] Animation depth (IK, foot IK, ragdoll, skinned LOD, retarget UI)
- [ ] Accessibility (AccessKit, focus navigation, captions)
- [ ] XR (OpenXR, WebXR)
- [ ] Speed (build times, editor start under 1 s, hot reload of every asset, shader cache)
- [ ] Reusability (prefab variants and inheritance, overrides, packages)

## Tools and runtime

- [ ] Blockout: CSG shapes, GridMap, paths and splines
- [ ] Scattering and MultiMesh instancing, plus wind and water shaders
- [ ] Project manager and starter templates (3D, 2D platformer, top-down, multiplayer, VR)
- [ ] Built-in docs: F1 class reference generated from rustdoc, searchable in the editor
- [ ] Save system (serialization API, slots, versioned migration, cloud hooks)
- [ ] Text shaping (RTL, CJK, emoji, fallback), rich text and SDF fonts
- [ ] Video playback (cutscenes, video textures)
- [ ] Input (gamepad mapping DB, rumble, gestures, saved remapping UI)
- [ ] Cinematic timeline (cameras, animation, audio and events)
- [ ] Dedicated server export (headless)
- [ ] Crash reporting and opt-in, owner-owned telemetry
- [ ] Open-source readiness (API stability and deprecation policy, CONTRIBUTING, code of conduct, governance)
- [ ] Real-GPU testing on NVIDIA, AMD, Intel, Apple and mobile. Needs hardware or a cloud GPU runner

## Release checks

- [ ] Integrate in batches. Run the full release gate for each batch and review the complete editor workflow.
- [ ] Security review and fuzzing of accounts, tickets, lobby, the crash collector, plugins and scripting.
- [ ] Licence audit for the new dependencies, and regenerated notices.
- [ ] 0.3 migration guide, then migrate downstream clients to the 0.3 tag.
