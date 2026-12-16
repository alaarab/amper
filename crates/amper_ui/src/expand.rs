//! Load-time expansion of screen data: fragment arguments, `for` blocks and the placeholders
//! they fill, and where each expanded node came from.
//!
//! Everything here runs while a screen loads. The compiled tree has no trace of a fragment or
//! a `for` block beyond each node's [Origin], so expansion costs nothing per frame.

use serde_json::{Map, Value as Json};
use std::{fmt::Write, rc::Rc, sync::Arc};

/// The names a fragment instance or a `for` block binds, in the order they were bound. A later
/// entry shadows an earlier one with the same name.
pub(crate) type Env = Vec<(String, Json)>;

/// Whether `name` can be a parameter, a `for` index or a placeholder: a letter or `_`, then
/// letters, digits and `_`.
pub(crate) fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A `{name}`, `{name+n}` or `{name-n}` at the start of `text`: the name, the offset and the
/// placeholder's length in bytes. Any other brace is plain text. An offset too large for a
/// whole number is an error.
fn placeholder(text: &str) -> Result<Option<(&str, i64, usize)>, String> {
    let Some(inner) = text.strip_prefix('{') else {
        return Ok(None);
    };
    let Some(end) = inner.find('}') else {
        return Ok(None);
    };
    let body = &inner[..end];
    let (name, offset) = match body.find(['+', '-']) {
        Some(at) => {
            let digits = &body[at + 1..];
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(None);
            }
            let name = &body[..at];
            if !is_name(name) {
                return Ok(None);
            }
            let Ok(n) = digits.parse::<i64>() else {
                return Err(format!("{{{body}}} has an offset too large"));
            };
            (name, if body[at..].starts_with('-') { -n } else { n })
        }
        None => (body, 0),
    };
    Ok(is_name(name).then_some((name, offset, body.len() + 2)))
}

fn lookup(env: &Env, name: &str, offset: i64) -> Result<Json, String> {
    let value = env
        .iter()
        .rev()
        .find(|(bound, _)| bound == name)
        .map(|(_, value)| value)
        .ok_or_else(|| format!("unresolved placeholder {{{name}}}"))?;
    if offset == 0 {
        return Ok(value.clone());
    }
    value
        .as_i64()
        .and_then(|v| v.checked_add(offset))
        .map(Json::from)
        .ok_or_else(|| format!("{{{name}{offset:+}}} needs a whole number, and {name} is {value}"))
}

/// Node properties whose values are text. A placeholder alone in one of these gives a number
/// or a boolean as text, so `"id": "{slot}"` is `"2"`, not `2`.
const TEXT_PROPERTIES: [&str; 15] = [
    "id",
    "text",
    "label",
    "image",
    "widget",
    "bind",
    "list",
    "state_bind",
    "colour_bind",
    "threshold_bind",
    "measure_bind",
    "position_bind",
    "on",
    "nav",
    "options",
];

/// Fills the placeholders in a node's properties, except those named in `skip`, which are
/// filled where they are compiled.
pub(crate) fn substitute_properties(
    properties: &mut Map<String, Json>,
    env: &Env,
    skip: &[&str],
) -> Result<(), String> {
    for (key, value) in properties {
        if !skip.contains(&key.as_str()) {
            fill_value(value, env, TEXT_PROPERTIES.contains(&key.as_str()))?;
        }
    }
    Ok(())
}

/// Fills every placeholder in the strings of `value`, at any depth. Object keys are left as
/// they are.
pub(crate) fn substitute(value: &mut Json, env: &Env) -> Result<(), String> {
    fill_value(value, env, false)
}

fn fill_value(value: &mut Json, env: &Env, text: bool) -> Result<(), String> {
    match value {
        Json::String(source) => {
            if let Some(filled) = fill(source, env)? {
                *value = match filled {
                    Json::Number(n) if text => Json::String(n.to_string()),
                    Json::Bool(b) if text => Json::String(b.to_string()),
                    filled => filled,
                };
            }
        }
        Json::Array(items) => {
            for item in items {
                fill_value(item, env, text)?;
            }
        }
        Json::Object(fields) => {
            for field in fields.values_mut() {
                fill_value(field, env, text)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `text` with its placeholders filled, or `None` when it has none. A string that is exactly
/// one placeholder takes the bound value whole, so a number stays a number and an object
/// stays an object; inside longer text a value must be a string, a number or a boolean.
fn fill(text: &str, env: &Env) -> Result<Option<Json>, String> {
    if !text.contains('{') {
        return Ok(None);
    }
    if let Some((name, offset, len)) = placeholder(text)?
        && len == text.len()
    {
        return lookup(env, name, offset).map(Some);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut found = false;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some((name, offset, len)) = placeholder(rest)? else {
            out.push('{');
            rest = &rest[1..];
            continue;
        };
        found = true;
        match lookup(env, name, offset)? {
            Json::String(value) => out.push_str(&value),
            Json::Number(value) => {
                let _ = write!(out, "{value}");
            }
            Json::Bool(value) => {
                let _ = write!(out, "{value}");
            }
            value => {
                return Err(format!(
                    "{{{name}}} is {value} and sits inside the text {text:?}; only a string \
                     that is the placeholder alone can take a list, an object or null"
                ));
            }
        }
        rest = &rest[len..];
    }
    out.push_str(rest);
    Ok(found.then_some(Json::String(out)))
}

/// Writes `patch` over `base` as a JSON merge patch: objects merge key by key, `null` removes
/// a key, and any other value replaces what was there.
pub(crate) fn merge_patch(base: &mut Json, patch: Json) {
    match patch {
        Json::Object(patch) => {
            if !base.is_object() {
                *base = Json::Object(Map::new());
            }
            let Json::Object(fields) = base else {
                unreachable!("made an object above");
            };
            for (key, value) in patch {
                if value.is_null() {
                    fields.remove(&key);
                } else {
                    merge_patch(fields.entry(key).or_insert(Json::Null), value);
                }
            }
        }
        patch => *base = patch,
    }
}

/// Where a compiled node was written, for tools: an inspector that shows a node's source, or
/// a reload that names the file to watch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Origin {
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) placement: Option<String>,
    /// The screen file, or the file a fragment was loaded from.
    pub(crate) file: Arc<str>,
    /// A JSON pointer to the node's object inside `file`, such as `/root/box/children/2`.
    pub(crate) pointer: String,
    /// The fragment instances and `for` indices the node was stamped through, outermost first,
    /// such as `card > slot=2`. Empty for a node written directly in its screen.
    pub(crate) via: Arc<str>,
}

/// The expansion a node sits in: its chain of fragments and indices, and what it binds.
#[derive(Default)]
struct Chain {
    via: Arc<str>,
    /// Fragments being expanded, outermost first, so one that includes itself is an error
    /// instead of a runaway expansion.
    fragments: Vec<String>,
    env: Option<Env>,
}

/// Where the compiler stands while it loads a screen.
#[derive(Clone)]
pub(crate) struct Site {
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) placement: Option<String>,
    file: Arc<str>,
    pointer: String,
    chain: Rc<Chain>,
}

impl Site {
    /// The root node of the screen `file`.
    pub(crate) fn screen(file: impl Into<Arc<str>>) -> Self {
        Self {
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            placement: None,
            file: file.into(),
            pointer: "/root".into(),
            chain: Rc::default(),
        }
    }

    /// The names bound here, or `None` outside any fragment with parameters and any `for`
    /// block. Strings are only filled inside one, so screens written before arguments
    /// existed load as they always have.
    pub(crate) fn env(&self) -> Option<&Env> {
        self.chain.env.as_ref()
    }

    /// The value at `key` below this one, such as `box/children/3`.
    pub(crate) fn at(&self, key: impl std::fmt::Display) -> Self {
        Self {
            file: self.file.clone(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            placement: None,
            pointer: format!("{}/{key}", self.pointer),
            chain: self.chain.clone(),
        }
    }

    /// The root of fragment `name`, loaded from `file`, bound to `env`.
    pub(crate) fn fragment(&self, name: &str, file: Arc<str>, env: Option<Env>) -> Self {
        let mut fragments = self.chain.fragments.clone();
        fragments.push(name.to_owned());
        Self {
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            placement: self.placement.clone().or_else(|| {
                self.chain
                    .fragments
                    .is_empty()
                    .then(|| self.pointer.clone())
            }),
            file,
            pointer: "/root".into(),
            chain: Rc::new(Chain {
                via: self.link(name),
                fragments,
                env,
            }),
        }
    }

    /// One pass of a `for` block at this site, with `index` bound to `value`.
    pub(crate) fn stamp(&self, index: &str, value: i64) -> Self {
        let mut env = self.chain.env.clone().unwrap_or_default();
        env.push((index.to_owned(), Json::from(value)));
        Self {
            file: self.file.clone(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            placement: self.placement.clone(),
            pointer: self.pointer.clone(),
            chain: Rc::new(Chain {
                via: self.link(&format!("{index}={value}")),
                fragments: self.chain.fragments.clone(),
                env: Some(env),
            }),
        }
    }

    fn link(&self, step: &str) -> Arc<str> {
        if self.chain.via.is_empty() {
            step.into()
        } else {
            format!("{} > {step}", self.chain.via).into()
        }
    }

    /// Whether fragment `name` is already being expanded around this site.
    pub(crate) fn inside(&self, name: &str) -> bool {
        self.chain.fragments.iter().any(|active| active == name)
    }

    pub(crate) fn origin(&self) -> Origin {
        Origin {
            file: self.file.clone(),
            pointer: self.pointer.clone(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            placement: self.placement.clone(),
            via: self.chain.via.clone(),
        }
    }

    /// `message` with the node it is about: its JSON pointer, and its file and expansion
    /// chain when it came out of a fragment or a `for` block. The loader prefixes the screen's
    /// own path.
    pub(crate) fn locate(&self, message: impl std::fmt::Display) -> String {
        if self.chain.via.is_empty() {
            format!("at {}: {message}", self.pointer)
        } else {
            format!(
                "in {} at {} ({}): {message}",
                self.file, self.pointer, self.chain.via
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(pairs: &[(&str, Json)]) -> Env {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect()
    }

    #[test]
    fn placeholders_fill_text_whole_values_and_offsets_and_leave_other_braces() {
        let env = env(&[
            ("slot", json!(2)),
            ("label", json!("Buy")),
            ("size", json!([120, 40])),
            ("on", json!(true)),
        ]);
        let mut value = json!({
            "id": "card_{slot}",
            "key": "[{slot+1}] {label}",
            "back": "{slot-2}",
            "size": "{size}",
            "count": "{slot}",
            "flag": "is {on}",
            "plain": "{ not a placeholder } {1} {} {slot+} {a{slot}}",
            "list": ["{label}", 3],
        });
        substitute(&mut value, &env).unwrap();
        assert_eq!(
            value,
            json!({
                "id": "card_2",
                "key": "[3] Buy",
                "back": 0,
                "size": [120, 40],
                "count": 2,
                "flag": "is true",
                "plain": "{ not a placeholder } {1} {} {slot+} {a2}",
                "list": ["Buy", 3],
            })
        );
    }

    #[test]
    fn a_placeholder_that_cannot_be_filled_is_an_error() {
        let env = env(&[("label", json!("Buy")), ("size", json!([1, 2]))]);
        for (text, expected) in [
            ("{missing}", "unresolved placeholder {missing}"),
            ("buy_{missing}", "unresolved placeholder {missing}"),
            ("{label+1}", "needs a whole number"),
            ("size {size}", "only a string that is the placeholder alone"),
            // An offset too large for a whole number is an error, not text left as written.
            (
                "{label+99999999999999999999}",
                "{label+99999999999999999999} has an offset too large",
            ),
            (
                "row {label-99999999999999999999}",
                "{label-99999999999999999999} has an offset too large",
            ),
        ] {
            let error = substitute(&mut json!(text), &env).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }
}
