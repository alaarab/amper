fn stock_debug_terms(v: Fragment, front: bool) -> DebugTerms {
    if surface.mode.x > 0.0 { return pbr_terms(v, front, pbr_base(v)); }
    return stock_terms(v, stock_surface(v, vec4(0.0)));
}

fn stock_terms(v: Fragment, paint: StockSurface) -> DebugTerms {
    let albedo = paint.albedo;
    if albedo.a < surface.params.x {
        discard;
    }

    // The stock material is unlit in the main view, with additive point lighting.
    return DebugTerms(
        albedo.rgb,
        normalize(paint.normal),
        shadow_visibility(v.world),
        albedo.rgb * point_illumination(v.world, paint.normal),
        vec3(0.0), vec3(0.0), paint.edge + paint.emission, 1.0,
    );
}
