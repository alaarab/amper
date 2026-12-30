//! Offline D3D12 shader check with FXC.
//!
//! On Windows the client renders with D3D12: wgpu translates WGSL to HLSL with naga, and the client pins
//! FXC (`d3dcompiler_47.dll`, part of Windows) to compile it. FXC rejects some shaders that every other
//! backend accepts. A game material with two `discard`s on one fragment path failed with
//! `internal error: argument pulled into unrelated predicate`, and only a Windows player would have
//! seen the panic. This module writes the HLSL wgpu-hal writes for FXC (shader model 5.1, bounds
//! checks and loop bounding on) for every entry point of a source, and compiles it with the real FXC
//! through the driver in `ci/fxc/fxc_check.c`.
//!
//! [`engine_shaders`] lists the engine's own modules; `tests/d3d12_fxc.rs` adds the UI, VFX and shell
//! shaders and is what `ci/fxc-check.sh` runs on a WSL host. A game can hand that script a directory of
//! its WGSL (see the script's header), or run the check from its own test built with this crate's `fxc`
//! feature, with `AMPER_FXC` naming the driver the script built:
//!
//! ```no_run
//! # fn materials() -> Vec<amper_render::MaterialModule> { Vec::new() }
//! use amper_render::fxc;
//!
//! let mut shaders = Vec::new();
//! for material in materials() {
//!     shaders.extend(fxc::material_shaders(&material).unwrap());
//! }
//! let fxc = fxc::Fxc::from_env().expect("AMPER_FXC=/abs/path/to/target/fxc-check/fxc_check.exe");
//! fxc.check(&shaders, std::path::Path::new("target/game-fxc")).unwrap();
//! ```

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
};

use naga::{
    back::hlsl,
    valid::{Capabilities, ValidationFlags, Validator},
};

use crate::{
    MaterialModule, MaterialPass, MaterialPhase, Preset,
    geometry::{DEFAULT_MATERIAL_WGSL, debug_material_wgsl_source},
};

/// `D3DCOMPILE_ENABLE_STRICTNESS`, the only flag wgpu-hal passes in a release build.
pub const SHIPPING_FLAGS: u32 = 1 << 11;
/// `SHIPPING_FLAGS` plus `D3DCOMPILE_DEBUG | D3DCOMPILE_SKIP_OPTIMIZATION`, which wgpu-hal adds when
/// the instance has `InstanceFlags::DEBUG` (the default in debug builds).
pub const DEBUG_FLAGS: u32 = SHIPPING_FLAGS | 1 | (1 << 2);

/// One entry point translated to HLSL for FXC.
#[derive(Clone, Debug)]
pub struct Shader {
    /// The source label and the WGSL entry point, for reports.
    pub label: String,
    /// The entry point name in `hlsl`.
    pub entry: String,
    /// The FXC profile, such as `ps_5_1`.
    pub target: String,
    /// HLSL source translated for the offline FXC compilation check.
    pub hlsl: String,
}

/// Translates every entry point of `wgsl` the way wgpu-hal does before handing it to FXC.
pub fn shaders(label: &str, wgsl: &str) -> Result<Vec<Shader>, String> {
    translate(label, wgsl, None)
}

fn translate(label: &str, wgsl: &str, only: Option<&str>) -> Result<Vec<Shader>, String> {
    // The form a D3D12 device is given.
    let wgsl = &*crate::geometry::d3d12_wgsl(std::borrow::Cow::Borrowed(wgsl));
    let module = naga::front::wgsl::parse_str(wgsl)
        .map_err(|error| format!("{label}: {}", error.emit_to_string(wgsl)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|error| format!("{label}: {}", error.emit_to_string(wgsl)))?;
    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_1,
        // wgpu-core gives every render pipeline layout the first-vertex constants.
        special_constants_binding: Some(hlsl::BindTarget {
            space: 254,
            ..Default::default()
        }),
        // Registers come from the pipeline layout in wgpu; they do not change the code FXC compiles.
        fake_missing_bindings: true,
        zero_initialize_workgroup_memory: true,
        restrict_indexing: true,
        force_loop_bounding: true,
        ..Default::default()
    };
    module
        .entry_points
        .iter()
        .filter(|entry| only.is_none_or(|name| entry.name == name))
        .map(|entry| {
            let (module, info) = naga::back::pipeline_constants::process_overrides(
                &module,
                &info,
                Some((entry.stage, &entry.name)),
                &Default::default(),
            )
            .map_err(|error| format!("{label}/{}: {error:?}", entry.name))?;
            let mut hlsl = String::new();
            let pipeline = hlsl::PipelineOptions {
                entry_point: Some((entry.stage, entry.name.clone())),
            };
            let mut reflection = hlsl::Writer::new(&mut hlsl, &options, &pipeline)
                .write(&module, &info, None)
                .map_err(|error| format!("{label}/{} (HLSL): {error}", entry.name))?;
            let name = reflection
                .entry_point_names
                .pop()
                .ok_or_else(|| format!("{label}/{}: no HLSL entry point", entry.name))?
                .map_err(|error| format!("{label}/{} (HLSL): {error}", entry.name))?;
            Ok(Shader {
                label: format!("{label}/{}", entry.name),
                entry: name,
                target: format!(
                    "{}_{}",
                    hlsl::shader_stage_to_hlsl_str(entry.stage),
                    options.shader_model.to_str()
                ),
                hlsl,
            })
        })
        .collect()
}

/// Every entry point of a material module, and the debug view fragment of each of its passes, for
/// each preset and joint palette layout.
pub fn material_shaders(material: &MaterialModule) -> Result<Vec<Shader>, String> {
    let mut hooks: Vec<_> = material
        .passes
        .iter()
        .map(|pass| pass.debug_terms)
        .collect();
    hooks.sort_unstable();
    hooks.dedup();
    let mut out = Vec::new();
    for preset in [Preset::High, Preset::Medium] {
        for texture_palette in [false, true] {
            let palette = if texture_palette {
                "texture"
            } else {
                "storage"
            };
            let label = format!("{}/{preset:?}/{palette}", material.label);
            out.extend(shaders(
                &label,
                &material.wgsl_source(preset, texture_palette),
            )?);
            for &hook in &hooks {
                let (source, fragment) =
                    debug_material_wgsl_source(&material.source, preset, texture_palette, hook);
                out.extend(translate(
                    &format!("{label}/debug"),
                    &source,
                    Some(fragment),
                )?);
            }
        }
    }
    Ok(out)
}

/// The engine's own modules: the stock material and its debug view, the primitive materials, post with the identity grade,
/// bloom, SSAO, the multiply passes, the depth copy and the debug presenters.
pub fn engine_shaders() -> Result<Vec<Shader>, String> {
    let stock = MaterialModule {
        label: "asset material".into(),
        source: DEFAULT_MATERIAL_WGSL.into(),
        passes: vec![MaterialPass {
            debug_terms: Some("stock_debug_terms"),
            ..MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("forward"))
        }],
        textures: Vec::new(),
    };
    let mut out = material_shaders(&stock)?;
    out.extend(material_shaders(
        &crate::geometry::Program::emissive_module(&stock),
    )?);
    out.extend(material_shaders(
        &crate::geometry::Program::stylised_module(&stock, true),
    )?);
    out.extend(material_shaders(&crate::primitives::lit_material(
        [1.0; 3],
    ))?);
    out.extend(material_shaders(&crate::primitives::unlit_material(
        [1.0; 3],
    ))?);
    for preset in [Preset::High, Preset::Medium] {
        out.extend(shaders(
            &format!("post/{preset:?}"),
            &crate::PostProcess::default().wgsl_source(preset),
        )?);
        out.extend(shaders(
            &format!("smoothed post/{preset:?}"),
            &crate::PostProcess {
                smooth_edges: true,
                dither: true,
                ..Default::default()
            }
            .wgsl_source(preset),
        )?);
    }
    let (apply, grid) = crate::fog::sources();
    let (reflections, hiz) = crate::reflections::sources(true, false);
    let (msaa, _) = crate::reflections::sources(true, true);
    for (label, source) in [
        ("MSAA reflections", msaa.as_str()),
        ("reflections", &reflections[..]),
        ("hierarchical depth", &hiz[..]),
        ("fog composite", apply.as_str()),
        ("froxel grid", grid.as_str()),
        ("bloom", crate::bloom::BLOOM_WGSL),
        ("SSAO", crate::ssao::SSAO_WGSL),
        ("GTAO", crate::ssao::GTAO_WGSL),
        ("scene depth copy", crate::post::DEPTH_COPY_WGSL),
        ("scene depth packing", crate::post::DEPTH_PACK_WGSL),
        (
            "scene depth resolve and packing",
            crate::post::DEPTH_RESOLVE_PACK_WGSL,
        ),
        ("scene multiply", crate::post::SCENE_MULTIPLY_WGSL),
        ("screen multiply", crate::post::MULTIPLY_WGSL),
        ("debug view present", crate::debug_view::DEBUG_PRESENT_WGSL),
        ("shadow debug present", crate::debug_view::SHADOW_DEBUG_WGSL),
    ] {
        out.extend(shaders(label, source)?);
    }
    Ok(out)
}

/// Writes each shader to `dir` with a manifest that compiles it with the shipping and the debug flags.
/// `dir` is emptied first, so a failure can be reproduced from what is left there.
pub fn write(shaders: &[Shader], dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let mut manifest = String::new();
    for (index, shader) in shaders.iter().enumerate() {
        let file = format!("{index:04}-{}.hlsl", file_stem(&shader.label));
        std::fs::write(dir.join(&file), &shader.hlsl)
            .map_err(|error| format!("{file}: {error}"))?;
        for flags in [SHIPPING_FLAGS, DEBUG_FLAGS] {
            writeln!(
                manifest,
                "{} {} {flags:x} {file}",
                shader.target, shader.entry
            )
            .expect("writing to a string");
        }
    }
    std::fs::write(dir.join(MANIFEST), manifest).map_err(|error| format!("manifest: {error}"))
}

const MANIFEST: &str = "manifest.txt";

/// The FXC driver from `ci/fxc/fxc_check.c` and how to start it.
pub struct Fxc {
    driver: PathBuf,
}

impl Fxc {
    /// The driver in `AMPER_FXC`: the absolute path of `fxc_check.exe`, run from a WSL host. It starts
    /// in the shader directory, so a relative path would not resolve.
    pub fn from_env() -> Option<Self> {
        let driver = PathBuf::from(std::env::var_os("AMPER_FXC")?);
        (!driver.as_os_str().is_empty()).then_some(Self { driver })
    }

    /// [`write`]s the shaders to `dir` and [`run`](Self::run)s the driver over them.
    pub fn check(&self, shaders: &[Shader], dir: &Path) -> Result<(), String> {
        write(shaders, dir)?;
        self.run(dir)
    }

    /// Compiles the manifest [`write`] left in `dir`. The error carries the driver's report: each
    /// failing file, entry point, profile and flags with FXC's messages, and each shader that took
    /// longer than the driver's budget of FXC CPU time (30 s). wgpu keeps no pipeline cache on
    /// D3D12, so a player waits for these compiles on every launch.
    pub fn run(&self, dir: &Path) -> Result<(), String> {
        // The driver resolves files next to the manifest. Interop maps the Linux working directory
        // to a UNC path, so the relative manifest path works.
        let output = Command::new(&self.driver)
            .arg(MANIFEST)
            .current_dir(dir)
            .output()
            .map_err(|error| format!("starting {}: {error}", self.driver.display()))?;
        let report = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            return Ok(());
        }
        Err(format!(
            "{}{}\nHLSL and manifest: {}",
            report,
            String::from_utf8_lossy(&output.stderr),
            dir.display()
        ))
    }
}

fn file_stem(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
