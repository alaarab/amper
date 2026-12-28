//! The lit materials' fragment shaders as the Metal source wgpu writes for a Mac or an iPhone, with a
//! manifest of the pipelines to build. `ci/metal-check.sh` compiles them on a Mac. Apple's compiler
//! can crash on a shader that naga and every other backend accept, so without that step this only
//! proves naga writes the source.

use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf};

use amper_render::{MaterialModule, Preset};
use naga::{
    AddressSpace, Binding, Module, ShaderStage, TypeInner,
    back::msl,
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, ModuleInfo, ValidationFlags, Validator},
};

/// The binding slots only have to be free and within Metal's limits: the layout picks others in the
/// engine, which does not change the code Apple compiles.
fn resources(module: &Module) -> msl::EntryPointResources {
    let mut out = msl::EntryPointResources::default();
    let (mut buffers, mut textures, mut samplers) = (0, 0, 0);
    let next = |slot: &mut u8| {
        *slot += 1;
        *slot - 1
    };
    for (_, global) in module.global_variables.iter() {
        let Some(binding) = global.binding else {
            continue;
        };
        let mut target = msl::BindTarget::default();
        match (global.space, &module.types[global.ty].inner) {
            (AddressSpace::Handle, TypeInner::Sampler { .. }) => {
                target.sampler = Some(msl::BindSamplerTarget::Resource(next(&mut samplers)));
            }
            (AddressSpace::Handle, _) => target.texture = Some(next(&mut textures)),
            _ => target.buffer = Some(next(&mut buffers)),
        }
        out.resources.insert(binding, target);
    }
    out.sizes_buffer = Some(buffers);
    out
}

/// Outputs without inputs, so that a pipeline needs no vertex buffer. Only the fragment shaders are under test.
const VERTEX: &str = "\n@vertex fn metal_check_vertex() -> Fragment { return Fragment(); }\n";

/// One entry point with the options wgpu-hal passes for a checked shader module.
fn metal(module: &Module, info: &ModuleInfo, stage: ShaderStage, entry: &str) -> (String, String) {
    let selected = (stage, entry.to_owned());
    let (module, info) = naga::back::pipeline_constants::process_overrides(
        module,
        info,
        Some((stage, entry)),
        &Default::default(),
    )
    .unwrap();
    let restrict = BoundsCheckPolicy::Restrict;
    let options = msl::Options {
        lang_version: (3, 1),
        per_entry_point_map: BTreeMap::from([(entry.to_owned(), resources(&module))]),
        fake_missing_bindings: false,
        bounds_check_policies: BoundsCheckPolicies {
            index: restrict,
            buffer: restrict,
            image_load: restrict,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory: true,
        force_loop_bounding: true,
        emit_int_div_checks: true,
        ..Default::default()
    };
    let pipeline = msl::PipelineOptions {
        entry_point: Some(selected),
        ..Default::default()
    };
    let (source, translation) = msl::write_string(&module, &info, &options, &pipeline)
        .unwrap_or_else(|error| panic!("{entry}: {error}"));
    let name = translation.entry_point_names[0].clone().unwrap();
    (source, name)
}

#[test]
fn lit_materials_translate_to_metal() {
    let stock = include_str!("../shaders/default_material.wgsl");
    let emissive = [
        stock,
        include_str!("../shaders/debug_default_material.wgsl"),
        include_str!("../shaders/emissive_material.wgsl"),
    ]
    .concat();
    let standin = |source| [include_str!("golden/standin/shared.wgsl"), source].join("\n");
    let reflections = |source: &str| {
        let on = source.replace("const SSR_RECEIVER = false;", "const SSR_RECEIVER = true;");
        assert_ne!(on, source);
        on
    };
    let stylised = [
        stock,
        include_str!("../shaders/stylised.wgsl"),
        include_str!("../shaders/stylised_ink.wgsl"),
    ]
    .concat();
    let materials = [
        ("stylised", stylised),
        ("stock", stock.to_owned()),
        ("stock-reflections", reflections(stock)),
        ("emissive", emissive.clone()),
        ("emissive-reflections", reflections(&emissive)),
        ("actor", standin(include_str!("golden/standin/actor.wgsl"))),
        (
            "terrain",
            standin(include_str!("golden/standin/terrain_high.wgsl")),
        ),
    ];

    let dir = std::env::var_os("AMPER_METAL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("metal-check"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = String::new();
    for (label, source) in materials {
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            let material = MaterialModule {
                label: label.into(),
                source: source.clone().into(),
                passes: Vec::new(),
                textures: Vec::new(),
            };
            let wgsl = material.wgsl_source(preset, false) + VERTEX;
            let module = naga::front::wgsl::parse_str(&wgsl)
                .unwrap_or_else(|error| panic!("{label}: {}", error.emit_to_string(&wgsl)));
            let info = Validator::new(ValidationFlags::all(), Capabilities::all())
                .validate(&module)
                .unwrap_or_else(|error| panic!("{label}: {}", error.emit_to_string(&wgsl)));
            let stem = format!("{label}-{preset:?}").to_lowercase();
            let (vertex, vertex_name) =
                metal(&module, &info, ShaderStage::Vertex, "metal_check_vertex");
            std::fs::write(dir.join(format!("{stem}.vertex.metal")), vertex).unwrap();
            for entry in &module.entry_points {
                if entry.stage != ShaderStage::Fragment {
                    continue;
                }
                let (fragment, name) = metal(&module, &info, entry.stage, &entry.name);
                let file = format!("{stem}.{}.metal", entry.name);
                std::fs::write(dir.join(&file), fragment).unwrap();
                let targets = entry.function.result.as_ref().map_or(0, |result| {
                    match &module.types[result.ty].inner {
                        TypeInner::Struct { members, .. } => members
                            .iter()
                            .filter(|m| matches!(m.binding, Some(Binding::Location { .. })))
                            .count(),
                        _ => usize::from(matches!(result.binding, Some(Binding::Location { .. }))),
                    }
                });
                writeln!(
                    manifest,
                    "{stem}.vertex.metal {vertex_name} {file} {name} {targets}"
                )
                .unwrap();
            }
        }
    }
    assert!(manifest.contains("stock-high.forward.metal"));
    std::fs::write(dir.join("manifest.txt"), manifest).unwrap();
}
