//! Physical bindings shared by the live overlay and the desktop camera.
use winit::keyboard::{KeyCode, PhysicalKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Editor command resolved from a physical key and modifier state.
pub enum Action {
    /// Show or hide the live editor.
    Toggle,
    /// Dismiss the current edit with Escape.
    Cancel,
    /// Commit text or frame the active tree item.
    Confirm,
    /// Backspace over the previous character.
    Erase,
    /// Clear the active text field or select all text in the inspector filter.
    Clear,
    /// Edit the selected entity path.
    Rename,
    /// Open the child creation chooser.
    Child,
    /// Center the camera on the selection.
    Frame,
    /// Activate the translation tool.
    Move,
    /// Activate the rotation tool.
    Rotate,
    /// Activate the scaling tool.
    Scale,
    /// Switch between local and world axes.
    SpaceMode,
    /// Switch the pivot used for a group transform.
    Pivot,
    /// Toggle snapping for transforms.
    Snap,
    /// Reverse the most recent undoable edit.
    Undo,
    /// Reapply an undone edit.
    Redo,
    /// Request a scene save.
    Save,
    /// Cut the selection for moving elsewhere.
    Cut,
    /// Select the focused tree row with Space.
    SelectRow,
    /// Copy the selection for later placement.
    Copy,
    /// Insert clipboard content at the destination.
    Paste,
    /// Create a copy of the selection.
    Duplicate,
    /// Delete the selection and its descendants.
    Remove,
    /// Navigate to the previous tree row or orbit upward.
    Up,
    /// Navigate to the next tree row or orbit downward.
    Down,
    /// Collapse a row, navigate to its parent or orbit left.
    Left,
    /// Expand a row, visit its first child or orbit right.
    Right,
    /// Extend a selection or enable fine adjustment with Shift.
    Extend,
    /// Toggle clicked selections, snap scrubbing or restore a starred value.
    Modify,
    /// Fly the viewport camera forward.
    Forward,
    /// Fly the viewport camera backward.
    Backward,
    /// Fly sideways to the left.
    StrafeLeft,
    /// Fly sideways to the right.
    StrafeRight,
    /// Move the viewport camera upward.
    Rise,
    /// Move the viewport camera downward.
    Fall,
}

impl Action {
    // The sidebar accepts navigation as winit codes, independent of the binding.
    pub(super) fn navigation(self) -> Option<KeyCode> {
        Some(match self {
            Self::Left => KeyCode::ArrowLeft,
            Self::Right => KeyCode::ArrowRight,
            Self::Up => KeyCode::ArrowUp,
            Self::Down => KeyCode::ArrowDown,
            Self::SelectRow => KeyCode::Space,
            Self::Confirm => KeyCode::Enter,
            _ => return None,
        })
    }
}

const MAP: &[(Action, &[KeyCode], bool, &str)] = &[
    (
        Action::Toggle,
        &[KeyCode::F3],
        false,
        "Toggle the live editor",
    ),
    (
        Action::Cancel,
        &[KeyCode::Escape],
        false,
        "Cancel the current edit",
    ),
    (
        Action::Confirm,
        &[KeyCode::Enter, KeyCode::NumpadEnter],
        false,
        "Confirm text or frame the active tree item",
    ),
    (
        Action::Erase,
        &[KeyCode::Backspace],
        false,
        "Remove the last character in a text field",
    ),
    (
        Action::Clear,
        &[KeyCode::KeyA],
        true,
        "Clear the text in a path, search or filter field",
    ),
    (
        Action::Rename,
        &[KeyCode::F2],
        false,
        "Edit the selected path",
    ),
    (Action::Child, &[KeyCode::KeyN], true, "Add a child"),
    (
        Action::Frame,
        &[KeyCode::KeyF],
        false,
        "Frame the selection",
    ),
    (Action::Move, &[KeyCode::KeyW], false, "Move"),
    (Action::Rotate, &[KeyCode::KeyE], false, "Rotate"),
    (Action::Scale, &[KeyCode::KeyR], false, "Scale"),
    (
        Action::SpaceMode,
        &[KeyCode::KeyL],
        false,
        "Switch local and world axes",
    ),
    (Action::Pivot, &[KeyCode::KeyP], false, "Switch group pivot"),
    (Action::Snap, &[KeyCode::KeyG], false, "Toggle snapping"),
    (Action::Undo, &[KeyCode::KeyZ], false, "Undo"),
    (Action::Redo, &[KeyCode::KeyY], false, "Redo"),
    (Action::Save, &[KeyCode::KeyS], false, "Save"),
    (Action::Cut, &[KeyCode::KeyX], true, "Cut"),
    (
        Action::SelectRow,
        &[KeyCode::Space],
        false,
        "Select focused row",
    ),
    (Action::Copy, &[KeyCode::KeyC], true, "Copy"),
    (Action::Paste, &[KeyCode::KeyV], true, "Paste"),
    (Action::Duplicate, &[KeyCode::KeyD], false, "Duplicate"),
    (
        Action::Remove,
        &[KeyCode::Delete],
        false,
        "Delete the selection and its descendants",
    ),
    (
        Action::Up,
        &[KeyCode::ArrowUp],
        false,
        "Select the previous row or orbit up",
    ),
    (
        Action::Down,
        &[KeyCode::ArrowDown],
        false,
        "Select the next row or orbit down",
    ),
    (
        Action::Left,
        &[KeyCode::ArrowLeft],
        false,
        "Fold or select the parent, or orbit left",
    ),
    (
        Action::Right,
        &[KeyCode::ArrowRight],
        false,
        "Expand or select the first child, or orbit right",
    ),
    (
        Action::Extend,
        &[KeyCode::ShiftLeft, KeyCode::ShiftRight],
        false,
        "Extend tree selection with arrows, add with click, adjust finely or turn in place with camera arrows",
    ),
    (
        Action::Modify,
        &[
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::SuperLeft,
            KeyCode::SuperRight,
        ],
        false,
        "Toggle selection with click, snap a scrub or click a starred value to restore it",
    ),
    (Action::Forward, &[KeyCode::KeyI], false, "Fly forward"),
    (Action::Backward, &[KeyCode::KeyK], false, "Fly backward"),
    (Action::StrafeLeft, &[KeyCode::KeyJ], false, "Fly left"),
    (Action::StrafeRight, &[KeyCode::KeyU], false, "Fly right"),
    (Action::Rise, &[KeyCode::KeyO], false, "Fly up"),
    (Action::Fall, &[KeyCode::KeyH], false, "Fly down"),
];

pub fn commands() -> impl Iterator<Item = (Action, KeyCode, bool, &'static str)> {
    MAP.iter()
        .map(|&(a, keys, ctrl, label)| (a, keys[0], ctrl, label))
}

/// Resolve a physical key with the supplied control modifier state, yielding `None` for unmatched
/// input.
pub fn lookup(key: PhysicalKey, ctrl: bool) -> Option<Action> {
    let PhysicalKey::Code(code) = key else {
        return None;
    };
    MAP.iter()
        .find(|(_, keys, required, _)| (!required || ctrl) && keys.contains(&code))
        .map(|row| row.0)
}

/// Check whether any physical key bound to this action is down, ignoring modifier requirements.
pub fn held(action: Action, keys: &std::collections::BTreeSet<KeyCode>) -> bool {
    MAP.iter()
        .any(|(a, codes, _, _)| *a == action && codes.iter().any(|k| keys.contains(k)))
}

#[cfg(test)]
#[test]
fn shortcut_reference() {
    use std::fmt::Write;
    let mut page = String::from(
        "# Editor shortcuts\n\n1. Open the [live editor](editor.md) with F3. The standalone editor stays open.\n2. Click the tree to navigate with the arrows. Press Enter to frame a row.\n3. Click the standalone viewport to orbit and fly. Camera keys only apply there.\n\nUse Command in place of Ctrl on macOS. Keys follow physical keyboard positions.\n\n| Key | Action |\n| --- | --- |\n",
    );
    let mut seen = std::collections::BTreeSet::new();
    for &(action, codes, ctrl, description) in MAP {
        let mut names = codes
            .iter()
            .map(|&code| {
                assert!(seen.insert(code));
                assert_eq!(lookup(code.into(), ctrl), Some(action));
                if ctrl {
                    assert_eq!(lookup(code.into(), false), None);
                }
                match code {
                    KeyCode::NumpadEnter => "Numpad Enter".into(),
                    KeyCode::ShiftLeft | KeyCode::ShiftRight => "Shift".into(),
                    KeyCode::ControlLeft | KeyCode::ControlRight => "Ctrl".into(),
                    KeyCode::SuperLeft | KeyCode::SuperRight => "Command".into(),
                    _ => {
                        let name = format!("{code:?}");
                        name.strip_prefix("Key")
                            .or_else(|| name.strip_prefix("Arrow"))
                            .unwrap_or(&name)
                            .to_owned()
                    }
                }
            })
            .collect::<Vec<_>>();
        names.dedup();
        let names = names.join(" / ");
        writeln!(
            page,
            "| {}{} | {description} |",
            if ctrl { "Ctrl+" } else { "" },
            names
        )
        .unwrap();
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../book/src/shortcuts.md");
    if std::env::var_os("UPDATE_SHORTCUTS").is_some() {
        std::fs::write(&path, &page).unwrap();
    }
    assert_eq!(
        page,
        std::fs::read_to_string(path).unwrap(),
        "rerun with UPDATE_SHORTCUTS=1"
    );
}
