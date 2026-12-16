use super::*;
pub(super) fn rows(d: &Desktop) -> Vec<Row> {
    let (at, entries) = d.editor.history.timeline();
    let mut rows: Vec<_> = std::iter::once("Initial scene".into())
        .chain(entries)
        .enumerate()
        .map(|(i, name)| {
            Row::new(
                name,
                if i == at {
                    "Current"
                } else if i < at {
                    "Undo to here"
                } else {
                    "Redo to here"
                },
                Op::Seek(i),
            )
        })
        .collect();
    rows.reverse();
    rows
}
pub(super) fn seek(d: &mut Desktop, target: usize) -> Result<(), Error> {
    let at = d.editor.history.timeline().0;
    for _ in target..at {
        d.editor.step_history(d.scene.as_mut(), false)?;
    }
    for _ in at..target {
        d.editor.step_history(d.scene.as_mut(), true)?;
    }
    Ok(())
}
