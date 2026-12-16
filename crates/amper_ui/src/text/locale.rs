use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Message IDs map to locale tags and translated templates.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StringTable(pub BTreeMap<String, BTreeMap<String, String>>);

impl StringTable {
    /// Fall back through language subtags, then the project's default locale and finally the ID.
    pub fn get<'a>(&'a self, id: &'a str, locale: &str, default: &str) -> &'a str {
        self.lookup(id, locale, default).unwrap_or(id)
    }

    /// Use a gettext-style context key, then try the unqualified message.
    pub fn get_context<'a>(
        &'a self,
        context: &str,
        id: &'a str,
        locale: &str,
        default: &str,
    ) -> &'a str {
        let key = format!("{context}\u{4}{id}");
        self.lookup(&key, locale, default)
            .unwrap_or_else(|| self.get(id, locale, default))
    }

    fn lookup(&self, id: &str, locale: &str, default: &str) -> Option<&str> {
        let row = self.0.get(id)?;
        for tag in [locale, default] {
            let mut tag = tag;
            loop {
                if let Some(value) = row.get(tag).filter(|s| !s.is_empty()).or_else(|| {
                    row.iter()
                        .find(|(key, v)| {
                            !v.is_empty()
                                && key.len() == tag.len()
                                && key.bytes().zip(tag.bytes()).all(|(a, b)| {
                                    a.eq_ignore_ascii_case(&b)
                                        || matches!((a, b), (b'-', b'_') | (b'_', b'-'))
                                })
                        })
                        .map(|(_, v)| v)
                }) {
                    return Some(value);
                }
                let Some((parent, _)) = tag.rsplit_once(['-', '_']) else {
                    break;
                };
                tag = parent;
            }
        }
        None
    }
}

/// Expand vowels and mark boundaries without changing markup or named substitutions.
pub fn pseudo_localize(text: &str) -> String {
    let mut result = String::from("«");
    let mut close = None;
    let square = text.rfind(']');
    let brace = text.rfind('}');
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if let Some(end) = close {
            if c == end {
                close = None
            }
            result.push(c);
            continue;
        }
        match c {
            '%' => {
                result.push('%');
                while chars
                    .peek()
                    .is_some_and(|(_, c)| "0123456789.-+# *$hlz".contains(*c))
                {
                    result.push(chars.next().unwrap().1);
                }
                if chars
                    .peek()
                    .is_some_and(|(_, c)| "diueEfFgGosxXc%".contains(*c))
                {
                    result.push(chars.next().unwrap().1);
                }
                continue;
            }
            '[' if square.is_some_and(|i| i > index) => close = Some(']'),
            '{' if brace.is_some_and(|i| i > index) => close = Some('}'),
            'a' => result.push('á'),
            'e' => result.push('ë'),
            'i' => result.push('ï'),
            'o' => result.push('ó'),
            'u' => result.push('ü'),
            'A' => result.push('Á'),
            'E' => result.push('Ë'),
            'I' => result.push('Ï'),
            'O' => result.push('Ó'),
            'U' => result.push('Ü'),
            _ => (),
        }
        result.push(c);
    }
    result.push('»');
    result
}
#[test]
fn locales() {
    let t: StringTable = serde_json::from_str(r#"{"play":{"fr":"Jouer","en":"Play"}}"#).unwrap();
    assert_eq!(t.get("play", "fr-CA", "en"), "Jouer");
    assert_eq!(t.get("play", "FR_ca", "en"), "Jouer");
    assert_eq!(pseudo_localize("%04i %.2e"), "«%04i %.2e»");
    assert_eq!(pseudo_localize("%i [oops"), "«%i [óoóops»");
    assert_eq!(t.get("play", "es", "en-US"), "Play");
    assert_eq!(t.get("missing", "fr", "en"), "missing");
    assert_eq!(
        pseudo_localize("[url=home]Hi {user}[/url]"),
        "«[url=home]Hïi {user}[/url]»"
    );
    assert_eq!(
        serde_json::to_string(&t).unwrap(),
        r#"{"play":{"en":"Play","fr":"Jouer"}}"#
    );
}

#[test]
fn context_uses_the_existing_locale_fallbacks() {
    let t: StringTable =
        serde_json::from_str(r#"{"play":{"fr":"Jouer"},"noun\u0004play":{"fr":"Pièce"}}"#).unwrap();
    assert_eq!(t.get_context("noun", "play", "fr-CA", "en"), "Pièce");
    assert_eq!(t.get_context("verb", "play", "fr", "en"), "Jouer");
    assert_eq!(t.get_context("noun", "missing", "fr", "en"), "missing");
}
