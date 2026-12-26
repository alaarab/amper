//! A list of the rules that has a row for each object with a component.
use crate::Error;
use amper_edit::{Component, Field, Value as Edit};
use koob::{Script, Value};
use std::collections::BTreeMap;

/// One field of all rows.
#[derive(Clone, PartialEq)]
enum Data {
    Number(Vec<f64>),
    Int(Vec<i64>),
    Bool(Vec<bool>),
    Text(Vec<String>),
    Vec3(Vec<[f32; 3]>),
}
/// Does the same with whichever kind of numbers there are.
macro_rules! each {
    ($data:expr, $v:ident => $what:expr) => {
        match $data {
            Data::Number($v) => $what,
            Data::Int($v) => $what,
            Data::Bool($v) => $what,
            Data::Text($v) => $what,
            Data::Vec3($v) => $what,
        }
    };
}
impl Data {
    /// `None` for a type that the scene's components don't have.
    fn new(kind: &str) -> Option<Self> {
        Some(match kind {
            "number" => Self::Number(vec![]),
            "int" => Self::Int(vec![]),
            "boolean" => Self::Bool(vec![]),
            "string" => Self::Text(vec![]),
            "Vec3" => Self::Vec3(vec![]),
            _ => return None,
        })
    }
    fn read(&mut self, world: &Value, list: &str, field: &str) -> Result<(), String> {
        each!(self, v => *v = world.read(list, field)?);
        Ok(())
    }
    fn write(&self, world: &mut Value, list: &str, field: &str) -> Result<(), String> {
        each!(self, v => world.write(list, field, v.clone()))
    }
    fn len(&self) -> usize {
        each!(self, v => v.len())
    }
    /// Whether a component's field has this row's value. A field of another type never does.
    fn is(&self, row: usize, field: &Edit) -> bool {
        match (self, field) {
            (Self::Number(v), Edit::Number(x)) => v[row] == *x,
            (Self::Int(v), Edit::Int { value, .. }) => v[row] == *value,
            (Self::Bool(v), Edit::Bool(x)) => v[row] == *x,
            (Self::Text(v), Edit::Text(x)) => v[row] == *x,
            (Self::Vec3(v), Edit::Vec3(x)) => v[row] == *x,
            _ => false,
        }
    }
    /// Whether a component's field has this type.
    fn fits(&self, field: &Edit) -> bool {
        matches!(
            (self, field),
            (Self::Number(_), Edit::Number(_))
                | (Self::Int(_), Edit::Int { .. })
                | (Self::Bool(_), Edit::Bool(_))
                | (Self::Text(_), Edit::Text(_))
                | (Self::Vec3(_), Edit::Vec3(_))
        )
    }
    /// Takes a component's field. Returns whether the types fit.
    fn set(&mut self, row: usize, field: &Edit) -> bool {
        match (self, field) {
            (Self::Number(v), Edit::Number(x)) => v[row] = *x,
            (Self::Int(v), Edit::Int { value, .. }) => v[row] = *value,
            (Self::Bool(v), Edit::Bool(x)) => v[row] = *x,
            (Self::Text(v), Edit::Text(x)) => v[row].clone_from(x),
            (Self::Vec3(v), Edit::Vec3(x)) => v[row] = *x,
            _ => return false,
        }
        true
    }
    fn get(&self, row: usize) -> (&'static str, Edit) {
        match self {
            Self::Number(v) => ("f64", Edit::Number(v[row])),
            Self::Int(v) => (
                "i64",
                Edit::Int {
                    value: v[row],
                    step: 1,
                },
            ),
            Self::Bool(v) => ("bool", Edit::Bool(v[row])),
            Self::Text(v) => ("String", Edit::Text(v[row].clone())),
            Self::Vec3(v) => ("vec3", Edit::Vec3(v[row])),
        }
    }
}

#[derive(Clone)]
struct Column {
    field: String,
    /// What the rules have. This differs from what the scene has after rounding to 32 bits.
    rules: Data,
    scene: Data,
    /// Whether the row's component has this field.
    has: Vec<bool>,
}

#[derive(Clone)]
pub(crate) struct Table {
    /// The path of the list in the world.
    list: String,
    /// The component's name.
    pub row: String,
    /// The number of the object that each row belongs to.
    pub things: Vec<i64>,
    columns: Vec<Column>,
    /// Whether the rules' own list has to be read before anything else.
    stale: bool,
}

/// What a step changed in one component.
pub(crate) enum Edits {
    Gone,
    // A field exposed after the checkpoint belongs to the rules again.
    Unshare(String, std::mem::Discriminant<Edit>),
    /// Fields that have new values. The component is made if there is none.
    Set(Vec<(String, &'static str, Edit)>),
}
impl Edits {
    /// Makes these changes to the component `name`.
    pub fn apply(self, name: &str, components: &mut BTreeMap<String, Component>) {
        let fields = match self {
            Self::Set(fields) => fields,
            Self::Gone => {
                components.remove(name);
                return;
            }
            Self::Unshare(field, kind) => {
                if let Some(component) = components.get_mut(name)
                    && component
                        .get(&field)
                        .is_some_and(|f| std::mem::discriminant(&f.value) == kind)
                {
                    component.remove(&field);
                }
                return;
            }
        };
        let component = components.entry(name.into()).or_default();
        for (field, kind, value) in fields {
            if let Some(old) = component.get_mut(&field) {
                old.value = match (value, &old.value) {
                    (Edit::Int { value, .. }, Edit::Int { step, .. }) => {
                        Edit::Int { value, step: *step }
                    }
                    (value, _) => value,
                };
            } else {
                component.insert(field, new_field(kind, value));
            }
        }
    }
}
fn new_field(kind: &'static str, value: Edit) -> Field {
    Field {
        kind: kind.into(),
        value,
        doc: None,
        range: None,
    }
}

impl Table {
    /// The tables of the world, by the types of its fields.
    pub fn all(script: &Script) -> Result<Vec<Self>, String> {
        let mut tables = vec![];
        for (list, kind) in script.fields("World").unwrap_or_default() {
            let Some(row) = kind.strip_suffix("[]") else {
                continue;
            };
            let fields = script.fields(row).unwrap_or_default();
            if !fields.contains(&("thing".into(), "int".into())) || row == "Command" {
                continue;
            }
            if tables.iter().any(|t: &Self| t.row == row) {
                return Err(format!("the World has two lists of {row}"));
            }
            let columns = fields.into_iter().filter(|(field, _)| field != "thing");
            tables.push(Self {
                list,
                row: row.into(),
                things: vec![],
                columns: columns
                    .filter_map(|(field, kind)| {
                        let data = Data::new(&kind)?;
                        Some(Column {
                            field,
                            rules: data.clone(),
                            scene: data,
                            has: vec![],
                        })
                    })
                    .collect(),
                stale: true,
            });
        }
        Ok(tables)
    }

    fn same_rows(&self, found: &[(i64, &Component)]) -> bool {
        !self.stale
            && self.things.len() == found.len()
            && self.things.iter().zip(found).all(|(a, b)| *a == b.0)
    }

    /// Whether the scene still holds what the table does. Then shared checkpoints stay alone.
    pub fn matches(&self, found: &[(i64, &Component)]) -> bool {
        self.same_rows(found)
            && self.columns.iter().all(|c| {
                found.iter().enumerate().all(|(row, (_, component))| {
                    match component.get(&c.field) {
                        Some(f) => c.has[row] && c.scene.is(row, &f.value),
                        None => !c.has[row],
                    }
                })
            })
    }

    /// Takes in which objects have the component now, and what is in it. They come in the order
    /// of their names.
    pub fn pull(
        &mut self,
        world: &mut Value,
        found: &[(i64, &Component)],
        script: &Script,
    ) -> Result<(), Error> {
        let same = self.same_rows(found);
        if !same {
            self.rows(world, found, script)?;
        }
        for c in &mut self.columns {
            let mut dirty = false;
            for (row, (_, component)) in found.iter().enumerate() {
                let field = component.get(&c.field).map(|f| &f.value);
                match field {
                    Some(value) if same && c.has[row] && c.scene.is(row, value) => {}
                    Some(value) => {
                        c.has[row] = c.scene.set(row, value);
                        if c.has[row] {
                            // A private column can have changed since we last published it.
                            // Keep the other rows when the inspector exposes one of them.
                            if same && !dirty {
                                c.rules.read(world, &self.list, &c.field)?;
                            }
                            c.rules.set(row, value);
                            dirty = true;
                        }
                    }
                    None => c.has[row] = false,
                }
            }
            if dirty {
                c.rules.write(world, &self.list, &c.field)?;
                c.rules.read(world, &self.list, &c.field)?;
            }
        }
        Ok(())
    }
    /// Gives the list a row for each object, and keeps the rows that there were.
    fn rows(
        &mut self,
        world: &mut Value,
        found: &[(i64, &Component)],
        script: &Script,
    ) -> Result<(), Error> {
        let things: Vec<i64> = found.iter().map(|f| f.0).collect();
        let old: Vec<i64> = world.read(&self.list, "thing")?;
        let old: BTreeMap<i64, usize> = old.into_iter().zip(0..).collect();
        let from: Vec<_> = things.iter().map(|thing| old.get(thing).copied()).collect();
        world.arrange(&self.list, &from)?;
        let make = format!("new{}", self.row);
        if from.contains(&None) && script.signature(&make) == Some((vec![], self.row.clone())) {
            let fresh = script.call(&make, [])?;
            for (row, _) in from.iter().enumerate().filter(|(_, f)| f.is_none()) {
                world.set(&format!("{}.{row}", self.list), fresh.clone())?;
            }
        }
        world.write(&self.list, "thing", things.clone())?;
        self.things = things;
        self.stale = false;
        self.read(world).map_err(Error::from)
    }
    fn read(&mut self, world: &Value) -> Result<(), String> {
        for c in &mut self.columns {
            c.rules.read(world, &self.list, &c.field)?;
            c.scene = c.rules.clone();
            c.has = vec![false; c.rules.len()];
        }
        Ok(())
    }
    /// Carries over each row from before a reload once more, so that new fields start as what a
    /// new row has.
    pub fn adopt(&self, old: &Value, world: &mut Value, script: &Script) -> Result<(), String> {
        let make = format!("new{}", self.row);
        if script.signature(&make) != Some((vec![], self.row.clone())) {
            return Ok(());
        }
        let fresh = script.call(&make, [])?;
        for row in 0..world.len_at(&self.list)? {
            let path = format!("{}.{row}", self.list);
            // This fails if the old code had something else under this name.
            let Ok(before) = old.get(&path) else { break };
            if let Ok(row) = script.adopt_into(&before, Some(fresh.clone())) {
                world.set(&path, row)?;
            }
        }
        Ok(())
    }
    /// A moment can be saved before the next pull. Match shared fields by name,
    /// even when the new program puts them in a different order.
    pub fn remember(&mut self, world: &Value, old: &Self) -> Result<(), String> {
        self.things = world.read(&self.list, "thing")?;
        if old.stale || self.things != old.things {
            self.things.clear();
            return Ok(());
        }
        self.read(world)?;
        for c in &mut self.columns {
            if let Some(before) = old.columns.iter().find(|b| {
                b.field == c.field
                    && std::mem::discriminant(&b.scene) == std::mem::discriminant(&c.scene)
            }) {
                c.has.clone_from(&before.has);
                c.scene.clone_from(&before.scene);
            }
        }
        self.stale = false;
        Ok(())
    }

    /// Forgets the rows of objects that are gone. A new object may already have the same number,
    /// so the cached order goes too, even when every number stayed in the same place.
    pub fn retire(&mut self, world: &mut Value, gone: &[i64]) -> Result<(), Error> {
        self.drop_rows(world, gone)?;
        self.stale = true;
        Ok(())
    }

    /// Takes out the rows of objects that are gone.
    pub fn drop_rows(&self, world: &mut Value, gone: &[i64]) -> Result<(), Error> {
        let things: Vec<i64> = world.read(&self.list, "thing")?;
        let keep = |&row: &usize| gone.binary_search(&things[row]).is_err();
        let rows: Vec<_> = (0..things.len()).filter(keep).map(Some).collect();
        if rows.len() < things.len() {
            world.arrange(&self.list, &rows)?;
        }
        Ok(())
    }

    /// A new table has not yet seen the scene.
    pub fn stale(&self) -> bool {
        self.stale
    }

    /// Which row each object has.
    pub fn places(&self) -> BTreeMap<i64, usize> {
        self.things.iter().copied().zip(0..).collect()
    }

    /// Whether an object's components already are as [`Table::restore`] would make them.
    pub fn holds(&self, row: Option<usize>, components: &BTreeMap<String, Component>) -> bool {
        if self.stale {
            return true;
        }
        let (row, component) = match (row, components.get(&self.row)) {
            (None, component) => return component.is_none(),
            (Some(_), None) => return false,
            (Some(row), Some(component)) => (row, component),
        };
        self.columns.iter().all(|c| match component.get(&c.field) {
            Some(f) if c.has[row] => c.scene.is(row, &f.value),
            Some(f) => !c.scene.fits(&f.value),
            None => !c.has[row],
        })
    }

    /// Restore membership and the original, unrounded inspector values of one object.
    pub fn restore(&self, row: Option<usize>, components: &mut BTreeMap<String, Component>) {
        if self.stale {
            return;
        }
        let Some(row) = row else {
            components.remove(&self.row);
            return;
        };
        let mut fields = vec![];
        for c in &self.columns {
            let (kind, value) = c.scene.get(row);
            if c.has[row] {
                fields.push((c.field.clone(), kind, value));
            } else {
                Edits::Unshare(c.field.clone(), std::mem::discriminant(&value))
                    .apply(&self.row, components);
            }
        }
        Edits::Set(fields).apply(&self.row, components);
    }

    /// What the rules changed since this was last the same as the scene, and the table as it
    /// will be when the scene has that too. `None` if nothing changed.
    pub fn publish(
        &self,
        world: &Value,
        edits: &mut Vec<(i64, String, Edits)>,
    ) -> Result<Option<Self>, Error> {
        let things: Vec<i64> = world.read(&self.list, "thing")?;
        if things == self.things {
            let mut next = None;
            for (k, c) in self.columns.iter().enumerate() {
                if !c.has.contains(&true) {
                    continue;
                }
                let mut now = c.rules.clone();
                now.read(world, &self.list, &c.field)?;
                if now == c.rules {
                    continue;
                }
                let next = next.get_or_insert_with(|| self.clone());
                for (row, thing) in things.iter().enumerate().filter(|(row, _)| c.has[*row]) {
                    let (kind, value) = now.get(row);
                    if !c.rules.is(row, &value) {
                        next.columns[k].scene.set(row, &value);
                        let field = (c.field.clone(), kind, value);
                        edits.push((*thing, self.row.clone(), Edits::Set(vec![field])));
                    }
                }
                next.columns[k].rules = now;
            }
            return Ok(next);
        }
        let mut next = self.clone();
        next.things.clone_from(&things);
        next.read(world)?;
        let old: BTreeMap<i64, usize> = self.things.iter().copied().zip(0..).collect();
        for (row, thing) in things.iter().enumerate() {
            let before = old.get(thing);
            let mut fields = vec![];
            for (c, n) in self.columns.iter().zip(&mut next.columns) {
                if let Some(&b) = before.filter(|b| c.has[**b]) {
                    let (kind, value) = n.rules.get(row);
                    n.has[row] = true;
                    if c.rules.is(b, &value) {
                        n.scene.set(row, &c.scene.get(b).1);
                    } else {
                        fields.push((c.field.clone(), kind, value));
                    }
                }
            }
            if before.is_none() || !fields.is_empty() {
                edits.push((*thing, self.row.clone(), Edits::Set(fields)));
            }
        }
        self.removals(things, edits);
        Ok(Some(next))
    }

    fn removals(&self, mut left: Vec<i64>, edits: &mut Vec<(i64, String, Edits)>) {
        left.sort_unstable();
        for thing in &self.things {
            if left.binary_search(thing).is_err() {
                edits.push((*thing, self.row.clone(), Edits::Gone));
            }
        }
    }

    /// A component for an object that gets a row here, with some of the row's fields in it.
    pub fn component(&self, script: &Script, fields: &[&str]) -> Result<Component, Error> {
        let make = format!("new{}", self.row);
        let row = if script.signature(&make).is_some() {
            script.call(&make, [])?
        } else {
            script.make(&self.row)?
        };
        let mut component = Component::new();
        for &field in fields {
            let column = self.columns.iter().find(|c| c.field == field);
            let missing = || Error(format!("{} has no `{field}` for the scene", self.row));
            let mut data = column.ok_or_else(missing)?.rules.clone();
            match (&mut data, row.get(field)?) {
                (Data::Number(v), Value::Float(x)) => *v = vec![x],
                (Data::Int(v), Value::Int(x)) => *v = vec![x],
                (Data::Bool(v), Value::Bool(x)) => *v = vec![x],
                (Data::Text(v), Value::Text(x)) => *v = vec![x],
                (Data::Vec3(v), x) => {
                    let part = |name| x.get(name).map(|x| x.float() as f32);
                    *v = vec![[part("x")?, part("y")?, part("z")?]];
                }
                _ => return Err(missing()),
            }
            let (kind, value) = data.get(0);
            component.insert(field.into(), new_field(kind, value));
        }
        Ok(component)
    }
}
