use super::*;
pub(super) fn rows() -> Vec<Row> {
    let mut rows = vec![];
    for page in [
        Page::Scenes,
        Page::Settings,
        Page::Export,
        Page::Import,
        Page::Files,
        Page::History,
        Page::Two,
    ] {
        rows.push(Row::new(page.title(), "Open", Op::Page(page)));
    }
    rows.push(Row::new("Close scene", "Ctrl+W", Op::Close));
    rows.push(Row::new("Save all scenes", "", Op::SaveAll));
    rows.push(Row::new("Cycle interface scale", "", Op::Scale));
    for (label, key) in [
        ("Script editor", F3),
        ("Visual effects preview", F6),
        ("UI preview", F7),
        ("Animation tracks", F8),
        ("Cinematic sequencer", F9),
    ] {
        rows.push(Row::new(label, format!("{key:?}"), Op::Key(key, false)));
    }
    for (action, key, ctrl, label) in amper_client::editor::shortcuts::commands() {
        if matches!(action, Action::Modify | Action::Extend | Action::Toggle) {
            continue;
        }
        let name = format!("{key:?}");
        rows.push(Row::new(
            label,
            format!(
                "{}{}",
                if ctrl { "Ctrl+" } else { "" },
                name.strip_prefix("Key").unwrap_or(&name)
            ),
            Op::Key(key, ctrl),
        ));
    }
    rows
}
