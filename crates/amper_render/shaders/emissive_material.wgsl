// This built-in module uses the mask slot for the colour map and params.yzw
// for the emissive factor multiplied by strength. Missing maps bind white.
fn emissive_surface(v: Fragment) -> StockSurface {
    let glow = textureSample(mask_map, map_sampler, v.uv);
    return stock_surface(v, vec4(surface.params.yzw * glow.rgb, glow.a));
}

@fragment fn emissive_forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if surface.mode.x > 0.0 { return pbr_forward(v, front); }
    return stock_shading(v, emissive_surface(v));
}

// `emissive_forward` for a material that is never cut out: see `amper_opaque_forward`.
@fragment fn amper_opaque_emissive(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if surface.mode.x > 0.0 { return amper_solid_pbr(v, front, pbr_base(v)); }
    return amper_solid_lit(v, emissive_surface(v), false);
}

fn emissive_debug_terms(v: Fragment, front: bool) -> DebugTerms {
    if surface.mode.x > 0.0 { return pbr_terms(v, front, pbr_base(v)); }
    return stock_terms(v, emissive_surface(v));
}
