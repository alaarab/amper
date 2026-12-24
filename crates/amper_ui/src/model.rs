use crate::{Kind, SlotId};
use amper_client_core::IdMap;
use std::fmt::{self, Write};

pub(crate) enum Value {
    Int(i64),
    Float(f32),
    Bool(bool),
    Text(String),
    List { visible: usize, items: Vec<Model> },
}

/// Game writes since declaration. Player edits update the value without advancing these counts.
#[derive(Clone, Copy, Default)]
pub(crate) struct TextWrites {
    pub(crate) all: u32,
    pub(crate) replacements: u32,
    pub(crate) resets: u32,
}

/// Typed values bound into a screen's template slots: numbers, booleans, text and lists of
/// item models. The game writes it; layout reads it.
#[derive(Default)]
pub struct Model {
    slots: IdMap<String, Value>,
    writes: Vec<TextWrites>,
    pub(crate) key: Option<u64>,
}

impl Model {
    pub fn declare(&mut self, name: &str, kind: Kind) -> SlotId {
        amper_client_core::heap_scope!(Ui);
        if let Some(index) = self.slots.get_index_of(name) {
            assert_eq!(
                self.slots[name].kind(),
                kind,
                "UI slot {name} was declared with another kind"
            );
            return SlotId(index as u32);
        }
        let value = match kind {
            Kind::Int => Value::Int(0),
            Kind::Float => Value::Float(0.0),
            Kind::Bool => Value::Bool(false),
            Kind::Text => Value::Text(String::with_capacity(128)),
            Kind::List => Value::List {
                visible: 0,
                items: Vec::new(),
            },
        };
        self.writes.push(TextWrites::default());
        SlotId(self.slots.insert_full(name.to_owned(), value).0 as u32)
    }

    pub(crate) fn value(&self, s: SlotId) -> Option<&Value> {
        self.slots.get_index(s.0 as usize).map(|(_, value)| value)
    }
    pub(crate) fn value_mut(&mut self, s: SlotId) -> Option<&mut Value> {
        self.slots
            .get_index_mut(s.0 as usize)
            .map(|(_, value)| value)
    }

    pub fn set_i64(&mut self, s: SlotId, v: i64) {
        if let Some(Value::Int(value)) = self.value_mut(s) {
            *value = v;
        }
    }
    pub fn set_f32(&mut self, s: SlotId, v: f32) {
        if let Some(Value::Float(value)) = self.value_mut(s) {
            *value = v;
        }
    }
    pub fn set_bool(&mut self, s: SlotId, v: bool) {
        if let Some(Value::Bool(value)) = self.value_mut(s) {
            *value = v;
        }
    }
    /// Reserve capacity before the slot starts receiving frame updates, so the first long
    /// write does not allocate in a frame. Longer text still grows the slot.
    pub fn reserve_text(&mut self, s: SlotId, bytes: usize) {
        amper_client_core::heap_scope!(Ui);
        if let Some(Value::Text(value)) = self.value_mut(s) {
            value.reserve(bytes.saturating_sub(value.len()));
        }
    }

    /// A text field bound to the slot shows this unless it is being edited; a field being
    /// edited keeps the player's text. See `replace_text`.
    pub fn set_text(&mut self, s: SlotId, v: &str) {
        self.set_fmt(s, format_args!("{v}"));
    }

    /// Like `set_text`, and a field being edited takes it too, replacing what the player
    /// typed: clearing a chat line once it is sent. A list item's field takes it through
    /// `item(list, i).replace_text`. Writing back the same value preserves undo in ordinary
    /// fields. Masked fields forget their history on every game write.
    pub fn replace_text(&mut self, s: SlotId, v: &str) {
        self.set_text(s, v);
        if let Some(writes) = self.writes.get_mut(s.0 as usize) {
            writes.replacements = writes.replacements.wrapping_add(1);
        }
    }

    /// Replace even a focused field and forget undo and redo, including when the value is unchanged.
    pub fn reset_text(&mut self, s: SlotId, v: &str) {
        self.replace_text(s, v);
        if let Some(writes) = self.writes.get_mut(s.0 as usize) {
            writes.resets = writes.resets.wrapping_add(1);
        }
    }

    pub(crate) fn writes(&self, s: SlotId) -> TextWrites {
        self.writes.get(s.0 as usize).copied().unwrap_or_default()
    }
    pub fn set_fmt(&mut self, s: SlotId, args: fmt::Arguments<'_>) {
        if let Some(writes) = self.writes.get_mut(s.0 as usize) {
            writes.all = writes.all.wrapping_add(1);
        }
        self.write_text(s, args);
    }

    pub(crate) fn write_text(&mut self, s: SlotId, args: fmt::Arguments<'_>) {
        if let Some(Value::Text(value)) = self.value_mut(s) {
            value.clear();
            let _ = GrowingText(value).write_fmt(args);
        }
    }
    pub fn set_len(&mut self, list: SlotId, n: usize) {
        amper_client_core::heap_scope!(Ui);
        if let Some(Value::List { visible, items }) = self.value_mut(list) {
            if n > items.len() {
                items.resize_with(n, Self::default);
            }
            *visible = n;
        }
    }
    /// Reorder visible list rows without allocating. Explicit row keys travel with the rows.
    pub fn swap_items(&mut self, list: SlotId, a: usize, b: usize) -> bool {
        if let Some(Value::List { visible, items }) = self.value_mut(list)
            && a.max(b) < *visible
        {
            items.swap(a, b);
            return true;
        }
        false
    }

    pub fn item(&mut self, list: SlotId, i: usize) -> ItemModel<'_> {
        let model = match self.value_mut(list) {
            Some(Value::List { visible, items }) if i < *visible => &mut items[i],
            _ => panic!("no visible UI list item at index {i}"),
        };
        ItemModel(model)
    }

    pub fn i64(&self, s: SlotId) -> Option<i64> {
        if let Some(Value::Int(v)) = self.value(s) {
            Some(*v)
        } else {
            None
        }
    }
    pub fn f32(&self, s: SlotId) -> Option<f32> {
        if let Some(Value::Float(v)) = self.value(s) {
            Some(*v)
        } else {
            None
        }
    }
    pub fn bool(&self, s: SlotId) -> Option<bool> {
        if let Some(Value::Bool(v)) = self.value(s) {
            Some(*v)
        } else {
            None
        }
    }
    pub fn text(&self, s: SlotId) -> Option<&str> {
        if let Some(Value::Text(v)) = self.value(s) {
            Some(v)
        } else {
            None
        }
    }
}

/// Writes within the slot's capacity without allocating. Text past it grows the slot once,
/// attributed to the UI heap scope; later writes of that length reuse the capacity.
struct GrowingText<'a>(&'a mut String);

impl Write for GrowingText<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.0.capacity() - self.0.len() {
            amper_client_core::heap_scope!(Ui);
            self.0.reserve(text.len());
        }
        self.0.push_str(text);
        Ok(())
    }
}

pub struct ItemModel<'a>(&'a mut Model);
impl std::ops::Deref for ItemModel<'_> {
    type Target = Model;
    fn deref(&self) -> &Self::Target {
        self.0
    }
}
impl std::ops::DerefMut for ItemModel<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl Value {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            Self::Int(_) => Kind::Int,
            Self::Float(_) => Kind::Float,
            Self::Bool(_) => Kind::Bool,
            Self::Text(_) => Kind::Text,
            Self::List { .. } => Kind::List,
        }
    }
}

impl Model {
    pub(crate) fn find(&self, name: &str) -> Option<SlotId> {
        self.slots.get_index_of(name).map(|i| SlotId(i as u32))
    }

    pub(crate) fn named(&self, name: &str) -> Option<&Value> {
        self.slots.get(name)
    }

    /// The name a slot was declared with.
    #[cfg(feature = "dev")]
    pub(crate) fn slot_name(&self, s: SlotId) -> Option<&str> {
        self.slots
            .get_index(s.0 as usize)
            .map(|(name, _)| name.as_str())
    }

    /// Identifies a row across reorderings. Keys are unique within a list.
    pub fn set_key(&mut self, key: u64) {
        self.key = Some(key);
    }
}
