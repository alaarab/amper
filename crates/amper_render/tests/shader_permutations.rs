use amper_render::{MaterialModule, MaterialPass, MaterialPhase::*, PostProcess, Preset};
use naga::{EntryPoint, Module, ShaderStage, back, valid};

const SHARED: &str = include_str!("golden/standin/shared.wgsl");

#[test]
fn default_and_stand_in_materials_compile_for_each_backend() {
    let actor = MaterialModule {
        label: "actor".into(),
        source: [SHARED, include_str!("golden/standin/actor.wgsl")]
            .join("\n")
            .into(),
        passes: vec![
            MaterialPass::new(Opaque, "mesh_vertex", Some("actor")),
            MaterialPass::new(Outline, "outline_vertex", Some("outline")),
            MaterialPass::new(Silhouette, "mesh_vertex", Some("occluded")),
            MaterialPass::new(SceneDepth, "mesh_vertex", Some("depth_only")),
            MaterialPass::new(Shadow, "shadow_vertex", None),
        ],
        textures: vec![],
    };
    let marker = MaterialModule {
        label: "marker".into(),
        source: [SHARED, include_str!("golden/standin/marker.wgsl")]
            .join("\n")
            .into(),
        passes: vec![MaterialPass::new(
            Transparent,
            "marker_vertex",
            Some("marker"),
        )],
        textures: vec![],
    };
    let default = MaterialModule {
        label: "default".into(),
        source: include_str!("../shaders/default_material.wgsl").into(),
        passes: vec![
            MaterialPass::new(Opaque, "mesh_vertex", Some("forward")),
            MaterialPass::new(Shadow, "shadow_vertex", Some("shadow_mask")),
        ],
        textures: vec![],
    };

    let emissive = MaterialModule {
        label: "emissive".into(),
        source: concat!(
            include_str!("../shaders/default_material.wgsl"),
            include_str!("../shaders/debug_default_material.wgsl"),
            include_str!("../shaders/emissive_material.wgsl"),
        )
        .into(),
        passes: vec![MaterialPass::new(
            Opaque,
            "mesh_vertex",
            Some("emissive_forward"),
        )],
        textures: vec![],
    };

    let stylised = MaterialModule {
        label: "stylised".into(),
        source: concat!(
            include_str!("../shaders/default_material.wgsl"),
            include_str!("../shaders/stylised.wgsl"),
            include_str!("../shaders/stylised_ink.wgsl"),
        )
        .into(),
        passes: ["stylised_forward", "stylised_solid", "toon_ink"]
            .map(|fragment| MaterialPass::new(Opaque, "mesh_vertex", Some(fragment)))
            .into(),
        textures: vec![],
    };
    compiles(&stylised, Preset::Mobile);
    let mobile = PostProcess {
        smooth_edges: true,
        dither: true,
        ..Default::default()
    }
    .wgsl_source(Preset::Mobile);
    let (module, info) = validate("mobile post", &mobile);
    for entry in &module.entry_points {
        translate("mobile post", &module, &info, entry, false);
        write_glsl("mobile post", &module, &info, entry);
    }

    for (preset, terrain_source) in [
        (
            Preset::High,
            include_str!("golden/standin/terrain_high.wgsl"),
        ),
        (
            Preset::Medium,
            include_str!("golden/standin/terrain_medium.wgsl"),
        ),
    ] {
        let terrain = MaterialModule {
            label: "terrain".into(),
            source: [SHARED, terrain_source].join("\n").into(),
            passes: vec![MaterialPass::new(Opaque, "mesh_vertex", Some("terrain"))],
            textures: vec![],
        };
        for descriptor in [&default, &emissive, &stylised, &actor, &terrain, &marker] {
            compiles(descriptor, preset);
        }

        let post = PostProcess {
            ldr_grade: Some(include_str!("golden/standin/grade.wgsl").into()),
            ..Default::default()
        }
        .wgsl_source(preset);
        let smoothed = PostProcess {
            smooth_edges: true,
            dither: true,
            ..Default::default()
        }
        .wgsl_source(preset);
        let (module, info) = validate("smoothed post", &smoothed);
        for entry in &module.entry_points {
            translate("smoothed post", &module, &info, entry, false);
            write_glsl("smoothed post", &module, &info, entry);
        }
        let (module, info) = validate("post", &post);
        assert!(
            module
                .entry_points
                .iter()
                .any(|entry| entry.name == "present")
        );
        for entry in &module.entry_points {
            translate("post", &module, &info, entry, false);
            write_glsl("post", &module, &info, entry);
        }
    }
}

#[test]
fn screen_effects_compile_for_each_backend() {
    for (name, effect) in [
        ("shadow debug", include_str!("../shaders/shadow_debug.wgsl")),
        (
            "SSAO",
            concat!(
                include_str!("../shaders/depth_reconstruct.wgsl"),
                include_str!("../shaders/depth_load.wgsl"),
                include_str!("../shaders/ssao.wgsl")
            ),
        ),
        (
            "GTAO",
            concat!(
                include_str!("../shaders/depth_reconstruct.wgsl"),
                include_str!("../shaders/depth_load.wgsl"),
                include_str!("../shaders/ssao.wgsl"),
                include_str!("../shaders/gtao.wgsl")
            ),
        ),
        (
            "probes",
            concat!(
                include_str!("../shaders/depth_reconstruct.wgsl"),
                include_str!("../shaders/depth_load.wgsl"),
                include_str!("../shaders/reflections.wgsl")
            ),
        ),
        ("screen multiply", include_str!("../shaders/multiply.wgsl")),
    ] {
        let source = [
            include_str!("../shaders/fullscreen.wgsl"),
            include_str!("../shaders/frame_effects.wgsl"),
            effect,
        ]
        .join("\n");
        let (module, info) = validate(name, &source);
        for entry in &module.entry_points {
            translate(name, &module, &info, entry, false);
            write_glsl(name, &module, &info, entry);
        }
    }
}

/// Validates a material for `preset` with each joint palette layout, finds the entry points
/// its passes name and translates every entry point for the native backends.
fn compiles(descriptor: &MaterialModule, preset: Preset) {
    for texture_palette in [false, true] {
        let source = descriptor.wgsl_source(preset, texture_palette);
        let name = format!("{preset:?}/{}", descriptor.label);
        let (module, info) = validate(&name, &source);
        for pass in &descriptor.passes {
            let entries = [
                (ShaderStage::Vertex, Some(pass.vertex)),
                (ShaderStage::Fragment, pass.fragment),
            ];
            for (stage, entry) in entries {
                let Some(entry) = entry else { continue };
                assert!(
                    module
                        .entry_points
                        .iter()
                        .any(|ep| ep.name == entry && ep.stage == stage),
                    "{name} / {:?}: missing {stage:?} entry {entry}",
                    pass.phase
                );
            }
        }
        for entry in &module.entry_points {
            translate(&name, &module, &info, entry, texture_palette);
        }
    }
}

#[test]
fn the_primitive_materials_compile_for_each_backend_with_the_whole_look() {
    use amper_render::primitives::{Accents, lit_material_with, unlit_material};

    let lit = lit_material_with(Accents {
        flash: [1.0, 0.93, 0.65],
        rim: [0.55, 0.72, 1.0],
        dissolve_edge: [1.0, 0.5, 0.25],
    });
    let unlit = unlit_material([1.0; 3]);
    for material in [&lit, &unlit] {
        // The dissolve needs its own depth passes, so a hole in the picture is a hole in
        // SSAO and scene depth too.
        let phases: Vec<_> = material.passes.iter().map(|pass| pass.phase).collect();
        assert_eq!(phases, [Opaque, SceneDepth, DepthNormals]);
        for preset in [Preset::High, Preset::Medium] {
            compiles(material, preset);
        }
    }
}

fn validate(name: &str, source: &str) -> (Module, valid::ModuleInfo) {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|error| panic!("{name}: {}", error.emit_to_string(source)));
    let info = valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
        .validate(&module)
        .unwrap_or_else(|error| panic!("{name}: {}", error.emit_to_string(source)));
    (module, info)
}

fn translate(name: &str, module: &Module, info: &valid::ModuleInfo, entry: &EntryPoint, gl: bool) {
    if gl {
        write_glsl(name, module, info, entry);
        return;
    }

    // WebGPU consumes WGSL, validated above. Check the native translations too.
    back::spv::write_vec(
        module,
        info,
        &back::spv::Options {
            fake_missing_bindings: true,
            ..Default::default()
        },
        Some(&back::spv::PipelineOptions {
            shader_stage: entry.stage,
            entry_point: entry.name.clone(),
        }),
    )
    .unwrap_or_else(|error| panic!("{name}/{} (SPIR-V): {error}", entry.name));

    let mut hlsl = String::new();
    let options = back::hlsl::Options {
        fake_missing_bindings: true,
        ..Default::default()
    };
    let pipeline = back::hlsl::PipelineOptions {
        entry_point: Some((entry.stage, entry.name.clone())),
    };
    back::hlsl::Writer::new(&mut hlsl, &options, &pipeline)
        .write(module, info, None)
        .unwrap_or_else(|error| panic!("{name}/{} (HLSL): {error}", entry.name));

    let pipeline = back::msl::PipelineOptions {
        entry_point: Some((entry.stage, entry.name.clone())),
        ..Default::default()
    };
    let (_, translation) =
        back::msl::write_string(module, info, &back::msl::Options::default(), &pipeline)
            .unwrap_or_else(|error| panic!("{name}/{} (MSL): {error}", entry.name));
    assert!(
        translation.entry_point_names.iter().any(Result::is_ok),
        "{name}/{} (MSL): {:?}",
        entry.name,
        translation.entry_point_names
    );
}

fn write_glsl(name: &str, module: &Module, info: &valid::ModuleInfo, entry: &EntryPoint) {
    let options = back::glsl::Options {
        version: back::glsl::Version::new_gles(300),
        ..Default::default()
    };
    let pipeline = back::glsl::PipelineOptions {
        shader_stage: entry.stage,
        entry_point: entry.name.clone(),
        multiview: None,
    };
    back::glsl::Writer::new(
        &mut String::new(),
        module,
        info,
        &options,
        &pipeline,
        Default::default(),
    )
    .and_then(|mut writer| writer.write())
    .unwrap_or_else(|error| panic!("{name}/{} (GLSL ES): {error}", entry.name));
}

#[test]
fn extreme_outline_width_keeps_the_material_valid() {
    let material = MaterialModule::stock_opaque().with_screen_outline(f32::MAX, [0.; 3]);
    validate("outline", &material.wgsl_source(Preset::Medium, true));
}

#[test]
fn image_meter_web_backends() {
    let shared = concat!(
        include_str!("../shaders/ev.wgsl"),
        include_str!("../shaders/exposure.wgsl")
    );
    let compute = [shared, include_str!("../shaders/meter.wgsl")].join("\n");
    validate("compute meter", &compute);
    let fallback = [
        include_str!("../shaders/fullscreen.wgsl"),
        shared,
        include_str!("../shaders/meter_gl.wgsl"),
    ]
    .join("\n");
    let (module, info) = validate("fragment meter", &fallback);
    for entry in &module.entry_points {
        write_glsl("fragment meter", &module, &info, entry);
    }
}
