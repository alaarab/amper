# Cosmetic variants

Register a skinned model and its material program once. Each `Scene::skinned_instance` can select a `MaterialVariantId` from `RenderSetup::register_material_variant`. The base model owns the mesh buffers, skeleton, shader, pipeline, alpha mode, culling and LODs. Instances with the same variant can batch. `Scene::mesh_variant` makes the same selection available to rigid models.

## Texture sets and tints

Pack each texture set as an APAK with textures and optional materials, leaving meshes, skin and clips empty. The materials use the base model's material indices. Each entry can supply base-color, normal and metallic-roughness maps, with absent maps inherited from the base material. The base primitive retains its UV transform, sampler and other scalar parameters. The renderer multiplies the base material color by the pack material's `base_color` and the variant's linear RGBA `tint`. A variant with `textures: None` applies its tint directly to the base material.

`MaterialVariant::extra_textures` can replace slots declared by the existing material module from group 1, binding 6 onward. Each entry is a texture index into the pack. Missing entries or unavailable indices inherit the module's views. This supports custom maps such as model masks and emissions with the same shader and bind-group layout. A missing or pending texture asset draws the base material until it becomes available.

Use an external `DataPath` and `Assets::reserve_path(path, None, false)` for each texture set. Register the descriptor using the returned `ModelId`. Call `Assets::load` only for the sets selected by the lobby or match, and use `Assets::model_complete` to track readiness. Use the same reserve/load flow for optional weapon models. Reservations retain path metadata. An unselected external pack has no source or decoded texture bytes and never reaches the renderer. The client calls `Assets::release_pixels` after upload under its normal pixel retention policy. Call `Assets::unload` when the last consumer releases a set. It drops CPU data, invalidates pending results and lets the renderer discard GPU textures and dependent bind groups at the next encode. The same reservation can be loaded again.

## Socket attachments and preview

Resolve a socket name with `Anim::socket_id` after the rig's model is registered. Submit a rigid weapon with `Scene::attach_mesh`, supplying the weapon model, rig, socket, socket-local transform and optional weapon material variant. The client resolves attachments after the final animation update, including pose hooks. The world transform is the published socket transform multiplied by the local transform. A missing socket skips the weapon draw. Standalone renderer users can call `Scene::resolve_sockets` with their published `Sockets` implementation.

Submit the same model, look and attachments to the scene returned by `PresentCx::render_target`. Both paths use the same material bindings and published poses. Preview targets use their existing opaque-pass lighting and compositing.

## Existing presentation inputs

`Look` and `InstancePayload` control the per-draw instance colour and effect inputs for custom materials. `Scene::set_world_look` applies the same payload to a static-world instance. `RenderSetup::set_material_module_with_textures` defines the shared shader, passes and default extra maps. The variant supplies alternate bindings for specific instances. `Anim` already imports named socket nodes and publishes their world transforms through `Sockets`.

Games choose effect tints through VFX recipe color sources such as cue, accent or tint, with `SpawnParams` and `LiveParams` supplying the colors. Effects can use `Anchor::Socket` with the same rig and socket. The game owns cosmetic selection and gameplay cue colors.
