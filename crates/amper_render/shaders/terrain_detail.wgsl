// Detail and colour atlases use the same gutters and projection coordinates.
            let origin = vec2<f32>(vec2(i % 4u, i / 4u)) * (TILE + 2.0) + 1.0;
            let size = vec2<f32>(textureDimensions(terrain_detail));
            let top = textureSampleLevel(terrain_detail, surface_sampler,
                (origin + fract(p.xz) * TILE) / size, 0.0);
            var detail = vec4(top.x * 2.0 - 1.0, 0.0, top.y * 2.0 - 1.0, top.a);
            if TRIPLANAR && abs(n.y) < 0.85 {
                let side = textureSampleLevel(terrain_detail, surface_sampler,
                    (origin + fract(p.zy) * TILE) / size, 0.0);
                let face = textureSampleLevel(terrain_detail, surface_sampler,
                    (origin + fract(p.xy) * TILE) / size, 0.0);
                detail = detail * projection.y
                    + vec4(0.0, side.y * 2.0 - 1.0, side.x * 2.0 - 1.0, side.a) * projection.x
                    + vec4(face.xy * 2.0 - 1.0, 0.0, face.a) * projection.z;
            }
            details[i] = detail;
