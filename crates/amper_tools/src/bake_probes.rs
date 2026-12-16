//! Prefilter scene reflections for a box probe.

use amper_render::ProbeBox;
use glam::Vec3;

/// Encode six cubemap faces per mip using a direction and seed callback. Rough levels use up to
/// 128 samples in draft mode or 512 otherwise.
///
/// # Errors
///
/// Reports invalid probe parameters and encoding failures.
pub fn capture(
    probe: ProbeBox,
    draft: bool,
    trace: impl Fn(Vec3, u32) -> Vec3,
) -> Result<Vec<u8>, String> {
    probe.validate()?;
    let mut faces = Vec::new();
    let last = probe.resolution.ilog2();
    for level in 0..=last {
        let size = probe.resolution >> level;
        let rays = ggx(level as f32 / last as f32, if draft { 128 } else { 512 });
        for face in 0..6 {
            for y in 0..size {
                for x in 0..size {
                    let uv = |i: u32| (2. * i as f32 + 1.) / size as f32 - 1.;
                    let (u, v) = (uv(x), uv(y));
                    let n = Vec3::from_array(match face {
                        0 => [1., -v, -u],
                        1 => [-1., -v, u],
                        2 => [u, 1., v],
                        3 => [u, -1., -v],
                        4 => [u, -v, 1.],
                        _ => [-u, -v, -1.],
                    })
                    .normalize();
                    let basis = glam::Mat3::from_cols(
                        n.any_orthonormal_vector(),
                        n.cross(n.any_orthonormal_vector()),
                        n,
                    );
                    let mut sum = Vec3::ZERO;
                    let mut weight = 0.;
                    // Use a unique path per texel even at mip zero, where
                    // there is just one primary ray. Keep the order reproducible.
                    let texel = ((level * 6 + face) * 256 + y) * 256 + x;
                    for (sample, &ray) in rays.iter().enumerate() {
                        let seed = (texel * 512 + sample as u32).wrapping_mul(0x9e3779b9);
                        sum += trace(basis * ray, seed) * ray.z;
                        weight += ray.z;
                    }
                    for value in (sum / weight)
                        .min(Vec3::splat(65504.))
                        .extend(1.)
                        .to_array()
                    {
                        faces.extend(half::f16::from_f32(value).to_le_bytes());
                    }
                }
            }
        }
    }
    probe.encode(&faces)
}

// Importance sample GGX half vectors with a Hammersley sequence, V=N.
fn ggx(roughness: f32, samples: u32) -> Vec<Vec3> {
    if roughness == 0. {
        return vec![Vec3::Z];
    }
    (0..samples)
        .filter_map(|i| {
            let phi = std::f32::consts::TAU * i as f32 / samples as f32;
            let u = i.reverse_bits() as f32 / 4294967296.;
            let cos =
                ((1. - u) / (1. + (roughness * roughness * roughness * roughness - 1.) * u)).sqrt();
            let sin = (1. - cos * cos).sqrt();
            let half = Vec3::new(
                sin * amper_core::det::cos(phi),
                sin * amper_core::det::sin(phi),
                cos,
            );
            let ray = 2. * cos * half - Vec3::Z;
            (ray.z > 0.).then_some(ray)
        })
        .collect()
}

#[test]
fn probe_visibility_and_filter() {
    let probe = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::ONE,
        blend: 0.,
        resolution: 4,
    };
    let data = capture(
        probe,
        true,
        |d, _| if d.z > 0.8 { Vec3::X } else { Vec3::Y },
    )
    .unwrap();
    let result = amper_render::ReflectionProbe::decode(&data).unwrap();
    let red = |pixel: usize| {
        half::f16::from_le_bytes(
            result.rgba16f()[pixel * 8..pixel * 8 + 2]
                .try_into()
                .unwrap(),
        )
        .to_f32()
    };
    assert_eq!(red(4 * 16 + 5), 1.);
    assert_eq!(red(5 * 16 + 5), 0.);
    let rough = red(6 * 20 + 4);
    assert!(rough > 0. && rough < 1.);
}
