//! Panel geometry in logical pixels. The host supplies its own drawing and input context.
#![allow(
    clippy::disallowed_methods,
    reason = "editor UI runs outside deterministic simulation"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Where a panel takes space from the viewport.
pub enum Dock {
    /// Reserve width along the left edge.
    Left,
    /// Reserve width along the right edge.
    Right,
    /// Reserve height below the viewport.
    Bottom,
    /// Claim the remaining work area for a positive extent, otherwise take zero height.
    Workspace,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
/// A rectangle allocated by the panel host in logical pixels.
pub struct Bounds {
    /// Left edge in logical pixels.
    pub x: f32,
    /// Top edge in logical pixels.
    pub y: f32,
    /// Horizontal span in logical pixels.
    pub width: f32,
    /// Vertical span in logical pixels.
    pub height: f32,
}

impl Bounds {
    /// Reserve a strip, leaving the remaining viewport in self.
    pub fn take(&mut self, dock: Dock, extent: f32) -> Self {
        let mut panel = *self;
        match dock {
            Dock::Left | Dock::Right => {
                panel.width = extent.clamp(0., self.width);
                self.width -= panel.width;
                if dock == Dock::Left {
                    self.x += panel.width;
                } else {
                    panel.x += self.width;
                }
            }
            Dock::Workspace => {
                if extent > 0. {
                    self.height = 0.;
                } else {
                    panel.height = 0.;
                }
            }
            Dock::Bottom => {
                panel.height = extent.clamp(0., self.height);
                self.height -= panel.height;
                panel.y += self.height;
            }
        }
        panel
    }
}

/// An editor extension drawn inside host-provided bounds using context `C`.
pub trait EditorPanel<C: ?Sized> {
    /// Rebind scene-local resources after the workspace has checked for unsaved edits.
    fn scene_switched(&mut self, _path: &std::path::Path) {}
    /// Open a named workspace tool if this panel provides it.
    fn open_tool(&mut self, _name: &str) -> bool {
        false
    }
    /// Identify a panel contributed by an extension.
    fn plugin_panel(&self) -> bool {
        false
    }
    /// A resource being edited independently of the scene.
    fn unsaved(&self) -> bool {
        false
    }
    /// Persists a panel's resource edits, doing nothing by default.
    ///
    /// # Errors
    /// Reports resource or scene update failures to the host.
    fn save_resource(
        &mut self,
        _scene: &mut dyn crate::SceneAdapter,
        _history: &mut crate::History,
    ) -> std::io::Result<()> {
        Ok(())
    }
    /// Height of the resizable asset grid, excluding any preview above it.
    fn asset_grid_height(&self) -> Option<f32> {
        None
    }
    /// Route the free canvas to this panel as its resource bounds.
    fn owns_viewport(&self) -> bool {
        false
    }
    /// Hide scene tools while a resource owns the canvas.
    fn scene_only(&self) -> bool {
        false
    }
    /// Claim the inspector while this panel edits a resource.
    fn inspects_resource(&self) -> bool {
        false
    }
    /// An open debugger replaces the asset grid and may own the hierarchy.
    fn debugger_remote(&self) -> Option<bool> {
        None
    }
    /// Chooses the panel's location in the remaining workspace.
    fn dock(&self) -> Dock;
    /// Requested strip thickness in logical pixels. A positive workspace extent claims the
    /// remaining area.
    fn extent(&self) -> f32;
    /// Handles drawing and input within the allocated rectangle.
    fn show(&mut self, cx: &mut C, bounds: Bounds);
}

#[test]
fn strips_do_not_overlap() {
    let mut viewport = Bounds {
        width: 100.,
        height: 80.,
        ..Default::default()
    };
    assert_eq!(viewport.take(Dock::Left, 20.).width, 20.);
    assert_eq!(viewport.take(Dock::Right, 30.).x, 70.);
    assert_eq!(
        viewport.take(Dock::Bottom, 10.),
        Bounds {
            x: 20.,
            y: 70.,
            width: 50.,
            height: 10.
        }
    );
    assert_eq!(viewport.take(Dock::Right, 90.).width, 50.);
    assert_eq!(viewport.width, 0.);
}
