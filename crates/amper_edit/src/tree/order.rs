//! Sibling positions belong to the scene, independent of path spelling.
use super::*;

fn parent(id: &str) -> Option<&str> {
    id.rsplit_once('/').map(|(p, _)| p)
}

fn positions(scene: &dyn SceneAdapter) -> BTreeMap<String, i64> {
    positions_for(scene, &scene.ids())
}
/// Collects nonzero ranks for the given nodes and their implicit ancestors.
pub fn positions_for(scene: &dyn SceneAdapter, ids: &[String]) -> BTreeMap<String, i64> {
    let mut positions = BTreeMap::new();
    for id in ids {
        let mut path = id.as_str();
        for rank in scene.sibling_order(id) {
            if rank != 0 {
                positions.entry(path.to_owned()).or_insert(rank);
            }
            let Some(p) = parent(path) else { break };
            path = p;
        }
    }
    positions
}

/// Orders paths at their first differing segment by sibling rank then name, with parents first.
pub fn compare(a: &str, b: &str, ranks: &BTreeMap<String, i64>) -> std::cmp::Ordering {
    let mut start = 0;
    for (x, y) in a.split('/').zip(b.split('/')) {
        if x != y {
            let rank = |id: &str| ranks.get(id).copied().unwrap_or_default();
            return rank(&a[..start + x.len()])
                .cmp(&rank(&b[..start + y.len()]))
                .then_with(|| x.cmp(y));
        }
        start += x.len() + 1;
    }
    a.len().cmp(&b.len())
}

/// Lists occupied rows sharing the given parent in display order, including the named row if
/// present.
pub fn siblings(scene: &dyn SceneAdapter, id: &str) -> Vec<String> {
    let ranks = positions(scene);
    let mut rows: Vec<_> = occupied(&scene.ids())
        .into_iter()
        .filter(|path| parent(path) == parent(id))
        .collect();
    rows.sort_by(|a, b| compare(a, b, &ranks));
    rows
}

/// Place the selection before or after an existing row. Stage path changes and
/// ordering together so a cross-parent drop is still one undo group.
pub fn insert(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    selection: &[String],
    target: &str,
    after: bool,
) -> io::Result<Vec<(String, String)>> {
    if selection.iter().any(|id| within(target, id)) {
        return Err(Error::other("Cannot insert into selection"));
    }
    let moves = reparent(&scene.ids(), selection, parent(target))?;
    let mut rows = siblings(scene, target);
    let ranks = positions(scene);
    let previous = rows.clone();
    let mut roots: Vec<_> = selection
        .iter()
        .filter(|id| {
            !selection
                .iter()
                .any(|other| other != *id && within(id, other))
        })
        .collect();
    roots.sort_by(|a, b| compare(a, b, &ranks));
    rows.retain(|row| !roots.contains(&row));
    let at = rows
        .iter()
        .position(|row| row == target)
        .ok_or_else(crate::missing)?
        + usize::from(after);
    rows.splice(
        at..at,
        roots.into_iter().map(|id| {
            moves
                .iter()
                .find(|(from, _)| from == id)
                .map_or(id, |(_, to)| to)
                .clone()
        }),
    );
    if rows == previous && moves.is_empty() {
        return Ok(moves);
    }
    let order = row_ranks(rows);
    apply_ordered(scene, history, moves.clone(), &order)?;
    Ok(moves)
}

pub(super) fn assign(id: &str, entity: &mut crate::Entity, order: &BTreeMap<String, i64>) {
    for (depth, path) in std::iter::successors(Some(id), |p| parent(p)).enumerate() {
        if let Some(rank) = order.get(path) {
            if entity.sibling_order.len() <= depth {
                entity.sibling_order.resize(depth + 1, 0);
            }
            entity.sibling_order[depth] = *rank;
        }
    }
}

#[test]
fn order_survives_reload_and_cross_parent_undo() -> io::Result<()> {
    use crate::{Entity, JsonScene};
    let mut scene = JsonScene::new(
        Default::default(),
        ["a/x", "b/y", "c"]
            .map(|id| (id.into(), Entity::default()))
            .into(),
    );
    let mut history = History::default();
    insert(&mut scene, &mut history, &["b".into()], "a", false)?;
    assert_eq!(siblings(&scene, "a"), ["b", "a", "c"]);
    let loaded = JsonScene::parse(Default::default(), &scene.encode()?)?;
    assert_eq!(siblings(&loaded, "a"), ["b", "a", "c"]);
    let before = scene.entities.clone();
    insert(&mut scene, &mut history, &["c".into()], "a/x", true)?;
    assert_eq!(siblings(&scene, "a/x"), ["a/x", "a/c"]);
    history.undo(&mut scene)?;
    assert_eq!(before, scene.entities);
    history.undo(&mut scene)?;
    assert_eq!(siblings(&scene, "a"), ["a", "b", "c"]);
    Ok(())
}

/// Plan one keyboard step. Walk from the leading edge so gaps between
/// selected siblings survive and an edge blocks the entire gesture.
pub fn step_plan(
    scene: &dyn SceneAdapter,
    selection: &[String],
    down: bool,
) -> Option<BTreeMap<String, i64>> {
    let chosen: BTreeSet<_> = selection.iter().collect();
    let first = selection.first()?;
    let mut rows = siblings(scene, first);
    if rows.iter().filter(|id| chosen.contains(id)).count() != chosen.len() {
        return None;
    }
    if down {
        rows.reverse();
    }
    if chosen.contains(rows.first()?) {
        return None;
    }
    for i in 1..rows.len() {
        if chosen.contains(&rows[i]) {
            rows.swap(i - 1, i);
        }
    }
    if down {
        rows.reverse();
    }
    Some(row_ranks(rows))
}

pub(super) fn row_ranks(rows: Vec<String>) -> BTreeMap<String, i64> {
    rows.into_iter()
        .enumerate()
        .map(|(i, path)| (path, i as i64 + 1))
        .collect()
}

/// Moves selected siblings one step up or down when possible as one history operation.
///
/// # Errors
/// Propagates failures applying the reordered scene.
pub fn step(
    scene: &mut dyn SceneAdapter,
    history: &mut History,
    selection: &[String],
    down: bool,
) -> io::Result<()> {
    if let Some(order) = step_plan(scene, selection, down) {
        apply_ordered(scene, history, Vec::new(), &order)?;
    }
    Ok(())
}

#[test]
fn separated_siblings_move_one_place_and_keep_gaps() -> io::Result<()> {
    let mut scene = crate::JsonScene::new(
        Default::default(),
        ["a", "b", "c", "d", "e"]
            .map(|id| (id.into(), crate::Entity::default()))
            .into(),
    );
    let mut history = History::default();
    let ids = ["b".into(), "d".into()];
    step(&mut scene, &mut history, &ids, false)?;
    assert_eq!(siblings(&scene, "a"), ["b", "a", "d", "c", "e"]);
    assert!(step_plan(&scene, &ids, false).is_none());
    step(&mut scene, &mut history, &ids, true)?;
    assert_eq!(siblings(&scene, "a"), ["a", "b", "c", "d", "e"]);
    history.undo(&mut scene)?;
    assert_eq!(siblings(&scene, "a"), ["b", "a", "d", "c", "e"]);
    history.redo(&mut scene)?;
    assert_eq!(siblings(&scene, "a"), ["a", "b", "c", "d", "e"]);
    Ok(())
}

/// Stage sibling ranks with the new entities, before the single history batch.
pub fn stage_after(
    scene: &dyn SceneAdapter,
    items: &mut BTreeMap<String, Option<crate::Entity>>,
    placements: &[(String, String)],
) -> io::Result<()> {
    let mut groups = BTreeMap::new();
    for (anchor, _) in placements {
        let rows = groups
            .entry(parent(anchor))
            .or_insert_with(|| siblings(scene, anchor));
        if !rows.contains(anchor) {
            return Err(crate::missing());
        }
    }
    for (anchor, new) in placements.iter().rev() {
        let rows = groups.get_mut(&parent(anchor)).unwrap();
        let index = rows
            .iter()
            .position(|row| row == anchor)
            .ok_or_else(crate::missing)?;
        rows.insert(index + 1, new.clone());
    }
    let order: BTreeMap<_, _> = groups.into_values().flat_map(row_ranks).collect();
    let prior = positions(scene);
    for (id, e) in items.iter_mut() {
        if let Some(e) = e {
            assign(id, e, &prior);
            assign(id, e, &order);
        }
    }
    for id in scene.ids() {
        if !std::iter::successors(Some(id.as_str()), |p| parent(p)).any(|p| order.contains_key(p)) {
            continue;
        }
        let mut entity = scene.read(&id).ok_or_else(crate::missing)?;
        let before = entity.sibling_order.clone();
        assign(&id, &mut entity, &order);
        if before != entity.sibling_order {
            items.insert(id, Some(entity));
        }
    }
    Ok(())
}

#[test]
fn incoming_children_keep_implicit_ancestor_ranks() -> io::Result<()> {
    let mut s = crate::JsonScene::new(
        Default::default(),
        ["a/x", "b/y", "c"]
            .map(|id| (id.into(), crate::Entity::default()))
            .into(),
    );
    let mut h = History::default();
    step(&mut s, &mut h, &["b".into()], false)?;
    move_selection(&mut s, &mut h, &["c".into()], Some("a"))?;
    move_selection(&mut s, &mut h, &["a/x".into()], Some("b"))?;
    let loaded = crate::JsonScene::parse(Default::default(), &s.encode()?)?;
    assert_eq!(siblings(&loaded, "a"), ["b", "a"]);
    Ok(())
}

#[test]
fn center_drop_appends_in_scene_order() -> io::Result<()> {
    let mut s = crate::JsonScene::new(
        Default::default(),
        ["p/a", "p/b", "x", "z"]
            .map(|id| (id.into(), crate::Entity::default()))
            .into(),
    );
    let mut h = History::default();
    step(&mut s, &mut h, &["p/b".into()], false)?;
    step(&mut s, &mut h, &["z".into()], false)?;
    move_selection(&mut s, &mut h, &["x".into(), "z".into()], Some("p"))?;
    assert_eq!(siblings(&s, "p/x"), ["p/b", "p/a", "p/z", "p/x"]);
    h.undo(&mut s)?;
    assert_eq!(siblings(&s, "p/a"), ["p/b", "p/a"]);
    Ok(())
}

/// Stages new rows after the destination's last sibling in the pending edit batch.
///
/// # Errors
/// Fails for an empty selection or if the order cannot be staged.
pub fn stage_append(
    scene: &dyn SceneAdapter,
    items: &mut BTreeMap<String, Option<crate::Entity>>,
    selected: &[String],
) -> io::Result<()> {
    let first = selected.first().ok_or_else(crate::missing)?;
    if let Some(last) = siblings(scene, first).last() {
        let placements = selected
            .iter()
            .map(|dest| (last.clone(), dest.clone()))
            .collect::<Vec<_>>();
        return stage_after(scene, items, &placements);
    }
    let mut order = positions(scene);
    if selected.len() > 1 {
        order.extend(row_ranks(selected.to_vec()));
    }
    for (id, e) in items {
        if let Some(e) = e {
            assign(id, e, &order);
        }
    }
    Ok(())
}
