//! Layout on a phone: safe-area insets, orientation and the scale a small, dense screen
//! needs.
//!
//! A desktop window has no insets, is always landscape and lays out at the reference scale.
//! A phone in a browser (or, later, a native app) has a notch or a home indicator to stay
//! clear of, rotates between portrait and landscape, and reports a device pixel ratio much
//! larger than its logical width. This module carries the three values a game reads to deal
//! with that:
//!
//! - [`SafeArea`]: the insets of the usable screen, in logical pixels. The client sets it
//!   from the browser's CSS `env(safe-area-inset-*)` values, and the UI lays each screen out
//!   inside the remaining rectangle. Native desktop keeps it at [`SafeArea::ZERO`].
//! - [`Orientation`]: [`Portrait`](Orientation::Portrait) or
//!   [`Landscape`](Orientation::Landscape), derived from the window size, so a layout can
//!   branch on a rotation.
//! - [`UiScale`]: the policy behind [`Ui::set_scale_policy`](crate::Ui::set_scale_policy).
//!   [`UiScale::Reference`], the default, is the long-standing behaviour: the viewport
//!   measured against a 2560 by 1440 reference. [`UiScale::Auto`] also keeps a minimum
//!   logical width and about one layout unit per logical pixel on a dense small screen, so
//!   text and [`MIN_TOUCH_TARGET`] stay readable on a phone.
//!
//! - [`SizeClass`]: a named range of window shapes from a screen's `size_classes`, so one
//!   screen can rearrange itself for a desk, a phone held tall and a phone held wide.
//!
//! Logical pixels are the units a platform reports: CSS pixels in a browser, points on iOS.
//! The UI converts them to physical pixels with the window's scale factor before it lays out,
//! so insets mean the same thing on a 1x desktop and a 3x phone.

use crate::draw::Rect;
use glam::Vec2;
use serde::Deserialize;

/// The smallest edge a touch target should have, in logical pixels.
///
/// A button, a virtual stick or any other control a finger presses scales its hit area up to
/// at least this size. It is the familiar 44 point guideline shared by the mobile platforms.
pub const MIN_TOUCH_TARGET: f32 = 44.0;

/// The viewport the default layout scale is measured against: 2560 by 1440 physical pixels.
pub const REFERENCE_SIZE: [f32; 2] = [2560.0, 1440.0];

/// The narrowest layout [`UiScale::Auto`] allows, in layout units.
///
/// Auto never picks a scale that would leave fewer units than this across the window, so a
/// phone keeps a layout wide enough for a readable column of text. The default suits a phone
/// held in portrait; a game that wants a roomier column computes its own scale with
/// [`UiScale::base`] and passes it to [`Ui::set_scale_override`](crate::Ui::set_scale_override).
pub const AUTO_MIN_LOGICAL_WIDTH: f32 = 400.0;

/// The insets of the usable part of the screen, in logical pixels.
///
/// The top inset clears a notch or a status bar, the bottom one a home indicator, and the
/// left and right ones the rounded corners and the cutout in landscape. All four are zero on
/// a desktop window and on a page that has not asked for `viewport-fit=cover`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeArea {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl SafeArea {
    /// No insets: the whole window is usable.
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// The same inset on every edge.
    pub const fn all(inset: f32) -> Self {
        Self::new(inset, inset, inset, inset)
    }

    /// Insets with any negative or non-finite value treated as zero.
    pub fn sanitized(self) -> Self {
        let edge = |value: f32| {
            if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            }
        };
        Self {
            top: edge(self.top),
            right: edge(self.right),
            bottom: edge(self.bottom),
            left: edge(self.left),
        }
    }

    pub fn is_zero(self) -> bool {
        self == Self::ZERO
    }

    /// The width and height the insets take: left plus right, top plus bottom.
    pub fn size(self) -> Vec2 {
        Vec2::new(self.left + self.right, self.top + self.bottom)
    }

    /// The same edges in physical pixels, given the window's device pixel ratio.
    pub fn physical(self, scale_factor: f32) -> Self {
        let factor = if scale_factor.is_finite() {
            scale_factor.max(0.0)
        } else {
            1.0
        };
        Self {
            top: self.top * factor,
            right: self.right * factor,
            bottom: self.bottom * factor,
            left: self.left * factor,
        }
    }

    /// `size` with the insets taken off, never below zero. Pass and get the same unit: the
    /// client passes physical pixels once it has multiplied by the scale factor.
    pub fn inset(self, size: Vec2) -> Vec2 {
        (size - self.sanitized().size()).max(Vec2::ZERO)
    }

    /// The rectangle left for layout in `size`, with the top-left inset as its origin. The
    /// UI lays a screen out inside this rectangle, and a game can use it to place a control
    /// clear of the notch itself.
    pub fn rect(self, size: Vec2) -> Rect {
        let area = self.sanitized();
        Rect::new(Vec2::new(area.left, area.top).min(size), area.inset(size))
    }
}

/// Which way round the window is.
///
/// A square window counts as landscape, the desktop default, so a game that only changes
/// layout in portrait keeps its desktop behaviour at any size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    Landscape,
    Portrait,
}

impl Orientation {
    /// The orientation of a window `size` in any unit, usually physical pixels.
    pub fn of(size: [u32; 2]) -> Self {
        if size[1] > size[0] {
            Self::Portrait
        } else {
            Self::Landscape
        }
    }

    pub fn is_portrait(self) -> bool {
        self == Self::Portrait
    }

    pub fn is_landscape(self) -> bool {
        self == Self::Landscape
    }
}

/// A named range of window shapes, from a screen's `size_classes`.
///
/// Bounds are inclusive and measured on the whole window in logical pixels (physical pixels
/// over the scale factor), the units a browser's media queries use. They do not depend on the
/// UI scale, so a game may pick its scale from the class without a loop. The aspect is width
/// over height. A class with no bounds holds for every window.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SizeClass {
    pub(crate) name: String,
    min_width: Option<f32>,
    max_width: Option<f32>,
    min_height: Option<f32>,
    max_height: Option<f32>,
    min_aspect: Option<f32>,
    max_aspect: Option<f32>,
    orientation: Option<Orientation>,
}

impl SizeClass {
    /// Whether a window `logical` pixels across and down is in this class.
    pub(crate) fn holds(&self, logical: Vec2) -> bool {
        let within = |value: f32, min: Option<f32>, max: Option<f32>| {
            min.is_none_or(|min| value >= min) && max.is_none_or(|max| value <= max)
        };
        let aspect = if logical.y > 0.0 {
            logical.x / logical.y
        } else {
            f32::INFINITY
        };
        let orientation = if logical.y > logical.x {
            Orientation::Portrait
        } else {
            Orientation::Landscape
        };
        within(logical.x, self.min_width, self.max_width)
            && within(logical.y, self.min_height, self.max_height)
            && within(aspect, self.min_aspect, self.max_aspect)
            && self.orientation.is_none_or(|o| o == orientation)
    }

    /// Checks a class read from data: a name, and finite nonnegative bounds in order.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("a size class needs a name".into());
        }
        for (what, min, max) in [
            ("width", self.min_width, self.max_width),
            ("height", self.min_height, self.max_height),
            ("aspect", self.min_aspect, self.max_aspect),
        ] {
            if [min, max]
                .into_iter()
                .flatten()
                .any(|bound| !bound.is_finite() || bound < 0.0)
                || min.zip(max).is_some_and(|(min, max)| min > max)
            {
                return Err(format!(
                    "size class {}: {what} bounds must be finite, nonnegative and in order",
                    self.name
                ));
            }
        }
        Ok(())
    }
}

/// How the UI turns the window size into layout units.
///
/// The scale is physical pixels per layout unit: a node sized 100 by 40 draws 100 by 40
/// multiplied by the scale. [`Ui::set_scale`](crate::Ui::set_scale) multiplies the chosen
/// base scale by the player's saved preference in either policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UiScale {
    /// The viewport measured against [`REFERENCE_SIZE`], the smaller dimension winning.
    ///
    /// This is the default and exactly what the UI has always done: a 2560 by 1440 window
    /// gives a scale of 1, a 1280 by 720 one gives 0.5, and a 390 by 844 phone gives 0.15,
    /// which is why a phone needs [`Auto`](UiScale::Auto). Desktop games keep this policy.
    #[default]
    Reference,
    /// A scale that keeps a phone readable and touch-sized.
    ///
    /// It is the reference scale, raised to at least one unit per logical pixel (so a
    /// [`MIN_TOUCH_TARGET`] is a real finger's width) and never so large that the layout
    /// falls below [`AUTO_MIN_LOGICAL_WIDTH`] units across. A 390 by 844 window at a scale
    /// factor of 3 therefore lays out 400 units wide instead of 2560, and a 2560 by 1440
    /// desktop window at 1x still lays out at 1. Rotating the same phone to landscape keeps
    /// units at about one CSS pixel each.
    Auto,
}

impl UiScale {
    /// The base layout scale this policy gives `viewport` (physical pixels) on a display with
    /// `scale_factor` physical pixels per logical pixel.
    ///
    /// This is the scale before the player's saved preference is applied, which
    /// [`Ui::layout_scale`](crate::Ui::layout_scale) multiplies on top.
    pub fn base(self, viewport: Vec2, scale_factor: f32) -> f32 {
        let reference = (viewport / Vec2::from(REFERENCE_SIZE)).min_element();
        match self {
            Self::Reference => reference,
            Self::Auto => {
                let factor = if scale_factor.is_finite() {
                    scale_factor.max(0.1)
                } else {
                    1.0
                };
                let units_per_logical = if viewport.x > 0.0 {
                    viewport.x / AUTO_MIN_LOGICAL_WIDTH
                } else {
                    factor
                };
                reference.max(factor.min(units_per_logical))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_safe_rect_takes_the_insets_off_the_window() {
        let area = SafeArea::new(10.0, 20.0, 30.0, 40.0);
        assert_eq!(area.size(), Vec2::new(60.0, 40.0));
        assert_eq!(area.inset(Vec2::new(400.0, 800.0)), Vec2::new(340.0, 760.0));
        let rect = area.rect(Vec2::new(400.0, 800.0));
        assert_eq!(rect.min, Vec2::new(40.0, 10.0));
        assert_eq!(rect.size, Vec2::new(340.0, 760.0));
        assert_eq!(rect.max(), Vec2::new(380.0, 770.0));
        // Insets larger than the window leave nothing, and the origin stays inside it.
        let cramped = SafeArea::all(500.0).rect(Vec2::new(400.0, 300.0));
        assert_eq!(cramped.size, Vec2::ZERO);
        assert!(cramped.min.cmpge(Vec2::ZERO).all());
        assert!(cramped.min.cmple(Vec2::new(400.0, 300.0)).all());
        // A hand-made negative edge cannot grow the rect.
        let negative = SafeArea {
            top: -10.0,
            ..SafeArea::ZERO
        }
        .rect(Vec2::new(100.0, 100.0));
        assert_eq!(negative, Rect::new(Vec2::ZERO, Vec2::new(100.0, 100.0)));
    }

    #[test]
    fn negative_and_non_finite_insets_are_dropped() {
        let area = SafeArea::new(-4.0, f32::NAN, f32::INFINITY, 8.0).sanitized();
        assert_eq!(area, SafeArea::new(0.0, 0.0, 0.0, 8.0));
        assert!(SafeArea::ZERO.is_zero());
    }

    #[test]
    fn a_logical_inset_becomes_physical_pixels_at_the_device_ratio() {
        let area = SafeArea::new(10.0, 20.0, 30.0, 40.0);
        assert_eq!(area.physical(3.0), SafeArea::new(30.0, 60.0, 90.0, 120.0));
        // 390 by 844 CSS pixels at 3x is 1170 by 2532 physical.
        let rect = area.physical(3.0).rect(Vec2::new(1170.0, 2532.0));
        assert_eq!(rect.min, Vec2::new(120.0, 30.0));
        assert_eq!(rect.size, Vec2::new(990.0, 2412.0));
    }

    #[test]
    fn orientation_follows_the_window_size() {
        assert_eq!(Orientation::of([390, 844]), Orientation::Portrait);
        assert_eq!(Orientation::of([844, 390]), Orientation::Landscape);
        assert_eq!(Orientation::of([800, 800]), Orientation::Landscape);
        assert_eq!(Orientation::of([0, 0]), Orientation::Landscape);
        assert!(Orientation::of([1080, 1920]).is_portrait());
    }

    #[test]
    fn auto_scale_keeps_a_phone_readable_and_a_desktop_unchanged() {
        // 390 by 844 in CSS pixels at a scale factor of 3 is a 1170 by 2532 window.
        let phone = Vec2::new(1170.0, 2532.0);
        let reference = UiScale::Reference.base(phone, 3.0);
        assert!((reference - 0.457).abs() < 0.001);
        let auto = UiScale::Auto.base(phone, 3.0);
        // 1170 / 400: the layout is exactly AUTO_MIN_LOGICAL_WIDTH units wide.
        assert!((auto - 2.925).abs() < 0.001);
        assert!((phone.x / auto - AUTO_MIN_LOGICAL_WIDTH).abs() < 0.01);
        // A touch target is a thumb's width: 44 units at this scale are 44 logical pixels.
        let logical = MIN_TOUCH_TARGET * auto / 3.0;
        assert!((logical - 42.9).abs() < 0.2);

        // The desktop design size keeps the reference scale, so the reference look is the
        // same before and after a game opts into Auto.
        let desktop = Vec2::new(2560.0, 1440.0);
        assert_eq!(UiScale::Reference.base(desktop, 1.0), 1.0);
        assert_eq!(UiScale::Auto.base(desktop, 1.0), 1.0);
        // A larger 1x window stays at the reference scale: the density floor cannot win.
        let large = Vec2::new(5120.0, 2880.0);
        assert_eq!(
            UiScale::Auto.base(large, 1.0),
            UiScale::Reference.base(large, 1.0)
        );
        // On a 1x screen one unit is one pixel even below the design size, and a 2x screen
        // gives two: that is the "one logical pixel per unit" floor doing its job.
        assert_eq!(UiScale::Auto.base(Vec2::new(1920.0, 1080.0), 1.0), 1.0);
        assert_eq!(UiScale::Auto.base(Vec2::new(3840.0, 2160.0), 2.0), 2.0);
        // The default policy is untouched at every one of those sizes.
        assert_eq!(
            UiScale::Reference.base(Vec2::new(1920.0, 1080.0), 1.0),
            0.75
        );
        assert_eq!(UiScale::Reference.base(Vec2::new(3840.0, 2160.0), 2.0), 1.5);
    }
}
