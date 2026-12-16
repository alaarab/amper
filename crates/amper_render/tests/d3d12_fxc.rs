//! Every amper shader module through the HLSL wgpu writes for D3D12. The test writes the HLSL and a
//! manifest, and compiles them with FXC when `AMPER_FXC` names the driver (see `amper_render::fxc`).
//! `ci/fxc-check.sh` builds the driver, passes extra WGSL in `AMPER_FXC_EXTRA` and compiles on a WSL
//! host. Without FXC (CI's full lane) this only proves naga writes the HLSL; it cannot catch FXC bugs.

use std::path::{Path, PathBuf};

use amper_render::{MaterialModule, MaterialPass, MaterialPhase::*, PostProcess, Preset, fxc};

const SHARED: &str = include_str!("golden/standin/shared.wgsl");

fn material(label: &str, source: String, passes: Vec<MaterialPass>) -> MaterialModule {
    MaterialModule {
        label: label.into(),
        source: source.into(),
        passes,
        textures: Vec::new(),
    }
}

#[test]
fn amper_shaders_compile_with_fxc() {
    let mut shaders = fxc::engine_shaders().unwrap();

    // The golden stand-in game materials, the practice fixture and the VFX mesh slot.
    let standin = |file: &str| [SHARED, file].join("\n");
    let mut materials = vec![
        material(
            "actor",
            standin(include_str!("golden/standin/actor.wgsl")),
            vec![MaterialPass::new(Opaque, "mesh_vertex", Some("actor"))],
        ),
        material(
            "marker",
            standin(include_str!("golden/standin/marker.wgsl")),
            vec![MaterialPass::new(
                Transparent,
                "marker_vertex",
                Some("marker"),
            )],
        ),
        material(
            "terrain high",
            standin(include_str!("golden/standin/terrain_high.wgsl")),
            vec![MaterialPass::new(Opaque, "mesh_vertex", Some("terrain"))],
        ),
        material(
            "terrain medium",
            standin(include_str!("golden/standin/terrain_medium.wgsl")),
            vec![MaterialPass::new(Opaque, "mesh_vertex", Some("terrain"))],
        ),
        material(
            "practice",
            include_str!("../../amper_client/examples/practice/practice.wgsl").into(),
            vec![MaterialPass::new(Opaque, "mesh_vertex", Some("arena"))],
        ),
    ];
    // amper_vfx prefixes mesh.wgsl with the slot's constants; zero and non-zero take different branches.
    for (label, values) in [("VFX mesh", "1.0"), ("VFX mesh zero", "0.0")] {
        let constants = format!(
            "const BASE: vec4<f32> = vec4(0.8, 0.6, 0.4, 1.0);\nconst TINTABLE: f32 = {values};\n\
             const OPACITY: f32 = {values};\nconst EMISSION: f32 = {values};\n\
             const FALLOFF: f32 = {values};\nconst RIM: f32 = {values};\n\
             const ALPHA_OVER: bool = {values} > 0.0;\nconst EMISSION_LIMIT: f32 = {values};\n"
        );
        materials.push(material(
            label,
            constants + include_str!("../../amper_vfx/src/mesh.wgsl"),
            vec![MaterialPass::new(Opaque, "vfx_vertex", Some("vfx_opaque"))],
        ));
    }
    for material in &materials {
        shaders.extend(fxc::material_shaders(material).unwrap());
    }
    for (label, source) in [
        ("UI", include_str!("../../amper_ui/src/ui.wgsl")),
        ("VFX quad", include_str!("../../amper_vfx/src/batch.wgsl")),
        (
            "shell triangle",
            include_str!("../../amper_client/src/shell/triangle.wgsl"),
        ),
    ] {
        shaders.extend(fxc::shaders(label, source).unwrap());
    }
    shaders.extend(extra_shaders(
        &std::env::var("AMPER_FXC_EXTRA").unwrap_or_default(),
    ));

    let dir = std::env::var_os("AMPER_FXC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fxc-check"));
    fxc::write(&shaders, &dir).unwrap();
    match fxc::Fxc::from_env() {
        Some(fxc) => {
            if let Err(report) = fxc.run(&dir) {
                panic!("{report}");
            }
        }
        None => eprintln!(
            "wrote {} shaders to {}; AMPER_FXC is unset, so `ci/fxc-check.sh compile` compiles them",
            shaders.len(),
            dir.display()
        ),
    }
}

/// WGSL from `ci/fxc-check.sh`'s arguments, one path per line: files, or directories searched for
/// `*.wgsl`. `NAME.material.wgsl` is a material source, `NAME.grade.wgsl` a post `ldr_grade` hook and
/// `NAME.vfx.wgsl` a VFX quad shader.
fn extra_shaders(paths: &str) -> Vec<fxc::Shader> {
    fn collect(path: &Path, files: &mut Vec<PathBuf>) {
        if path.is_dir() {
            for entry in
                std::fs::read_dir(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            {
                let entry = entry.unwrap().path();
                if entry.is_dir() || entry.extension().is_some_and(|ext| ext == "wgsl") {
                    collect(&entry, files);
                }
            }
        } else {
            files.push(path.to_owned());
        }
    }
    let mut files = Vec::new();
    for path in paths.lines().filter(|line| !line.is_empty()) {
        collect(Path::new(path), &mut files);
    }
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let source =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let name = file.file_name().unwrap().to_string_lossy();
        let shaders = if let Some(stem) = name.strip_suffix(".material.wgsl") {
            fxc::material_shaders(&material(stem, source, Vec::new()))
        } else if let Some(stem) = name.strip_suffix(".grade.wgsl") {
            let post = PostProcess {
                ldr_grade: Some(source.into()),
                ..Default::default()
            };
            [Preset::High, Preset::Medium]
                .into_iter()
                .map(|preset| {
                    fxc::shaders(&format!("{stem}/{preset:?}"), &post.wgsl_source(preset))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(|lists| lists.concat())
        } else if let Some(stem) = name.strip_suffix(".vfx.wgsl") {
            fxc::shaders(stem, &quad_shader(&source))
        } else {
            fxc::shaders(name.strip_suffix(".wgsl").unwrap_or(&name), &source)
        };
        out.extend(shaders.unwrap_or_else(|e| panic!("{}: {e}", file.display())));
    }
    out
}

/// A game quad shader as amper_vfx's `register_quad_shader` (crates/amper_vfx/src/batch.rs) wraps it.
fn quad_shader(wgsl: &str) -> String {
    format!(
        "{}\n{wgsl}\n@fragment fn game_fragment(v: Fragment) -> @location(0) vec4<f32> {{ return shade(v); }}
@fragment fn game_coverage(v: Fragment) -> @location(0) vec4<f32> {{ return coverage_mask(shade(v)); }}",
        include_str!("../../amper_vfx/src/batch.wgsl")
    )
}
