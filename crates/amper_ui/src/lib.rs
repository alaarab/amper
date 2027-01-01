//! Retained screen and world-space user interfaces.
//!
//! Screens are loaded from JSON: a tree of boxes, text, images, buttons and lists, laid out
//! with Taffy and shaped with cosmic-text. [`Ui`] keeps the screen stack, focus, input and the
//! per-frame layout, and emits [`UiAction`]s for the game to handle. World-space bars,
//! numbers and markers are a separate pass in [`WorldUi`], and [`Widget`] plus
//! `Ui::immediate` cover custom drawing.
//!
//! # Main types
//!
//! - [`Ui`]: loaded screens, stack, layout, input and composition.
//! - [`Model`] and [`ItemModel`]: values bound into screen templates.
//! - [`ScreenId`] and [`LayerName`]: a loaded screen and its default layer: overlay, menu,
//!   modal or toast.
//! - [`UiAction`]: a named action with its node, pointer and optional value.
//! - [`KeyStroke`], [`UiInput`] and [`NativeIme`]: input and text editing; [`Autofill`]
//!   marks username and password fields for the platform's password AutoFill.
//! - [`Widget`]: custom measure, draw and input for one node.
//! - [`WorldUi`], [`Bar`] and [`Marker`]: bars, numbers and markers over the 3D view.
//! - [`Motion`] and [`Easing`]: tweened layout and opacity.
//! - [`ScreenAssets`]: fonts and images shared by screens.
//! - [`SafeArea`], [`Orientation`] and [`UiScale`]: phone screens, rotation and small-screen
//!   scaling.
//!
//! # Features
//!
//! - `webgpu`: needs `amper_render/webgpu` for the browser backend.
//! - `webgl2`: selects `amper_render/webgl2` instead.
//! - `dev`: the UI inspector (`Ui::set_inspector`) and, on native, live reload of screens from
//!   their files (`Ui::set_live_reload`, `Ui::reload_files`). Off in shipping builds.
//!
//! # Platform notes
//!
//! Native builds get clipboard and IME through the window system. A browser build uses the
//! page's text input through its own IME bridge, and touch drives the same pointer path as a
//! mouse. A page that asks for `viewport-fit=cover` also supplies the screen's safe-area
//! insets, which the layout keeps clear of; see [`SafeArea`].
//!
//! # Example
//!
//! Interning an action name once, then comparing it with what the UI emitted:
//!
//! ```
//! use amper_ui::Ui;
//!
//! let mut ui = Ui::default();
//! let play = ui.intern_action("play");
//! assert_eq!(ui.action_name(play), Some("play"));
//! ```
#![allow(clippy::disallowed_methods)]

pub mod ability;
mod data;
mod draw;
mod expand;
mod host_ime;
mod input;
mod mobile;
mod model;
pub mod online;
pub mod prefabs;
pub mod remap;
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
mod source;
mod text;
mod tree;
#[cfg(any(test, target_os = "ios", target_arch = "wasm32"))]
mod utf16;
pub use accesskit;
pub use tree::accessibility;
mod world;

pub use data::{MIN_FONT_SIZE, ScreenAssets, TextOverflow};
pub use draw::{OnDemandImage, Rect, Rgba};
pub use host_ime::Autofill;
#[cfg(any(test, target_os = "ios"))]
pub use host_ime::{HostField, HostIme, TextHost};
#[cfg(target_arch = "wasm32")]
pub use input::WebIme;
pub use input::{Clipboard, Direction, ImeEdit, KeyStroke, MenuActions, NativeIme, UiInput};
pub use mobile::{
    AUTO_MIN_LOGICAL_WIDTH, MIN_TOUCH_TARGET, Orientation, REFERENCE_SIZE, SafeArea, UiScale,
};
use model::Value;
pub use model::{ItemModel, Model};
pub use text::locale::{PluralCategory, StringTable, pseudo_localize};
#[cfg(feature = "dev")]
#[doc(hidden)]
pub use text::report::{GlyphReport, GlyphRow};
pub use text::{RichText, TextAlign, TextMetrics};
#[cfg(feature = "dev")]
#[doc(hidden)]
pub use tree::AtlasUsage;
#[cfg(feature = "dev")]
pub use tree::NodeInfo;
pub use tree::{Easing, Motion, Ui, UiStats};
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
pub use tree::{PanelDraft, PanelText, RELOAD_QUIET, UiReload};
pub use world::{
    Bar, BarLayout, BarOptions, DEFAULT_BAR_SIZE, LabelEffects, LabelOutline, LabelShadow, Marker,
    MarkerStyle, Number, NumberOptions, WorldUi, WorldUiCall, project,
};

/// The former name of [`BarLayout`].
#[deprecated(note = "renamed to BarLayout")]
pub type PlateLayout = BarLayout;

use amper_client_core::Rgb;
use glam::Vec2;
use serde::Deserialize;

macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub struct $name(pub u32);
    )+};
}
ids!(ScreenId, SlotId, NodeRef, TextRef, StyleId);

/// A screen's layer in the default stack, back to front. The four names are defaults, not a
/// fixed set of roles: a game puts a screen in the layer whose place in the stack fits it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerName {
    /// The in-game overlay: status, timers and controls drawn over the scene.
    Hud,
    /// A full-screen menu under a modal.
    Menu,
    /// A dialog or popup above the menu.
    Modal,
    /// A transient message above everything.
    Toast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Int,
    Float,
    Bool,
    Text,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiAction {
    /// Stable for the lifetime of the UI. Resolve with `Ui::action_name`.
    pub name: TextRef,
    pub index: Option<usize>,
    /// Physical viewport pixels, top-left origin. Absent for keyboard/gamepad.
    pub pointer: Option<Vec2>,
    pub node: NodeRef,
    /// Slider, toggle or cycler value when the action changes it.
    pub value: Option<f32>,
}

/// Where screen data wrote a node, from [`Ui::node_origin`]: for tools such as an inspector,
/// and for a game's own error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeOrigin<'a> {
    /// The screen file, or the file a fragment was loaded from.
    pub file: &'a str,
    /// A JSON pointer to the node's object in `file`, such as `/root/box/children/2`. Every
    /// pass of a `for` block shares its template's pointer.
    pub pointer: &'a str,
    /// The `for` indices and fragment instances the node was stamped through, outermost
    /// first: `row=1 > cell`. Empty for a node written directly in its screen.
    pub via: &'a str,
}

pub struct NodeView<'a> {
    pub id: NodeRef,
    pub name: &'a str,
    /// Physical pixels when drawing. Measurement uses reference units.
    pub size: Vec2,
}

pub struct Draw2d<'a> {
    /// Quad coordinates are local to the node unless its coordinate space is viewport.
    pub quads: &'a mut Vec<Quad>,
}

#[derive(Clone, Copy)]
pub struct Quad {
    pub at: Vec2,
    pub size: Vec2,
    pub color: Rgb,
}

/// Custom measure, draw and optional input for one node in a screen. Register one with
/// `Ui::register_widget`; the node names it in its JSON.
pub trait Widget {
    /// Supply a role, name and state for a custom control after layout.
    fn accessibility(&self, _id: NodeRef, _model: &Model, _node: &mut accesskit::Node) {}
    /// Handle an advertised assistive action. Return true to suppress default handling.
    fn accessibility_action(&mut self, _id: NodeRef, _request: &accesskit::ActionRequest) -> bool {
        false
    }
    fn measure(&self, node: &NodeView<'_>, avail: Vec2) -> Vec2;
    fn draw(&self, node: &NodeView<'_>, model: &Model, d: &mut Draw2d<'_>);
    /// Handle a pointer event over the node, or [`UiInput::Accept`] while it has the focus.
    ///
    /// A [`UiInput::Press`] is followed by [`UiInput::Release`] when the pointer lifts over the
    /// node, or by [`UiInput::PointerLeft`] when the press ends in any other way: it lifts
    /// elsewhere, scrolls the list around the node, is cancelled, a dialog opens, or the screen is
    /// loaded again. Stop dragging on either.
    fn input(&mut self, _node: &NodeView<'_>, _ev: &UiInput) -> Option<UiAction> {
        None
    }
}

/// Ready-to-load modal screen with a backdrop and apply/cancel actions.
/// The modal starts focused on Cancel. Back emits `cancel`. Pop the layer after
/// handling either action. See [Ui::load_screen] for a loading example.
pub const DIALOG_SCREEN: &[u8] = include_bytes!("dialog.json");

/// A text node that failed one or both screen checks, in logical pixels.
#[derive(Debug)]
pub struct TextViolation<'a> {
    /// Source location after expansion.
    pub origin: NodeOrigin<'a>,
    /// Node identifier.
    pub id: &'a str,
    /// List row when the node belongs to an item.
    pub row: Option<usize>,
    /// Whether the font falls below the minimum.
    pub below_floor: bool,
    /// Whether the text was cut short.
    pub truncated: bool,
    /// Required minimum in logical pixels.
    pub floor: f32,
    /// Measured font size in logical pixels.
    pub font_size: f32,
}
impl std::fmt::Display for TextViolation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}{} {} {}",
            self.origin.file, self.origin.pointer, self.origin.via, self.id
        )?;
        if let Some(row) = self.row {
            write!(f, " row {row}")?;
        }
        if self.below_floor {
            write!(f, " {}px below {}px", self.font_size, self.floor)?;
        }
        if self.truncated {
            write!(f, " truncated")?;
        }
        Ok(())
    }
}

/// Browser tests cannot read the host checkout. Use the same fonts on both targets.
#[cfg(test)]
fn test_font(name: &str) -> amper_client_core::DataPath {
    let bytes: &[u8] = match name {
        "Inter-Regular.ttf" => {
            include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf")
        }
        "NotoSansArabic.ttf" => {
            include_bytes!("../../../tests/golden/ui-kit/fonts/NotoSansArabic.ttf")
        }
        _ => panic!("unknown test font {name}"),
    };
    amper_client_core::DataPath::from_bytes(name.to_owned(), bytes, 0)
}

/// One frame of developer annotations in viewport pixels, using the inspector font.
#[cfg(feature = "dev")]
#[derive(Default)]
pub struct DevOverlay {
    /// Physical-pixel widget geometry above the editor panels and below text.
    pub widget_quads: Vec<Quad>,
    pub scene_window: Option<Rect>,
    pub fitted_values: Vec<(glam::Vec2, String, Rgba, f32)>,
    pub images: Vec<(Rect, String)>,
    pub panels: Vec<Rect>,
    pub lines: Vec<(glam::Vec2, glam::Vec2, f32, Rgba)>,
    /// Source text placed on a ten logical pixel grid.
    pub code: Vec<(glam::Vec2, String, Rgba)>,
    pub labels: Vec<(glam::Vec2, String, Rgba)>,
}

/// Player limit for camera and element shake. Saved as a legacy strength.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "f32", into = "f32")]
pub enum ScreenShake {
    /// Suppress shake.
    Off,
    /// Half the capped displacement.
    #[default]
    Low,
    /// Allow the full capped displacement.
    Full,
}

impl From<f32> for ScreenShake {
    fn from(value: f32) -> Self {
        if value <= 0. {
            Self::Off
        } else if value <= 0.5 {
            Self::Low
        } else {
            Self::Full
        }
    }
}
impl From<ScreenShake> for f32 {
    fn from(value: ScreenShake) -> Self {
        match value {
            ScreenShake::Off => 0.,
            ScreenShake::Low => 0.5,
            ScreenShake::Full => 1.,
        }
    }
}

/// Maximum duration of a burst, in seconds.
pub const SHAKE_SECONDS: f32 = 0.15;
