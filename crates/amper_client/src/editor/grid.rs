/// One depth-tested draw. Standard derivatives are available on WebGL2.
/// Mobile omits the extra emphasis on five-unit divisions.
pub fn grid_material(preset: amper_render::Preset) -> amper_render::MaterialModule {
    use amper_render::{MaterialPhase, primitives};
    let mut grid = primitives::unlit_material([1.; 3]);
    grid.source.to_mut().push_str(
        r#"
fn grid_level(uv:vec2<f32>, w:vec2<f32>) -> f32 {
    let minor = abs(fract(uv + vec2(0.5)) - vec2(0.5)) / w;
    let major = abs(fract(uv / 5.0 + vec2(0.5)) - vec2(0.5)) * 5.0 / w;
    return max(0.0,max(0.30 * (1.0-min(minor.x,minor.y)),GRID_MAJOR*(1.0-min(major.x,major.y))));
}
@fragment fn editor_grid(v: Fragment) -> @location(0) vec4<f32> {
    let uv = vec2(dot(v.world, v.payload_a.xyz),dot(v.world,v.payload_b.xyz));
    let w = max(fwidth(uv),vec2(0.00001));
    let level = fract(-log2(length(v.payload_a.xyz)));
    let ratio = exp2(level);
    let axis = abs(uv) / w;
    let radius = length(uv - vec2(v.payload_a.w,v.payload_b.w));
    let fade = 1.0 - smoothstep(3.0,23.0,radius);
    let weight = mix(grid_level(uv*ratio,w*ratio),grid_level(uv*ratio*0.5,w*ratio*0.5),level);
    let strong = clamp(1.5-min(axis.x,axis.y),0.0,1.0);
    let tint = normalize(select(v.payload_a.xyz,v.payload_b.xyz,axis.x<axis.y));
    let rgb = mix(vec3(0.21,0.28,0.37),vec3(0.14)+0.62*tint,strong);
    return vec4(rgb,fade*max(weight,strong));
}
"#,
    );
    let major = match preset {
        amper_render::Preset::Mobile => "0.0",
        amper_render::Preset::Medium => "0.5",
        _ => "0.62",
    };
    grid.source = grid.source.replace("GRID_MAJOR", major).into();
    let mut pass = amper_render::MaterialPass::new(
        MaterialPhase::Transparent,
        "mesh_vertex",
        Some("editor_grid"),
    );
    pass.blend = Some(amper_render::wgpu::BlendState::ALPHA_BLENDING);
    grid.passes = vec![pass];
    grid
}
