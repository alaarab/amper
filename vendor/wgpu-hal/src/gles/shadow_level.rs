use alloc::string::String;

/// Writes `textureLod(map, coord, 0.0)` on a flat shadow map as `textureGrad` with zero
/// gradients, which reads the same level.
///
/// The Direct3D translator in Firefox turns the first form into `SampleCmp`. HLSL allows that only
/// in loops it can unroll, so a shader that reads a shadow in a loop over lights is refused after
/// most of a minute. The second form becomes `SampleCmpLevelZero`. naga already writes cube and
/// array shadow maps this way.
pub(super) fn shadow_level_as_gradient(mut source: String) -> String {
    const CALL: &str = "textureLod(";
    let maps: alloc::vec::Vec<String> = source
        .split("sampler2DShadow ")
        .skip(1)
        .filter_map(|rest| rest.split(';').next())
        .map(|name| alloc::format!("{CALL}{},", name.trim()))
        .collect();
    for call in maps {
        let mut from = 0;
        while let Some(at) = source[from..].find(&call) {
            let start = from + at;
            let mut depth = 0;
            let end = source[start..].find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                c == ')' && depth == 0
            });
            let Some(end) = end.map(|end| start + end) else {
                break;
            };
            if let Some(kept) = source[start..end].strip_suffix(", 0.0") {
                let new = alloc::format!(
                    "textureGrad({}, vec2(0.0), vec2(0.0)",
                    &kept[CALL.len()..]
                );
                source.replace_range(start..end, &new);
            }
            // Past the name only: a coordinate may hold another lookup.
            from = start + call.len();
        }
    }
    source
}

#[cfg(test)]
mod tests {
    use super::shadow_level_as_gradient;

    #[test]
    fn only_flat_shadow_lookups_at_level_zero_change() {
        let source = "uniform highp sampler2DShadow sun;\nuniform highp sampler2D color;\n\
            float a = textureLod(sun, vec3(clamp((uv + b.xy), lo, hi), z), 0.0);\n\
            float n = textureLod(sun, vec3(uv, textureLod(sun, vec3(uv, z), 0.0)), 0.0);\n\
            vec4 c = textureLod(color, uv, 0.0);\nfloat d = textureLod(sun, vec3(uv, z), lod);\n";
        let expected = "uniform highp sampler2DShadow sun;\nuniform highp sampler2D color;\n\
            float a = textureGrad(sun, vec3(clamp((uv + b.xy), lo, hi), z), vec2(0.0), vec2(0.0));\n\
            float n = textureGrad(sun, vec3(uv, textureGrad(sun, vec3(uv, z), vec2(0.0), vec2(0.0))), vec2(0.0), vec2(0.0));\n\
            vec4 c = textureLod(color, uv, 0.0);\nfloat d = textureLod(sun, vec3(uv, z), lod);\n";
        assert_eq!(shadow_level_as_gradient(source.into()), expected);
    }
}
