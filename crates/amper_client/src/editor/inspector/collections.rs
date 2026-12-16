use super::*;
pub(super) const PAGE: usize = 12;
#[derive(Default)]
pub(super) struct PageAnchor {
    owner: String,
    first: String,
    offset: usize,
    len: usize,
}
impl PageAnchor {
    // Only a jump or a document change needs a positional seek. Painting uses a key range.
    pub(super) fn locate(
        &mut self,
        items: &std::collections::BTreeMap<String, Atom>,
        page: usize,
        owner: &str,
    ) -> String {
        let offset = start(page, items.len());
        if offset == 0 {
            return String::new();
        }
        if self.owner != owner
            || self.len != items.len()
            || self.offset != offset
            || !items.contains_key(&self.first)
        {
            let key = if self.owner == owner
                && self.len == items.len()
                && items.contains_key(&self.first)
                && offset.abs_diff(self.offset) == PAGE
            {
                if offset > self.offset {
                    items.range(self.first.clone()..).nth(PAGE)
                } else {
                    items.range(..self.first.clone()).rev().nth(PAGE - 1)
                }
            } else {
                None
            };
            self.first = key
                .map(|(k, _)| k)
                .or_else(|| items.keys().nth(offset))
                .cloned()
                .unwrap_or_default();
            self.offset = offset;
            self.len = items.len();
            self.owner = owner.into();
        }
        self.first.clone()
    }
}
pub(super) fn start(page: usize, len: usize) -> usize {
    page.min(len.saturating_sub(1) / PAGE) * PAGE
}
pub(super) fn size(v: &Value) -> Option<usize> {
    match v {
        Value::Dictionary { items, .. } => Some(items.len()),
        Value::Array { items, .. } => Some(items.len()),
        _ => None,
    }
}
pub(super) fn display(v: &Atom) -> String {
    match v {
        Atom::Number(n) => precise(*n),
        Atom::Int(n) => n.to_string(),
        Atom::Text(t) => t.clone(),
        Atom::Bool(v) => v.to_string(),
    }
}
fn parse(v: &mut Atom, text: &str) -> io::Result<()> {
    match v {
        Atom::Number(n) => *n = text.parse().map_err(io::Error::other)?,
        Atom::Int(n) => *n = text.parse().map_err(io::Error::other)?,
        Atom::Text(t) => *t = text.into(),
        Atom::Bool(b) => *b = text.parse().map_err(io::Error::other)?,
    }
    Ok(())
}
pub(super) fn edit(e: &mut Entity, row: &Row, text: &str) -> io::Result<()> {
    if let Row::Key(c, k, old, rename) = row {
        let Value::Dictionary { element, items } = &mut field_mut(e, c, k)?.value else {
            return Err(stale());
        };
        if *rename {
            if text.trim().is_empty() {
                return Err(io::Error::other("Enter a nonempty key"));
            }
            if old.as_deref() == Some(text) {
                return Ok(());
            }
            if items.contains_key(text) {
                return Err(io::Error::other("Duplicate dictionary key"));
            }
            let value = if let Some(key) = old {
                items.remove(key).ok_or_else(stale)?
            } else {
                element.clone()
            };
            items.insert(text.into(), value);
            return Ok(());
        }
        return parse(
            items
                .get_mut(old.as_ref().ok_or_else(stale)?)
                .ok_or_else(stale)?,
            text,
        );
    }
    let Row::Element(c, k, i) = row else {
        return Err(stale());
    };
    let Value::Array { items, .. } = &mut field_mut(e, c, k)?.value else {
        return Err(stale());
    };
    parse(items.get_mut(*i).ok_or_else(stale)?, text)
}
impl Editor {
    fn open_member(&mut self, s: &mut dyn SceneAdapter, row: Row) -> io::Result<()> {
        self.click(s, row)?;
        let entry = self.entry.as_mut().ok_or_else(stale)?;
        let e = entry.original.get(&entry.id).ok_or_else(stale)?;
        let atom = match &entry.row {
            Row::Element(c, k, i) => {
                let Value::Array { items, .. } = &e.components[c][k].value else {
                    return Err(stale());
                };
                items.get(*i)
            }
            Row::Key(c, k, Some(key), rename) => {
                if *rename {
                    entry.text.clone_from(key);
                    return Ok(());
                }
                let Value::Dictionary { items, .. } = &e.components[c][k].value else {
                    return Err(stale());
                };
                items.get(key)
            }
            _ => None,
        }
        .ok_or_else(stale)?;
        match atom {
            Atom::Bool(b) => {
                entry.text = (!b).to_string();
                let edit = self.entry.take().ok_or_else(stale)?;
                edit.commit(s, self)?;
            }
            Atom::Text(text) => entry.text.clone_from(text),
            _ => {}
        }
        Ok(())
    }
    pub(in crate::editor) fn collection_press(
        &mut self,
        s: &mut dyn SceneAdapter,
        row: &Row,
        x: f32,
    ) -> io::Result<bool> {
        if let Row::Key(c, k, key, _) = row {
            if x >= 295. {
                let mut doc = self.snapshots(s)?;
                for e in doc.values_mut() {
                    let Value::Dictionary { items, .. } = &mut field_mut(e, c, k)?.value else {
                        return Err(stale());
                    };
                    items
                        .remove(key.as_ref().ok_or_else(stale)?)
                        .ok_or_else(stale)?;
                }
                self.apply_selection(s, doc)?;
            } else {
                self.open_member(s, Row::Key(c.clone(), k.clone(), key.clone(), x < SPLIT))?;
            }
            return Ok(true);
        }
        let (c, k, index) = match row {
            Row::Element(c, k, i) => (c, k, Some(*i)),
            Row::Field(c, k) => (c, k, None),
            _ => return Ok(false),
        };
        let Some(id) = &self.selected else {
            return Ok(false);
        };
        let Some(e) = s.read(id) else {
            return Ok(false);
        };
        if index.is_none()
            && let Some(len) = size(&e.components[c][k].value)
        {
            if !self.others.is_empty() {
                return Err(io::Error::other("Select one object to edit a collection"));
            }
            let key = (c.clone(), k.clone());
            if x < 195. {
                if !self.inspector.collapsed.remove(&key) {
                    self.inspector.collapsed.insert(key);
                }
                return Ok(true);
            }
            self.inspector.collapsed.remove(&key);
            let page = self.inspector.pages.entry(key).or_default();
            let last = len.saturating_sub(1) / PAGE;
            *page = (*page).min(last);
            if x < 290. {
                if x < 221. {
                    *page = page.saturating_sub(1);
                } else if x >= 258. {
                    *page = (*page + 1).min(last);
                }
                return Ok(true);
            }
            if matches!(e.components[c][k].value, Value::Array { .. }) {
                *page = len / PAGE;
            }
        }
        if matches!(e.components[c][k].value, Value::Dictionary { .. }) {
            if !self.others.is_empty() {
                return Err(io::Error::other("Select one object to edit a dictionary"));
            }
            self.click(s, Row::Key(c.clone(), k.clone(), None, true))?;
            return Ok(true);
        }
        if !matches!(e.components[c][k].value, Value::Array { .. }) {
            return Ok(false);
        }
        if !self.others.is_empty() {
            return Err(io::Error::other("Select one object to edit a collection"));
        }
        let mut doc = self.snapshots(s)?;
        let Value::Array { element, items } =
            &mut field_mut(doc.get_mut(id).ok_or_else(stale)?, c, k)?.value
        else {
            return Err(stale());
        };
        match index {
            None => items.push(element.clone()),
            Some(i) if i >= items.len() => return Err(stale()),
            Some(i) if (298. ..324.).contains(&x) => {
                items.remove(i);
            }
            Some(i) if (268. ..294.).contains(&x) => items.insert(i, element.clone()),
            Some(_) if x >= 268. => return Ok(true),
            Some(_) if x < SPLIT => {
                self.inspector.reorder_original = Some(doc);
                self.inspector.reorder = Some(row.clone());
                return Ok(true);
            }
            Some(_) => {
                self.open_member(s, row.clone())?;
                return Ok(true);
            }
        }
        self.apply_selection(s, doc)?;
        self.bump_array_generation(c, k);
        Ok(true)
    }
    fn bump_array_generation(&mut self, c: &str, k: &str) {
        if let Some(id) = &self.selected {
            self.inspector.slot_edits.clear();
            let key = (id.clone(), c.to_owned(), k.to_owned());
            *self.inspector.array_generation.entry(key).or_default() += 1;
        }
    }
    pub(in crate::editor) fn reorder_array(
        &mut self,
        s: &mut dyn SceneAdapter,
        from: &Row,
        to: &Row,
    ) -> io::Result<()> {
        if let (Row::Element(c, k, i), Row::Element(d, l, j)) = (from, to)
            && c == d
            && k == l
            && i != j
        {
            let mut doc = self.snapshots(s)?;
            if self.inspector.reorder_original.take().as_ref() != Some(&doc) {
                return Err(stale());
            }
            for e in doc.values_mut() {
                let Value::Array { items, .. } = &mut field_mut(e, c, k)?.value else {
                    return Err(stale());
                };
                if *i >= items.len() || *j >= items.len() {
                    return Err(stale());
                }
                let v = items.remove(*i);
                items.insert(*j, v);
            }
            self.apply_selection(s, doc)?;
            self.bump_array_generation(c, k);
        }
        Ok(())
    }
}

#[test]
fn array_operations_are_typed_and_individually_undoable() {
    #[derive(Edit)]
    struct Settings {
        levels: Vec<i64>,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.insert(
        "Settings".into(),
        Settings {
            levels: vec![1, 2, 3],
        }
        .fields(),
    );
    editor.insert(&mut scene, e).unwrap();
    let before = scene.entities.clone();
    editor.register_component("Settings", Settings { levels: vec![7] }.fields());
    let header = Row::Field("Settings".into(), "levels".into());
    editor.press_row(&mut scene, header, 101., 0.).unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![7_i64].reflect()
    );
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, before);
    let row = |i| Row::Element("Settings".into(), "levels".into(), i);
    editor.collection_press(&mut scene, &row(0), 20.).unwrap();
    scene
        .entities
        .get_mut("item-0001")
        .unwrap()
        .components
        .get_mut("Settings")
        .unwrap()
        .get_mut("levels")
        .unwrap()
        .value = vec![9_i64, 8, 7].reflect();
    assert!(editor.reorder_array(&mut scene, &row(0), &row(2)).is_err());
    scene.entities.clone_from(&before);
    editor.collection_press(&mut scene, &row(0), 20.).unwrap();
    editor.reorder_array(&mut scene, &row(0), &row(2)).unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![2_i64, 3, 1].reflect()
    );
    editor.collection_press(&mut scene, &row(1), 275.).unwrap();
    editor.collection_press(&mut scene, &row(0), 310.).unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![0_i64, 3, 1].reflect()
    );
    editor.collection_press(&mut scene, &row(1), 150.).unwrap();
    let mut edit = editor.entry.take().unwrap();
    edit.text = "invalid".into();
    assert!(edit.commit(&mut scene, &mut editor).is_err());
    for _ in 0..3 {
        editor.history.undo(&mut scene).unwrap();
    }
    assert_eq!(scene.entities, before);
}

#[test]
fn dictionary_rejects_duplicate_keys_and_restores_removed_values() {
    #[derive(Edit)]
    struct Settings {
        names: std::collections::BTreeMap<String, String>,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.insert(
        "Settings".into(),
        Settings {
            names: [("zone".into(), "West".into())].into(),
        }
        .fields(),
    );
    editor.insert(&mut scene, e).unwrap();
    let before = scene.entities.clone();
    let field = Row::Field("Settings".into(), "names".into());
    editor.collection_press(&mut scene, &field, 306.).unwrap();
    let mut entry = editor.entry.take().unwrap();
    entry.text = "zone".into();
    assert!(
        entry
            .commit(&mut scene, &mut editor)
            .unwrap_err()
            .to_string()
            .contains("Duplicate")
    );
    assert_eq!(scene.entities, before);
    entry.text = "label".into();
    entry.commit(&mut scene, &mut editor).unwrap();
    let added = scene.entities.clone();
    let key = Row::Key(
        "Settings".into(),
        "names".into(),
        Some("zone".into()),
        false,
    );
    editor.collection_press(&mut scene, &key, 310.).unwrap();
    assert_ne!(scene.entities, added);
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, added);
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, before);
}

#[test]
fn only_one_page_of_array_rows_is_constructed() {
    #[derive(Edit)]
    struct Config {
        items: Vec<i64>,
    }
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut editor = Editor::default();
    let mut e = Entity::default();
    e.components.insert(
        "Config".into(),
        Config {
            items: (0..5000).collect(),
        }
        .fields(),
    );
    editor.insert(&mut scene, e).unwrap();
    let header = Row::Field("Config".into(), "items".into());
    for (x, count, first) in [(270., PAGE, PAGE), (205., PAGE, 0), (30., 0, 0)] {
        editor.press_row(&mut scene, header.clone(), x, 0.).unwrap();
        let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 25).rows;
        let indices: Vec<_> = rows
            .into_iter()
            .filter_map(|(r, _, _)| {
                if let Row::Element(_, _, i) = r {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(indices, (first..first + count).collect::<Vec<_>>());
    }
}

#[test]
fn dictionary_seeks_by_key_after_changing_pages() {
    let items = (0..10000)
        .map(|n| (format!("{n:05}"), Atom::Int(n)))
        .collect();
    let mut anchor = PageAnchor::default();
    for page in [830, 831, 832, 831, 831] {
        assert_eq!(
            anchor.locate(&items, page, "entity"),
            format!("{:05}", page * PAGE)
        );
    }
}

#[test]
fn undo_across_pages_reseeks_the_dictionary() {
    #[derive(Edit)]
    struct Config {
        keys: std::collections::BTreeMap<String, i64>,
    }
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut editor = Editor::default();
    let mut e = Entity::default();
    e.components.insert(
        "Config".into(),
        Config {
            keys: (0..24).map(|i| (format!("{i:02}"), i)).collect(),
        }
        .fields(),
    );
    editor.insert(&mut scene, e).unwrap();
    let key = Row::Key("Config".into(), "keys".into(), Some("00".into()), false);
    editor.collection_press(&mut scene, &key, 18.).unwrap();
    let mut edit = editor.entry.take().unwrap();
    edit.text = "zz".into();
    edit.commit(&mut scene, &mut editor).unwrap();
    let first = |editor: &mut Editor, scene: &JsonScene| {
        editor
            .layout(scene, Mat4::IDENTITY, Vec2::ONE, 25)
            .rows
            .into_iter()
            .find_map(|(r, _, _)| {
                if let Row::Key(_, _, k, _) = r {
                    k
                } else {
                    None
                }
            })
            .unwrap()
    };
    assert_eq!(first(&mut editor, &scene), "13");
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(first(&mut editor, &scene), "12");
}
