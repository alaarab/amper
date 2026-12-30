//! Validate complete modules, including code inserted by the renderer.
//! The browser check also feeds these sources to a WebGPU device.
use crate::{MaterialModule, PostProcess, Preset, geometry::Program};

#[test]
fn assembled_shaders() {
    let dir = std::env::var_os("AMPER_WEBGPU_DIR").map(std::path::PathBuf::from);
    let check = |label: &str, source: &str| {
        naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{label}: {}", error.emit_to_string(source)));
        if let Some(dir) = &dir {
            std::fs::write(dir.join(format!("{label}.wgsl")), source).unwrap();
        }
    };
    let stock = MaterialModule::stock_opaque();
    for (name, material) in [
        ("emissive", Program::emissive_module(&stock)),
        ("stylised", Program::stylised_module(&stock, false)),
        ("ink", Program::stylised_module(&stock, true)),
        ("lit", crate::primitives::lit_material([1.; 3])),
        ("unlit", crate::primitives::unlit_material([1.; 3])),
        ("stock", stock),
    ] {
        for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
            for texture in [false, true] {
                let label = format!(
                    "{name}-{preset:?}-{}",
                    if texture { "texture" } else { "storage" }
                );
                check(&label, &material.wgsl_source(preset, texture));
                let hook = material.passes.iter().find_map(|pass| pass.debug_terms);
                let (debug, _) = crate::geometry::debug_material_wgsl_source(
                    &material.source,
                    preset,
                    texture,
                    hook,
                );
                check(&format!("{label}-debug"), &debug);
            }
        }
    }
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        for smooth in [false, true] {
            let post = PostProcess {
                smooth_edges: smooth,
                dither: smooth,
                smooth_ao: smooth,
                ..Default::default()
            };
            check(
                &format!("post-{preset:?}-{smooth}"),
                &post.wgsl_source(preset),
            );
        }
    }
    let (fog, grid) = crate::fog::sources();
    let (reflections, depth) = crate::reflections::sources(true, false);
    let (msaa, _) = crate::reflections::sources(true, true);
    for (name, source) in [
        ("fog", fog.as_str()),
        ("grid", &grid),
        ("reflections", &reflections),
        ("reflections-msaa", &msaa),
        ("depth", &depth),
        ("bloom", crate::bloom::BLOOM_WGSL),
        ("ssao", crate::ssao::SSAO_WGSL),
        ("gtao", crate::ssao::GTAO_WGSL),
        ("depth-copy", crate::post::DEPTH_COPY_WGSL),
        ("depth-pack", crate::post::DEPTH_PACK_WGSL),
        ("depth-resolve-pack", crate::post::DEPTH_RESOLVE_PACK_WGSL),
        ("scene-multiply", crate::post::SCENE_MULTIPLY_WGSL),
        ("screen-multiply", crate::post::MULTIPLY_WGSL),
        ("debug", crate::debug_view::DEBUG_PRESENT_WGSL),
        ("shadow-debug", crate::debug_view::SHADOW_DEBUG_WGSL),
        ("ui", include_str!("../../amper_ui/src/ui.wgsl")),
        ("particles", include_str!("../../amper_vfx/src/batch.wgsl")),
        (
            "triangle",
            include_str!("../../amper_client/src/shell/triangle.wgsl"),
        ),
    ] {
        check(name, source);
    }
}
