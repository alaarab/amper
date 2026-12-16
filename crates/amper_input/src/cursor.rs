//! Window cursor images, visibility and confinement.

use amper_client_core::glam::Vec2;
use winit::{
    error::ExternalError,
    window::{CursorGrabMode, CursorIcon, CustomCursor, Window},
};

/// Which custom cursor image the reticle shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorReticle {
    /// The ordinary cursor.
    #[default]
    Default,
    /// The cursor is over something it can act on.
    Active,
    /// The cursor is over something it cannot act on.
    Disabled,
}

#[allow(non_upper_case_globals)]
impl CursorReticle {
    /// The former name of [`CursorReticle::Active`].
    #[deprecated(note = "renamed to CursorReticle::Active")]
    pub const CanCast: Self = Self::Active;
    /// The former name of [`CursorReticle::Disabled`].
    #[deprecated(note = "renamed to CursorReticle::Disabled")]
    pub const OutOfRange: Self = Self::Disabled;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
/// Cursor positions and presentation requests for the current frame.
pub struct CursorState {
    /// Pointer location in physical window pixels when available.
    pub pixels: Option<Vec2>,
    /// Optional game-supplied projection onto the ground plane.
    pub ground: Option<Vec2>,
    /// Image role the presenter should select.
    pub reticle: CursorReticle,
    /// Whether the window should show its hardware pointer.
    pub visible: bool,
    /// Whether to request that the pointer stay inside the window.
    pub confined: bool,
}

/// Precreate these hardware cursors with `ActiveEventLoop::create_custom_cursor`.
#[derive(Default)]
pub struct CursorImages {
    /// Ordinary pointer and fallback for missing images. Absence uses the system default.
    pub default: Option<CustomCursor>,
    /// Optional image for an available interaction.
    pub active: Option<CustomCursor>,
    /// Optional image for an unavailable interaction.
    pub disabled: Option<CustomCursor>,
}

/// Keep one presenter per window. Window calls occur only when presentation changes.
#[derive(Default)]
pub struct CursorPresenter {
    reticle: Option<CursorReticle>,
    visible: Option<bool>,
    /// The grab the window last accepted. Unset until a request succeeds.
    confined: Option<bool>,
    grab_failed: bool,
}

impl CursorPresenter {
    /// Apply the current cursor state. Where the window system cannot confine a cursor
    /// (macOS and the web have no confined grab) or refuses for now (an X11 window that
    /// is not viewable yet, or another client holding the pointer), the cursor stays free
    /// and usable, and the request is made again on every call until it is accepted or no
    /// longer wanted. A failure is returned once, not on each retry.
    pub fn apply(
        &mut self,
        window: &Window,
        images: &CursorImages,
        state: CursorState,
    ) -> Result<(), ExternalError> {
        if self.reticle != Some(state.reticle) {
            let image = match state.reticle {
                CursorReticle::Default => images.default.as_ref(),
                CursorReticle::Active => images.active.as_ref(),
                CursorReticle::Disabled => images.disabled.as_ref(),
            };
            if let Some(image) = image.or(images.default.as_ref()) {
                window.set_cursor(image.clone());
            } else {
                window.set_cursor(CursorIcon::Default);
            }
            self.reticle = Some(state.reticle);
        }
        if self.visible != Some(state.visible) {
            window.set_cursor_visible(state.visible);
            self.visible = Some(state.visible);
        }
        self.grab(state.confined, |mode| window.set_cursor_grab(mode))
    }

    fn grab(
        &mut self,
        confined: bool,
        set: impl FnOnce(CursorGrabMode) -> Result<(), ExternalError>,
    ) -> Result<(), ExternalError> {
        if self.confined == Some(confined) {
            return Ok(());
        }
        let result = set(if confined {
            CursorGrabMode::Confined
        } else {
            CursorGrabMode::None
        });
        let failed = result.is_err();
        if !failed {
            self.confined = Some(confined);
        }
        if std::mem::replace(&mut self.grab_failed, failed) {
            return Ok(());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_confinement_is_retried_until_accepted_and_reported_once() {
        let mut presenter = CursorPresenter::default();
        let mut calls = Vec::new();
        let mut grab = |presenter: &mut CursorPresenter, confined, accept: bool| {
            presenter
                .grab(confined, |mode| {
                    calls.push(mode);
                    accept.then_some(()).ok_or(ExternalError::Ignored)
                })
                .is_ok()
        };
        // The window refuses twice: the first failure is reported, the retry is quiet.
        assert!(!grab(&mut presenter, true, false));
        assert!(grab(&mut presenter, true, false));
        assert!(grab(&mut presenter, true, true));
        // Accepted: nothing more to ask until the request changes.
        assert!(grab(&mut presenter, true, true));
        assert!(grab(&mut presenter, false, true));
        // A later refusal is a new failure.
        assert!(!grab(&mut presenter, true, false));
        assert_eq!(
            calls,
            [
                CursorGrabMode::Confined,
                CursorGrabMode::Confined,
                CursorGrabMode::Confined,
                CursorGrabMode::None,
                CursorGrabMode::Confined
            ]
        );
    }
}
