//! Conversion from ground coordinates (x, y) to the renderer's (x, z).
use super::{Rgb, Shape, Telegraph, Vec2};
use amper_core::ability::Footprint;

#[derive(Clone, Copy, Debug, PartialEq)]
/// Palette and stroke dimensions used by [`Telegraph::from_footprint`].
pub struct TelegraphStyle {
    /// Linear RGB of the interior wash.
    pub fill: Rgb,
    /// Linear RGB of the bright edge against the dark border.
    pub edge: Rgb,
    /// Bright stroke width in world units. The dark border is the same width.
    pub outline: f32,
}
impl TelegraphStyle {
    /// Linear RGB in `[0,1]`. Keep team hue in a dark wash and a pale rim.
    pub fn contrast(team: Rgb) -> Self {
        Self {
            fill: team.map(|c| c * 0.075),
            edge: team.map(|c| 0.74 + 0.26 * c),
            outline: 0.085,
        }
    }
}

impl Telegraph {
    /// Submit each frame through Vfx::telegraph. Progress runs from zero to one.
    pub fn from_footprint(footprint: Footprint, style: TelegraphStyle, progress: f32) -> Self {
        let (origin, direction, shape) = geometry(footprint);
        Self {
            shape: Shape::Footprint {
                profile: shape.profile(),
                edge: style.edge,
            },
            origin,
            direction,
            fill: progress.clamp(0., 1.),
            outline: style.outline,
            color: style.fill,
            opacity: 1.,
        }
    }
}

fn geometry(f: Footprint) -> (Vec2, Vec2, Shape) {
    let v = |p: amper_core::Vec2| Vec2::new(p.x, p.y);
    match f {
        Footprint::Disc { center, radius } => (v(center), Vec2::Y, Shape::Circle { radius }),
        Footprint::Ring {
            center,
            inner,
            outer,
        } => (
            v(center),
            Vec2::Y,
            if inner == 0. {
                Shape::Circle { radius: outer }
            } else {
                Shape::Ring {
                    radius: outer,
                    width: outer - inner,
                }
            },
        ),
        Footprint::Cone { center, start, end } => {
            let (a, b) = (v(start), v(end));
            let arc = a
                .perp_dot(b)
                .atan2(a.dot(b))
                .rem_euclid(std::f32::consts::TAU);
            (
                v(center),
                Vec2::from_angle(arc * 0.5).rotate(a.normalize()),
                Shape::Cone {
                    range: a.length(),
                    arc,
                },
            )
        }
        Footprint::Line { from, to, radius } => {
            let d = v(to) - v(from);
            let axis = d.normalize_or(Vec2::Y);
            // Shader length includes both caps. Rules endpoints are cap centres.
            (
                v(from) - axis * radius,
                axis,
                Shape::Line {
                    length: d.length() + 2. * radius,
                    half_width: radius,
                },
            )
        }
        Footprint::Box {
            center,
            forward,
            right,
        } => {
            let (d, width) = if v(forward) == Vec2::ZERO {
                (v(right), 0.)
            } else {
                (v(forward), v(right).length())
            };
            (
                v(center) - d,
                d.normalize_or(Vec2::Y),
                Shape::Rect {
                    length: 2. * d.length(),
                    half_width: width,
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::telegraph_quad;
    use amper_core::{Vec2 as Point, ability::Cooldown};
    #[test]
    fn contrast_on_grass_and_stone() {
        let l = |[r, g, b]: Rgb| 0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05;
        for team in [[1., 0.12, 0.05], [0.04, 0.6, 1.]] {
            let style = TelegraphStyle::contrast(team);
            let q = telegraph_quad(
                Telegraph::from_footprint(
                    Footprint::Disc {
                        center: Point::ZERO,
                        radius: 3.,
                    },
                    style,
                    1.,
                ),
                0,
                0.,
            )
            .unwrap();
            let alpha = q.uv_rect[1] * q.tint[3];
            let edge = [q.data[1], q.data[2], q.data[3]];
            for ground in [[0.32, 0.55, 0.16], [0.29; 3]] {
                let wash = std::array::from_fn(|i| q.tint[i] * alpha + ground[i] * (1. - alpha));
                assert!(l(ground) / l(wash) > 2.);
                assert!(l(edge) / l(ground) > 1.5);
                assert!(l(edge) / l([q.uv_rect[2]; 3]) > 10.);
            }
        }
    }
    #[test]
    fn collapsed_box_has_a_visible_segment() {
        let f = Footprint::Box {
            center: Point::ZERO,
            forward: Point::ZERO,
            right: Point::new(0., 2.),
        };
        let t = Telegraph::from_footprint(f, TelegraphStyle::contrast([1.; 3]), 0.);
        let q = telegraph_quad(t, 0, 0.).unwrap();
        assert_eq!(q.shape[..3], [15., 4., 0.]);
        assert_eq!(q.origin.z, 0.);
    }
    #[test]
    fn capsule_tip_and_tick() {
        let f = Footprint::Line {
            from: Point::new(2., 1.),
            to: Point::new(2., 9.),
            radius: 1.,
        };
        let style = TelegraphStyle::contrast([0., 0., 1.]);
        let c = Cooldown {
            start: 10,
            ready: 20,
        };
        for tick in 10..=20 {
            let t = Telegraph::from_footprint(f, style, c.view(tick, 60).fill);
            let q = telegraph_quad(t, 0, 0.).unwrap();
            assert_eq!(q.shape[..3], [13., 10., 1.]);
            assert_eq!(q.origin.z, 5.);
            assert_eq!(q.data[1..], style.edge);
            assert_eq!(q.data[0] * q.shape[1], (tick - 10) as f32);
        }
    }
    #[test]
    fn ring_sector_and_rotated_box() {
        let o = Point::ZERO;
        let x = Point::new(2., 0.);
        let y = x.perp();
        let (_, _, ring) = geometry(Footprint::Ring {
            center: o,
            inner: 2.,
            outer: 3.,
        });
        assert_eq!(
            ring,
            Shape::Ring {
                radius: 3.,
                width: 1.
            }
        );
        let (_, axis, cone) = geometry(Footprint::Cone {
            center: o,
            start: y,
            end: x,
        });
        assert!(axis.x < 0. && axis.y < 0.);
        assert_eq!(
            cone,
            Shape::Cone {
                range: 2.,
                arc: 1.5 * std::f32::consts::PI
            }
        );
        let (base, _, rect) = geometry(Footprint::Box {
            center: o,
            forward: x,
            right: y,
        });
        assert_eq!(base, Vec2::new(-2., 0.));
        assert_eq!(
            rect,
            Shape::Rect {
                length: 4.,
                half_width: 2.
            }
        );
    }
}
