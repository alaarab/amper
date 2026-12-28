// The cut-out entries with an edge one pixel wide. Each sample of the pixel is kept or left out,
// so strands and leaves blend with what is behind them without sorting. Only for targets with
// four samples.
struct SoftFragment {
    @location(0) color: vec4<f32>,
    @builtin(sample_mask) samples: u32,
}

@fragment fn amper_soft_forward(v: Fragment, @builtin(front_facing) front: bool) -> SoftFragment {
    let samples = cutout_samples(stock_opacity(v), surface.params.x, material_uv(v, 1u));
    if samples == 0u { discard; }
    return SoftFragment(amper_solid_forward(v, front), samples);
}

// The team tint uses the alpha of the map for itself. Such a surface is not cut out.
fn stock_opacity(v: Fragment) -> f32 {
    if surface.mode.x == 0.0 && surface.texture_flags.w != 0.0 { return surface.color.a; }
    return textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a;
}
