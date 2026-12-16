//! Per-unit status cues. Map game kinds to these roles at presentation time.
use crate::app::PresentCx;
use amper_ui::{LabelEffects, LabelOutline, StyleId, TextRef, WorldUi};
use amper_vfx::{OVERLAY_QUEUE, Quad, ShaderId, Vfx};
use glam::Vec3;

/// Highest priority first. Overheal is a muted result cue for a wasted heal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// Highest-priority marker for impaired control.
    Control,
    /// Forced targeting cue ranked immediately after control.
    Taunt,
    /// Orange burst cue ranked ahead of shielding.
    Burst,
    /// Blue marker for protective effects.
    Shield,
    /// Green healing marker ranked ahead of damage.
    Heal,
    /// Red-orange marker for damage.
    Damage,
    /// Harmful effect ranked ahead of buffs.
    Debuff,
    /// Beneficial effect shown with a lime pip.
    Buff,
    /// Lowest-priority healing surplus marker, drawn without a lead ring.
    Overheal,
}

use Cue::*;
const ORDER: [Cue; 9] = [
    Control, Taunt, Burst, Shield, Heal, Damage, Debuff, Buff, Overheal,
];

impl Cue {
    /// Linear RGB shared by the icon, rim and ring edge.
    pub fn colour(self) -> [f32; 3] {
        match self {
            Control => [0.63, 0.19, 1.0],
            Taunt => [1.0, 0.035, 0.19],
            Burst => [1.0, 0.57, 0.015],
            Shield => [0.015, 0.61, 1.0],
            Heal => [0.035, 1.0, 0.36],
            Damage => [1.0, 0.16, 0.018],
            Debuff => [0.38, 0.45, 1.0],
            Buff => [0.71, 1.0, 0.025],
            Overheal => [0.38, 0.43, 0.49],
        }
    }
}

/// Collect one frame's roles for one unit. Repeated roles share a pip.
#[derive(Default)]
pub struct Markers(u16);
impl Markers {
    /// Include a role in this frame’s set, coalescing duplicates.
    pub fn add(&mut self, cue: Cue) {
        self.0 |= 1 << cue as usize;
    }
    /// Visit roles in priority order, limited to the smaller of the requested cap and three.
    pub fn visible(&self, cap: usize) -> impl Iterator<Item = Cue> {
        ORDER
            .into_iter()
            .filter(|&cue| self.0 & (1 << cue as usize) != 0)
            .take(cap.min(3))
    }
    fn overflow(&self, cap: usize) -> usize {
        (self.0.count_ones() as usize).saturating_sub(cap.min(3))
    }
}

/// World-space dimensions.
pub struct Unit {
    /// Ground anchor for the ring in world space.
    pub feet: Vec3,
    /// World units above the feet at which to anchor pips.
    pub height: f32,
    /// World-space size used to scale the ring and projected pips.
    pub radius: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Transition that triggers a status stinger.
pub enum Edge {
    /// The status has just taken effect.
    Apply,
    /// The status has just ended.
    Expire,
}

fn diameter(projected_radius: f32, height: f32) -> f32 {
    let scale = (height / 1080.0).max(0.85);
    (projected_radius * 0.52).clamp(18.0 * scale, 24.0 * scale)
}

fn motion(cue: Cue, seconds: f32, reduced: bool) -> f32 {
    if reduced {
        return 1.0;
    }
    match cue {
        Taunt => 1.0 + 0.038 * (seconds * 4.0).sin(),
        Burst => 1.0 + 0.018 * (seconds * 3.0).sin(),
        _ => 1.0,
    }
}

/// Register once at startup. Only the overflow count uses the UI font.
pub struct Pips {
    shader: ShaderId,
    counts: [TextRef; 8],
    style: StyleId,
}

impl Pips {
    /// Register the status shader and overflow labels with the supplied font family.
    ///
    /// # Errors
    ///
    /// Propagates shader registration errors.
    pub fn new(vfx: &mut Vfx, ui: &mut WorldUi, family: &str) -> Result<Self, crate::Error> {
        let shader = vfx.register_quad_shader("amper.status", include_str!("status.wgsl"))?;
        let style = ui.register_label_style("status.count", family, 24, [1.0; 4]);
        ui.set_label_effects(
            style,
            LabelEffects {
                outline: Some(LabelOutline {
                    width: 3.0,
                    colour: [0.01, 0.02, 0.04, 1.0],
                }),
                shadow: None,
            },
        );
        let counts = std::array::from_fn(|i| {
            ui.register_text(&format!("status.count.{i}"), &format!("+{}", i + 1))
        });
        Ok(Self {
            shader,
            counts,
            style,
        })
    }

    fn quad(&self, cue: Cue, ground: bool) -> Quad {
        let [r, g, b] = cue.colour();
        Quad {
            shader: self.shader,
            queue: OVERLAY_QUEUE,
            additive: false,
            tint: [r, g, b, 1.0],
            data: [cue as u8 as f32, ground as u8 as f32, 0.0, 0.0],
            ..Default::default()
        }
    }

    fn ring(&self, vfx: &mut Vfx, unit: &Unit, cue: Cue, size: f32, opacity: f32) {
        let half = unit.radius * size / 0.86;
        let mut q = self.quad(cue, true);
        q.origin = unit.feet;
        q.right = Vec3::X * half;
        q.up = Vec3::Z * half;
        q.projection_height = unit.radius * 0.18;
        q.tint[3] = opacity;
        vfx.quad(q);
    }

    /// Set the camera first. A zero cap hides the entire row and ring.
    pub fn draw(&self, cx: &mut PresentCx<'_>, unit: &Unit, markers: &Markers, cap: usize) {
        let Some(lead) = markers.visible(cap).next() else {
            return;
        };
        if lead != Overheal {
            self.ring(
                cx.vfx,
                unit,
                lead,
                motion(lead, cx.time.now as f32, cx.reduce_motion),
                1.0,
            );
        }
        let top = unit.feet + Vec3::Y * unit.height;
        let vp = cx.camera.view_projection();
        let w = (vp * top.extend(1.0)).w;
        if w <= 0.0 {
            return;
        }
        let rows = vp.transpose();
        let right = rows.x_axis.truncate().normalize_or(Vec3::X);
        let up = rows.y_axis.truncate().normalize_or(Vec3::Y);
        let height = cx.size[1].max(1) as f32;
        let pixels = rows.y_axis.truncate().length() * height / (2.0 * w);
        if pixels <= 0.0 {
            return;
        }
        let step = diameter(unit.radius * pixels, height) / pixels;
        let overflow = markers.overflow(cap);
        let slots = markers.visible(cap).count() + usize::from(overflow > 0);
        let centre = top + up * (unit.radius * 0.24 + step * 0.75);
        let at = |i: usize| centre + right * ((i as f32 - (slots - 1) as f32 * 0.5) * step * 1.1);
        for (i, cue) in markers.visible(cap).enumerate() {
            cx.vfx.quad(Quad {
                origin: at(i),
                right: right * step * 0.5,
                up: up * step * 0.5,
                ..self.quad(cue, false)
            });
        }
        if overflow > 0 {
            cx.world_ui.label(
                at(slots - 1) + up * step * 0.5,
                self.counts[overflow - 1],
                self.style,
            );
        }
    }

    /// Call once per transition. Reduced motion suppresses both the flash and hook.
    pub fn stinger(
        &self,
        cx: &mut PresentCx<'_>,
        unit: &Unit,
        cue: Cue,
        edge: Edge,
        feel: Option<&mut dyn FnMut(Cue, Edge, Vec3)>,
    ) {
        if cue == Overheal || cx.reduce_motion {
            return;
        }
        let (size, opacity) = match edge {
            Edge::Apply => (1.16, 0.75),
            Edge::Expire => (0.84, 0.45),
        };
        self.ring(cx.vfx, unit, cue, size, opacity);
        if let Some(call) = feel {
            call(cue, edge, unit.feet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shader_and_roles() {
        let mut vfx = Vfx::with_capacity(4);
        vfx.register_quad_shader("status", include_str!("status.wgsl"))
            .unwrap();
        for (i, cue) in ORDER.into_iter().enumerate() {
            assert_eq!(cue as usize, i);
            for other in &ORDER[..i] {
                assert_ne!(cue.colour(), other.colour());
            }
        }
    }
    #[test]
    fn size_clamps_and_reduced_motion() {
        assert_eq!(diameter(1.0, 1080.0), 18.0);
        assert_eq!(diameter(100.0, 1080.0), 24.0);
        for cue in ORDER {
            assert_eq!(motion(cue, 0.3, true), 1.0);
        }
        assert_ne!(motion(Taunt, 0.3, false), 1.0);
    }
    #[test]
    fn six_effects_share_three_slots() {
        let mut m = Markers::default();
        for cue in [Heal, Buff, Taunt, Damage, Control, Shield, Shield] {
            m.add(cue);
        }
        assert!(m.visible(3).eq([Control, Taunt, Shield]));
        assert_eq!(m.overflow(3), 3);
        assert_eq!(m.visible(0).count(), 0);
        assert_eq!(m.visible(9).count(), 3);
    }

    #[test]
    fn reduced_motion_suppresses_stingers() -> Result<(), crate::Error> {
        use crate::app::{Game, SimCx, UiCx};
        use crate::headless::{Headless, HeadlessConfig};
        struct Probe(Pips, Vec<Edge>);
        impl Game for Probe {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                cx.settings.accessibility.reduce_motion = true;
            }
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                let unit = Unit {
                    feet: Vec3::ZERO,
                    height: 1.0,
                    radius: 0.5,
                };
                for (cue, edge) in [
                    (Shield, Edge::Apply),
                    (Shield, Edge::Expire),
                    (Overheal, Edge::Apply),
                ] {
                    self.0
                        .stinger(cx, &unit, cue, edge, Some(&mut |_, e, _| self.1.push(e)));
                }
            }
        }
        let mut client = Headless::new(HeadlessConfig::default(), |cx| {
            cx.settings.accessibility.reduce_motion = false;
            Ok(Probe(
                Pips::new(cx.vfx, cx.ui.world(), "Inter")?,
                Vec::new(),
            ))
        })?;
        client.try_step()?;
        assert_eq!(client.game().1, [Edge::Apply, Edge::Expire]);
        client.try_step()?;
        assert_eq!(client.game().1, [Edge::Apply, Edge::Expire]);
        Ok(())
    }

    // Render at 18 pixels in one colour so palette changes cannot
    // hide two icons with the same silhouette.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn monochrome_icons_have_distinct_pixels() -> Result<(), crate::Error> {
        use crate::app::{Game, InitCx, SimCx, UiCx};
        use crate::headless::{Gpu, Headless, HeadlessConfig};
        use glam::Mat4;
        struct Gallery(Pips);
        impl Game for Gallery {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn ui(&mut self, _: &mut UiCx<'_>) {}
            fn present(&mut self, cx: &mut PresentCx<'_>) {
                cx.camera.set_view_projection(Mat4::IDENTITY);
                for (i, cue) in ORDER.into_iter().enumerate() {
                    cx.vfx.quad(Quad {
                        origin: Vec3::new((i as f32 - 4.0) / 4.5, 0.0, 0.5),
                        right: Vec3::X * (18.0 / 288.0),
                        up: Vec3::Y * (18.0 / 64.0),
                        tint: [1.0; 4],
                        ..self.0.quad(cue, false)
                    });
                }
            }
        }
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Any,
                size: [288, 64],
                ..Default::default()
            },
            |cx: &mut InitCx<'_>| Ok(Gallery(Pips::new(cx.vfx, cx.ui.world(), "Inter")?)),
        )?;
        for _ in 0..3 {
            client.try_step()?;
        }
        let image = client.try_screenshot()?;
        let mut masks = Vec::<u128>::new();
        for (i, cue) in ORDER.into_iter().enumerate() {
            let mut mask = 0u128;
            for y in 27..37 {
                for x in 11..21 {
                    let r = image.rgba[4 * (y * 288 + i * 32 + x)];
                    mask = mask << 1 | u128::from(r > 150);
                }
            }
            assert!(mask.count_ones() > 8, "missing {cue:?}");
            for (j, other) in masks.iter().enumerate() {
                assert!(
                    (mask ^ other).count_ones() >= 5,
                    "{cue:?} resembles {:?}",
                    ORDER[j]
                );
            }
            masks.push(mask);
        }
        Ok(())
    }
}
